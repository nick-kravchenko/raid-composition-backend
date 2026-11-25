//! Linking supplements Discord login; it never creates a site session or accepts a caller user ID.
use super::{
    client::BattleNetClient,
    persistence::{self, SyncTarget},
    service::battlenet_bad_gateway,
};
use crate::{
    api::error::ApiError,
    auth::{
        crypto::{self, HashDomain},
        service as auth,
    },
    config::CookieConfig,
    state::AppState,
};
use actix_web::{
    HttpRequest, HttpResponse,
    cookie::{Cookie, time::Duration as CookieDuration},
    web,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

const STATE_COOKIE: &str = "bnet_oauth_state";

#[derive(Deserialize)]
pub struct Callback {
    pub code: Option<String>,
    pub state: String,
    pub error: Option<String>,
}

#[derive(Serialize)]
pub struct ConnectionStatus {
    connected: bool,
    battletag: Option<String>,
    reconnect_required: bool,
    token_expires_at: Option<DateTime<Utc>>,
    imports: Vec<SyncTarget>,
}

pub async fn status_for_user(
    state: &AppState,
    user_id: Uuid,
) -> Result<ConnectionStatus, ApiError> {
    let Some(connection) = persistence::connection_for_user(&state.db_pool, user_id).await? else {
        return Ok(ConnectionStatus {
            connected: false,
            battletag: None,
            reconnect_required: false,
            token_expires_at: None,
            imports: vec![],
        });
    };
    let imports = sqlx::query_as::<_, SyncTarget>(
        "select * from bnet_sync_targets where connection_id=$1 order by game_version",
    )
    .bind(connection.id)
    .fetch_all(&state.db_pool)
    .await?;
    Ok(ConnectionStatus {
        connected: true,
        battletag: connection.battletag,
        reconnect_required: connection.reconnect_required
            || (connection.token_expires_at <= Utc::now()
                && connection.encrypted_refresh_token.is_none()),
        token_expires_at: Some(connection.token_expires_at),
        imports,
    })
}

pub async fn status(
    state: web::Data<AppState>,
    req: HttpRequest,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    let data = status_for_user(&state, context.user_id).await?;
    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed {
        response.cookie(cookie);
    }
    Ok(response.json(data))
}

pub async fn initiate(
    state: web::Data<AppState>,
    req: HttpRequest,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    auth::validate_csrf_async(&state, &req, context.session_id).await?;
    sqlx::query("delete from bnet_oauth_states where expires_at<now()-interval '1 day'")
        .execute(&state.db_pool)
        .await?;
    let raw = crypto::random_token(32);
    let hash = state_hash(&state, &raw);
    sqlx::query("insert into bnet_oauth_states(state_hash,user_id,session_id,expires_at) values($1,$2,$3,now()+interval '10 minutes')")
        .bind(hash).bind(context.user_id).bind(context.session_id).execute(&state.db_pool).await?;
    let client = BattleNetClient::new(&state.http_client, &state.config.battlenet);
    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed {
        response.cookie(cookie);
    }
    Ok(response
        .cookie(state_cookie(&state.config.cookie, &raw, false))
        .json(json!({"url":client.authorization_url(&raw)})))
}

pub async fn callback(
    state: web::Data<AppState>,
    req: HttpRequest,
    payload: web::Json<Callback>,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    auth::validate_csrf_async(&state, &req, context.session_id).await?;
    if !browser_matches(
        req.cookie(STATE_COOKIE).as_ref().map(|c| c.value()),
        &payload.state,
    ) {
        return Err(invalid_state());
    }
    // Consume atomically before making external requests, including cancellation callbacks.
    let consumed = sqlx::query("update bnet_oauth_states set consumed_at=now() where state_hash=$1 and user_id=$2 and session_id=$3 and consumed_at is null and expires_at>now()")
        .bind(state_hash(&state, &payload.state)).bind(context.user_id).bind(context.session_id).execute(&state.db_pool).await?;
    if consumed.rows_affected() != 1 {
        return Err(invalid_state());
    }
    if payload.error.is_some() {
        return Err(ApiError::bad_request(
            "battlenet.authorization_cancelled",
            "Battle.net authorization was cancelled. Start connecting again.",
        ));
    }
    let code = payload
        .code
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            ApiError::bad_request(
                "battlenet.invalid_code",
                "Battle.net authorization code is missing.",
            )
        })?;
    let client = BattleNetClient::new(&state.http_client, &state.config.battlenet);
    let tokens = client
        .exchange_code(code)
        .await
        .map_err(battlenet_bad_gateway)?;
    if tokens.access_token.is_empty() || tokens.expires_in <= 0 || tokens.expires_in > 31_536_000 {
        return Err(ApiError::bad_gateway(
            "battlenet.invalid_token",
            "Battle.net returned invalid credential metadata.",
        ));
    }
    if !tokens.scope.is_empty()
        && !tokens
            .scope
            .split_whitespace()
            .any(|scope| scope == "wow.profile")
    {
        return Err(ApiError::forbidden(
            "battlenet.scope_required",
            "Allow access to your World of Warcraft profile to import characters.",
        ));
    }
    let identity = client
        .user_identity(&tokens.access_token)
        .await
        .map_err(battlenet_bad_gateway)?;
    if identity.sub.trim().is_empty() {
        return Err(ApiError::bad_gateway(
            "battlenet.invalid_identity",
            "Battle.net did not return an account identity.",
        ));
    }
    let key = &state.config.security.discord_token_encryption_key;
    let encrypted = crypto::encrypt_token(key, &tokens.access_token)?;
    let refresh = tokens
        .refresh_token
        .as_deref()
        .map(|t| crypto::encrypt_token(key, t))
        .transpose()?;
    let mut tx = state.db_pool.begin().await?;
    // Reconnecting is supported; changing provider identity requires an explicit future unlink flow.
    let existing = sqlx::query_scalar::<_, String>(
        "select provider_subject from bnet_connections where user_id=$1 for update",
    )
    .bind(context.user_id)
    .fetch_optional(&mut *tx)
    .await?;
    if existing.as_deref().is_some_and(|s| s != identity.sub) {
        return Err(link_conflict());
    }
    let connection_id = sqlx::query_scalar::<_,Uuid>("insert into bnet_connections(user_id,provider_subject,battletag,encrypted_access_token,encrypted_refresh_token,token_expires_at) values($1,$2,$3,$4,$5,$6) on conflict(user_id) do update set battletag=excluded.battletag, encrypted_access_token=excluded.encrypted_access_token,encrypted_refresh_token=excluded.encrypted_refresh_token,token_expires_at=excluded.token_expires_at,generation=gen_random_uuid(),reconnect_required=false,updated_at=now() where bnet_connections.provider_subject=excluded.provider_subject returning id")
        .bind(context.user_id).bind(&identity.sub).bind(identity.battletag).bind(encrypted).bind(refresh).bind(Utc::now()+Duration::seconds(tokens.expires_in)).fetch_one(&mut *tx).await.map_err(|error|if error.as_database_error().is_some_and(|e|e.is_unique_violation()){link_conflict()}else{error.into()})?;
    persistence::queue_account_sync(&mut tx, connection_id, 0.0).await?;
    tx.commit().await?;
    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed {
        response.cookie(cookie);
    }
    Ok(response
        .cookie(state_cookie(&state.config.cookie, "", true))
        .json(status_for_user(&state, context.user_id).await?))
}

