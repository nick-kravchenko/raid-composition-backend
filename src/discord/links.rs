//! Admin-facing link between a site guild and a Discord server, made by adding the bot.
use actix_web::{
    HttpRequest, HttpResponse,
    cookie::{Cookie, time::Duration as CookieDuration},
    http::StatusCode,
    web,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::FromRow;
use uuid::Uuid;

use super::{bot_client, is_snowflake};
use crate::{
    api::error::ApiError,
    auth::{
        crypto::{self, HashDomain},
        discord::{DiscordClient, guild_icon_url},
        service as auth,
    },
    config::CookieConfig,
    guilds::service as guilds,
    state::AppState,
};

const STATE_COOKIE: &str = "discord_install_state";
const STATE_COOKIE_PATH: &str = "/api/v1/discord/install";

#[derive(Debug, Serialize)]
pub struct DiscordLinkDto {
    pub linked: bool,
    pub server: Option<DiscordServerDto>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct DiscordServerRow {
    pub discord_guild_id: String,
    pub name: String,
    pub icon: Option<String>,
    pub bot_present: bool,
    pub member_count: i64,
    pub last_full_sync_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub struct DiscordServerDto {
    pub id: String,
    pub name: String,
    pub icon_url: Option<String>,
    pub bot_present: bool,
    pub member_count: i64,
    pub last_full_sync_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct InstallCallbackDto {
    pub code: Option<String>,
    pub state: String,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct InstallCallbackResponseDto {
    pub guild_id: Uuid,
    pub guild_code: String,
    pub server: DiscordServerDto,
}

fn with_cookie(
    mut builder: actix_web::HttpResponseBuilder,
    cookies: impl IntoIterator<Item = Cookie<'static>>,
) -> actix_web::HttpResponseBuilder {
    for cookie in cookies {
        builder.cookie(cookie);
    }
    builder
}

async fn load_server(
    state: &AppState,
    guild_id: Uuid,
) -> Result<Option<DiscordServerDto>, ApiError> {
    let row = sqlx::query_as::<_, DiscordServerRow>(
        r#"
        select s.discord_guild_id, s.name, s.icon, s.bot_present, s.last_full_sync_at,
               (select count(*) from discord_server_members m
                where m.discord_guild_id = s.discord_guild_id and m.left_at is null) as member_count
        from guild_discord_links l
        join discord_servers s on s.discord_guild_id = l.discord_guild_id
        where l.guild_id = $1
        "#,
    )
    .bind(guild_id)
    .fetch_optional(&state.db_pool)
    .await?;
    Ok(row.map(server_row_to_dto))
}

fn server_row_to_dto(row: DiscordServerRow) -> DiscordServerDto {
    DiscordServerDto {
        icon_url: guild_icon_url(&row.discord_guild_id, row.icon.as_deref()),
        id: row.discord_guild_id,
        name: row.name,
        bot_present: row.bot_present,
        member_count: row.member_count,
        last_full_sync_at: row.last_full_sync_at,
    }
}

/// `GET /guilds/{guild_id}/discord`: any member may see which server the guild uses.
pub async fn status(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<Uuid>,
) -> Result<HttpResponse, ApiError> {
    let guild_id = path.into_inner();
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    guilds::require_membership(&state.db_pool, guild_id, context.user_id).await?;
    let server = load_server(&state, guild_id).await?;
    Ok(
        with_cookie(HttpResponse::Ok(), refreshed).json(DiscordLinkDto {
            linked: server.is_some(),
            server,
        }),
    )
}

/// `POST /guilds/{guild_id}/discord/install-url`: starts adding the bot to a server.
pub async fn install_url(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<Uuid>,
) -> Result<HttpResponse, ApiError> {
    let guild_id = path.into_inner();
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    auth::validate_csrf_async(&state, &req, context.session_id).await?;
    guilds::require_admin(&state.db_pool, guild_id, context.user_id).await?;

    sqlx::query("delete from discord_install_states where expires_at < now() - interval '1 day'")
        .execute(&state.db_pool)
        .await?;
    let raw = crypto::random_token(32);
    sqlx::query(
        r#"
        insert into discord_install_states (state_hash, user_id, session_id, guild_id, expires_at)
        values ($1, $2, $3, $4, now() + interval '10 minutes')
        "#,
    )
    .bind(state_hash(&state, &raw))
    .bind(context.user_id)
    .bind(context.session_id)
    .bind(guild_id)
    .execute(&state.db_pool)
    .await?;

    Ok(with_cookie(HttpResponse::Ok(), refreshed)
        .cookie(state_cookie(&state.config.cookie, &raw, false))
        .json(json!({ "url": state.config.discord.install_authorization_url(&raw) })))
}

/// `POST /discord/install/callback`: the frontend relays Discord's redirect here.
pub async fn install_callback(
    state: web::Data<AppState>,
    req: HttpRequest,
    payload: web::Json<InstallCallbackDto>,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    auth::validate_csrf_async(&state, &req, context.session_id).await?;
    if !browser_matches(
        req.cookie(STATE_COOKIE)
            .as_ref()
            .map(|cookie| cookie.value()),
        &payload.state,
    ) {
        return Err(invalid_state());
    }

    // Consume before any external request, so a replayed callback can never link twice.
    let guild_id: Uuid = sqlx::query_scalar(
        r#"
        update discord_install_states
        set consumed_at = now()
        where state_hash = $1
          and user_id = $2
          and session_id = $3
          and consumed_at is null
          and expires_at > now()
        returning guild_id
        "#,
    )
    .bind(state_hash(&state, &payload.state))
    .bind(context.user_id)
    .bind(context.session_id)
    .fetch_optional(&state.db_pool)
    .await?
    .ok_or_else(invalid_state)?;

    if payload.error.is_some() {
        return Err(ApiError::bad_request(
            "discord.install_cancelled",
            "Adding the bot was cancelled.",
        ));
    }
    let code = payload
        .code
        .as_deref()
        .filter(|code| !code.trim().is_empty())
        .ok_or_else(|| {
            ApiError::bad_request(
                "discord.install_code_missing",
                "Discord did not return an authorization code.",
            )
        })?;

    // The admin role may have changed while the user was on Discord.
    guilds::require_admin(&state.db_pool, guild_id, context.user_id).await?;

    let installed = DiscordClient::new(state.http_client.clone())
        .exchange_install_code(&state.config.discord, code)
        .await?
        .filter(|guild| is_snowflake(&guild.id))
        .ok_or_else(|| {
            ApiError::bad_request(
                "discord.install_no_server",
                "Discord did not say which server the bot was added to.",
            )
        })?;

    let mut tx = state.db_pool.begin().await?;
    sqlx::query(
        r#"
        insert into discord_servers (discord_guild_id, name, icon, bot_present, bot_joined_at)
        values ($1, $2, $3, true, now())
        on conflict (discord_guild_id) do update
        set name = excluded.name,
            icon = excluded.icon,
            bot_present = true,
            bot_joined_at = coalesce(discord_servers.bot_joined_at, now()),
            unlinked_since = null
        "#,
    )
    .bind(&installed.id)
    .bind(&installed.name)
    .bind(&installed.icon)
    .execute(tx.as_mut())
    .await?;

    let previous: Option<String> = sqlx::query_scalar(
        "select discord_guild_id from guild_discord_links where guild_id = $1 for update",
    )
    .bind(guild_id)
    .fetch_optional(tx.as_mut())
    .await?;

    sqlx::query(
        r#"
        insert into guild_discord_links (guild_id, discord_guild_id, linked_by_user_id)
        values ($1, $2, $3)
        on conflict (guild_id) do update
        set discord_guild_id = excluded.discord_guild_id,
            linked_by_user_id = excluded.linked_by_user_id,
            resync_requested_at = null
        "#,
    )
    .bind(guild_id)
    .bind(&installed.id)
    .bind(context.user_id)
    .execute(tx.as_mut())
    .await?;

    if let Some(previous) = previous.filter(|previous| *previous != installed.id) {
        mark_unlinked_if_orphaned(&mut tx, &previous).await?;
    }
    audit(
        &mut tx,
        &req,
        &context,
        "discord.server_linked",
        guild_id,
        &installed.id,
    )
    .await?;
    tx.commit().await?;

    // The bot also syncs when it joins; a failed request here only delays names.
    let _ = bot_client::request_resync(&state, &installed.id).await;

    let guild_code: String = sqlx::query_scalar("select code from guilds where id = $1")
        .bind(guild_id)
        .fetch_one(&state.db_pool)
        .await?;
    let server = load_server(&state, guild_id)
        .await?
        .ok_or_else(ApiError::internal)?;

    Ok(with_cookie(HttpResponse::Ok(), refreshed)
        .cookie(state_cookie(&state.config.cookie, "", true))
        .json(InstallCallbackResponseDto {
            guild_id,
            guild_code,
            server,
        }))
}

/// `POST /guilds/{guild_id}/discord/resync`: at most once every five minutes per guild.
pub async fn resync(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<Uuid>,
) -> Result<HttpResponse, ApiError> {
    let guild_id = path.into_inner();
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    auth::validate_csrf_async(&state, &req, context.session_id).await?;
    guilds::require_admin(&state.db_pool, guild_id, context.user_id).await?;

    let claimed: Option<String> = sqlx::query_scalar(
        r#"
        update guild_discord_links
        set resync_requested_at = now()
        where guild_id = $1
          and (resync_requested_at is null or resync_requested_at < now() - interval '5 minutes')
        returning discord_guild_id
        "#,
    )
    .bind(guild_id)
    .fetch_optional(&state.db_pool)
    .await?;

    let Some(discord_guild_id) = claimed else {
        let linked: bool = sqlx::query_scalar(
            "select exists(select 1 from guild_discord_links where guild_id = $1)",
        )
        .bind(guild_id)
        .fetch_one(&state.db_pool)
        .await?;
        return Err(if linked {
            ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "discord.resync_too_soon",
                "A resync was requested recently. Try again in a few minutes.",
            )
        } else {
            not_linked()
        });
    };

    if bot_client::request_resync(&state, &discord_guild_id)
        .await
        .is_err()
    {
        // Give the cooldown back, so the admin can retry once the bot is up.
        sqlx::query(
            "update guild_discord_links set resync_requested_at = null where guild_id = $1",
        )
        .bind(guild_id)
        .execute(&state.db_pool)
        .await?;
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "discord.bot_unavailable",
            "The Discord bot is not reachable right now. Try again shortly.",
        ));
    }
    Ok(with_cookie(HttpResponse::Accepted(), refreshed).finish())
}

/// `DELETE /guilds/{guild_id}/discord`: other site guilds on the same server keep their link.
pub async fn unlink(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<Uuid>,
) -> Result<HttpResponse, ApiError> {
    let guild_id = path.into_inner();
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    auth::validate_csrf_async(&state, &req, context.session_id).await?;
    guilds::require_admin(&state.db_pool, guild_id, context.user_id).await?;

    let mut tx = state.db_pool.begin().await?;
    let removed: Option<String> = sqlx::query_scalar(
        "delete from guild_discord_links where guild_id = $1 returning discord_guild_id",
    )
    .bind(guild_id)
    .fetch_optional(tx.as_mut())
    .await?;
    if let Some(discord_guild_id) = &removed {
        mark_unlinked_if_orphaned(&mut tx, discord_guild_id).await?;
        audit(
            &mut tx,
            &req,
            &context,
            "discord.server_unlinked",
            guild_id,
            discord_guild_id,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(with_cookie(HttpResponse::NoContent(), refreshed).finish())
}

pub(crate) async fn mark_unlinked_if_orphaned(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    discord_guild_id: &str,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        update discord_servers
        set unlinked_since = now()
        where discord_guild_id = $1
          and unlinked_since is null
          and not exists (select 1 from guild_discord_links l where l.discord_guild_id = $1)
        "#,
    )
    .bind(discord_guild_id)
    .execute(tx.as_mut())
    .await?;
    Ok(())
}

async fn audit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    req: &HttpRequest,
    context: &auth::AuthContext,
    event: &str,
    guild_id: Uuid,
    discord_guild_id: &str,
) -> Result<(), ApiError> {
    let ip = req.peer_addr().map(|addr| addr.ip().to_string());
    let user_agent = req
        .headers()
        .get(actix_web::http::header::USER_AGENT)
        .and_then(|value| value.to_str().ok());
    auth::write_audit_event_tx(
        tx,
        Some(context.user_id),
        Some(context.session_id),
        event,
        ip.as_deref(),
        user_agent,
        json!({ "guild_id": guild_id, "discord_guild_id": discord_guild_id }),
    )
    .await
}

fn state_hash(state: &AppState, raw: &str) -> String {
    crypto::token_hash(
        &state.config.security.session_hmac_secret,
        HashDomain::OAuthState,
        &format!("discord-install:{raw}"),
    )
}

fn browser_matches(cookie: Option<&str>, state: &str) -> bool {
    !state.is_empty()
        && state.len() <= 128
        && cookie.is_some_and(|cookie| crypto::constant_time_eq(cookie, state))
}

fn invalid_state() -> ApiError {
    ApiError::bad_request(
        "discord.invalid_install_state",
        "Adding the bot expired or was started elsewhere. Start again from guild settings.",
    )
}

fn not_linked() -> ApiError {
    ApiError::not_found(
        "discord.not_linked",
        "This guild is not linked to a Discord server.",
    )
}

fn state_cookie(config: &CookieConfig, value: &str, remove: bool) -> Cookie<'static> {
    let mut cookie = Cookie::build(STATE_COOKIE, value.to_owned())
        .path(STATE_COOKIE_PATH)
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
mod unit_tests {
    use super::browser_matches;

    #[test]
    fn browser_binding_requires_the_same_cookie() {
        assert!(browser_matches(Some("abc"), "abc"));
        assert!(!browser_matches(None, "abc"));
        assert!(!browser_matches(Some("abd"), "abc"));
        assert!(!browser_matches(Some(""), ""));
        let long = "a".repeat(129);
        assert!(!browser_matches(Some(&long), &long));
    }
}
