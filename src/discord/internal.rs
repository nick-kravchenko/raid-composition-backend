//! Bot → backend API. Served only on the internal listener and guarded by the shared bearer token.
use actix_web::{HttpRequest, HttpResponse, Scope, http::header, web};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::{Postgres, Transaction};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::is_snowflake;
use crate::{api::error::ApiError, state::AppState};

/// Discord returns at most 1000 members per page; the bot sends one page per chunk.
pub const MAX_CHUNK_MEMBERS: usize = 1000;
/// Generous bound for names, nicknames and hashes; Discord's own limits are far lower.
const MAX_TEXT_LEN: usize = 256;

pub fn scope() -> Scope {
    web::scope("/internal")
        .route("/healthz", web::get().to(healthz))
        .service(
            web::scope("/v1/discord")
                .route("/servers/{discord_guild_id}", web::put().to(put_server))
                .route(
                    "/servers/{discord_guild_id}/members/sync",
                    web::post().to(sync_members),
                )
                .route(
                    "/servers/{discord_guild_id}/members/{discord_user_id}",
                    web::put().to(put_member),
                )
                .route(
                    "/servers/{discord_guild_id}/members/{discord_user_id}",
                    web::delete().to(delete_member),
                ),
        )
}

#[derive(Debug, Deserialize)]
pub struct ServerDto {
    pub name: String,
    pub icon: Option<String>,
    pub bot_present: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MemberDto {
    pub user_id: String,
    pub username: Option<String>,
    pub global_name: Option<String>,
    pub avatar: Option<String>,
    #[serde(default)]
    pub bot: bool,
    pub nick: Option<String>,
    pub guild_avatar: Option<String>,
    pub joined_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct SyncChunkDto {
    pub sync_id: Uuid,
    pub complete: bool,
    pub members: Vec<MemberDto>,
}

async fn healthz() -> HttpResponse {
    HttpResponse::Ok().finish()
}

pub(crate) fn authorize(state: &AppState, req: &HttpRequest) -> Result<(), ApiError> {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    let expected = &state.config.internal.api_token;
    if presented.is_empty() || !bool::from(presented.as_bytes().ct_eq(expected)) {
        return Err(ApiError::unauthorized("Internal API token is invalid."));
    }
    Ok(())
}

fn invalid(message: &'static str) -> ApiError {
    ApiError::bad_request("discord.invalid_payload", message)
}

fn require_snowflake(value: &str) -> Result<(), ApiError> {
    if is_snowflake(value) {
        Ok(())
    } else {
        Err(invalid("Discord id is invalid."))
    }
}

fn require_text(value: Option<&str>) -> Result<(), ApiError> {
    match value {
        Some(text) if text.chars().count() > MAX_TEXT_LEN => {
            Err(invalid("Text field is too long."))
        }
        _ => Ok(()),
    }
}

fn validate_member(member: &MemberDto) -> Result<(), ApiError> {
    require_snowflake(&member.user_id)?;
    for text in [
        &member.username,
        &member.global_name,
        &member.avatar,
        &member.nick,
        &member.guild_avatar,
    ] {
        require_text(text.as_deref())?;
    }
    Ok(())
}

async fn put_server(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<String>,
    payload: web::Json<ServerDto>,
) -> Result<HttpResponse, ApiError> {
    authorize(&state, &req)?;
    let discord_guild_id = path.into_inner();
    require_snowflake(&discord_guild_id)?;
    require_text(Some(&payload.name))?;
    require_text(payload.icon.as_deref())?;

    let mut tx = state.db_pool.begin().await?;
    sqlx::query(
        r#"
        insert into discord_servers (discord_guild_id, name, icon, bot_present, bot_joined_at)
        values ($1, $2, $3, $4, case when $4 then now() end)
        on conflict (discord_guild_id) do update
        set name = excluded.name,
            icon = excluded.icon,
            bot_present = excluded.bot_present,
            bot_joined_at = case
                when excluded.bot_present and not discord_servers.bot_present then now()
                else discord_servers.bot_joined_at
            end
        "#,
    )
    .bind(&discord_guild_id)
    .bind(&payload.name)
    .bind(&payload.icon)
    .bind(payload.bot_present)
    .execute(tx.as_mut())
    .await?;

    // Without the bot nobody can see who is still there: treat everyone as gone, so names fall
    // back and the 30-day member purge applies.
    if !payload.bot_present {
        sqlx::query(
            "update discord_server_members set left_at = now() where discord_guild_id = $1 and left_at is null",
        )
        .bind(&discord_guild_id)
        .execute(tx.as_mut())
        .await?;
    }
    tx.commit().await?;

    Ok(HttpResponse::NoContent().finish())
}

/// Member data is kept only for servers a live site guild links to. Locks the server row so
/// chunks and events for one server apply one at a time.
async fn lock_if_linked(
    tx: &mut Transaction<'_, Postgres>,
    discord_guild_id: &str,
) -> Result<bool, ApiError> {
    let linked: Option<bool> = sqlx::query_scalar(
        r#"
        select exists (
            select 1
            from guild_discord_links l
            join guilds g on g.id = l.guild_id
            where l.discord_guild_id = s.discord_guild_id
              and g.deleted_at is null
        )
        from discord_servers s
        where s.discord_guild_id = $1
        for update of s
        "#,
    )
    .bind(discord_guild_id)
    .fetch_optional(tx.as_mut())
    .await?;
    Ok(linked.unwrap_or(false))
}

async fn upsert_member(
    tx: &mut Transaction<'_, Postgres>,
    discord_guild_id: &str,
    member: &MemberDto,
    sync_id: Option<Uuid>,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        insert into discord_server_members
            (discord_guild_id, discord_user_id, username, global_name, avatar, bot, nick,
             guild_avatar, joined_at, left_at, last_sync_id)
        values ($1, $2, $3, $4, $5, $6, $7, $8, $9, null, $10)
        on conflict (discord_guild_id, discord_user_id) do update
        set username = excluded.username,
            global_name = excluded.global_name,
            avatar = excluded.avatar,
            bot = excluded.bot,
            nick = excluded.nick,
            guild_avatar = excluded.guild_avatar,
            joined_at = excluded.joined_at,
            left_at = null,
            last_sync_id = coalesce(excluded.last_sync_id, discord_server_members.last_sync_id)
        "#,
    )
    .bind(discord_guild_id)
    .bind(&member.user_id)
    .bind(&member.username)
    .bind(&member.global_name)
    .bind(&member.avatar)
    .bind(member.bot)
    .bind(&member.nick)
    .bind(&member.guild_avatar)
    .bind(member.joined_at)
    .bind(sync_id)
    .execute(tx.as_mut())
    .await?;
    Ok(())
}

async fn sync_members(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<String>,
    payload: web::Json<SyncChunkDto>,
) -> Result<HttpResponse, ApiError> {
    authorize(&state, &req)?;
    let discord_guild_id = path.into_inner();
    require_snowflake(&discord_guild_id)?;
    if payload.members.len() > MAX_CHUNK_MEMBERS {
        return Err(invalid("Too many members in one chunk."));
    }
    for member in &payload.members {
        validate_member(member)?;
    }

    let mut tx = state.db_pool.begin().await?;
    if !lock_if_linked(&mut tx, &discord_guild_id).await? {
        return Ok(HttpResponse::NoContent().finish());
    }
    // The first chunk records when this sync started.
    sqlx::query(
        "insert into discord_sync_runs (sync_id, discord_guild_id) values ($1, $2) on conflict (sync_id) do nothing",
    )
    .bind(payload.sync_id)
    .bind(&discord_guild_id)
    .execute(tx.as_mut())
    .await?;
    for member in &payload.members {
        upsert_member(&mut tx, &discord_guild_id, member, Some(payload.sync_id)).await?;
    }

    if payload.complete {
        // Anyone untouched since this sync started, and not seen by it, has left. Rows written
        // after the start (live joins, an overlapping sync) are spared.
        sqlx::query(
            r#"
            update discord_server_members m
            set left_at = now()
            from discord_sync_runs run
            where run.sync_id = $2
              and run.discord_guild_id = $1
              and m.discord_guild_id = $1
              and m.left_at is null
              and m.last_sync_id is distinct from $2
              and m.updated_at < run.started_at
            "#,
        )
        .bind(&discord_guild_id)
        .bind(payload.sync_id)
        .execute(tx.as_mut())
        .await?;
        sqlx::query("delete from discord_sync_runs where sync_id = $1")
            .bind(payload.sync_id)
            .execute(tx.as_mut())
            .await?;

        sqlx::query(
            "update discord_servers set last_full_sync_at = now(), bot_present = true where discord_guild_id = $1",
        )
        .bind(&discord_guild_id)
        .execute(tx.as_mut())
        .await?;
    }
    tx.commit().await?;

    Ok(HttpResponse::NoContent().finish())
}

async fn put_member(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<(String, String)>,
    payload: web::Json<MemberDto>,
) -> Result<HttpResponse, ApiError> {
    authorize(&state, &req)?;
    let (discord_guild_id, discord_user_id) = path.into_inner();
    require_snowflake(&discord_guild_id)?;
    validate_member(&payload)?;
    if payload.user_id != discord_user_id {
        return Err(invalid("Member id does not match the path."));
    }

    let mut tx = state.db_pool.begin().await?;
    if !lock_if_linked(&mut tx, &discord_guild_id).await? {
        return Ok(HttpResponse::NoContent().finish());
    }
    upsert_member(&mut tx, &discord_guild_id, &payload, None).await?;
    tx.commit().await?;

    Ok(HttpResponse::NoContent().finish())
}

async fn delete_member(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<(String, String)>,
) -> Result<HttpResponse, ApiError> {
    authorize(&state, &req)?;
    let (discord_guild_id, discord_user_id) = path.into_inner();
    require_snowflake(&discord_guild_id)?;
    require_snowflake(&discord_user_id)?;

    sqlx::query(
        r#"
        update discord_server_members
        set left_at = now()
        where discord_guild_id = $1
          and discord_user_id = $2
          and left_at is null
        "#,
    )
    .bind(&discord_guild_id)
    .bind(&discord_user_id)
    .execute(&state.db_pool)
    .await?;

    Ok(HttpResponse::NoContent().finish())
}