pub async fn retry(state: web::Data<AppState>, req: HttpRequest) -> Result<HttpResponse, ApiError> {
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    auth::validate_csrf_async(&state, &req, context.session_id).await?;
    let connection = persistence::connection_for_user(&state.db_pool, context.user_id)
        .await?
        .ok_or_else(|| {
            ApiError::bad_request("battlenet.not_connected", "Connect Battle.net first.")
        })?;
    if connection.reconnect_required
        || (connection.token_expires_at <= Utc::now()
            && connection.encrypted_refresh_token.is_none())
    {
        return Err(ApiError::conflict(
            "battlenet.reconnect_required",
            "Reconnect Battle.net before refreshing your characters.",
        ));
    }
    let mut tx = state.db_pool.begin().await?;
    persistence::queue_account_sync(
        &mut tx,
        connection.id,
        persistence::MANUAL_REFRESH_SPACING_SECONDS,
    )
    .await?;
    tx.commit().await?;
    let mut response = HttpResponse::Accepted();
    if let Some(cookie) = refreshed {
        response.cookie(cookie);
    }
    Ok(response.json(status_for_user(&state, context.user_id).await?))
}

fn state_hash(state: &AppState, raw: &str) -> String {
    crypto::token_hash(
        &state.config.security.session_hmac_secret,
        HashDomain::OAuthState,
        &format!("battlenet:{raw}"),
    )
}
fn browser_matches(cookie: Option<&str>, state: &str) -> bool {
    !state.is_empty()
        && state.len() <= 128
        && cookie.is_some_and(|c| crypto::constant_time_eq(c, state))
}
fn invalid_state() -> ApiError {
    ApiError::bad_request(
        "battlenet.invalid_oauth_state",
        "Battle.net authorization is invalid or expired. Start connecting again.",
    )
}
fn link_conflict() -> ApiError {
    ApiError::conflict(
        "battlenet.account_link_conflict",
        "This Battle.net account cannot be linked to this user.",
    )
}
fn state_cookie(config: &CookieConfig, value: &str, remove: bool) -> Cookie<'static> {
    let mut cookie = Cookie::build(STATE_COOKIE, value.to_owned())
        .path("/api/v1/auth/battlenet")
        .http_only(true)
        .secure(config.secure)
        .same_site(config.same_site)
        .max_age(CookieDuration::seconds(if remove { 0 } else { 600 }));
    if config.domain != "localhost" {
        cookie = cookie.domain(config.domain.clone());
    }
    cookie.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn state_is_browser_bound_and_missing_state_never_matches() {
        assert!(browser_matches(Some("state"), "state"));
        assert!(!browser_matches(None, "state"));
        assert!(!browser_matches(Some("wrong"), "state"));
        assert!(!browser_matches(Some(""), ""));
    }
    #[test]
    fn credential_records_do_not_appear_in_status() {
        let status = ConnectionStatus {
            connected: false,
            battletag: None,
            reconnect_required: false,
            token_expires_at: None,
            imports: vec![],
        };
        let json = serde_json::to_string(&status).unwrap();
        assert!(!json.contains("access_token"));
        assert!(!json.contains("encrypted"));
    }
}
