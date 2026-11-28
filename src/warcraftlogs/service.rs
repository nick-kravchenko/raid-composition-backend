use std::time::Duration;

use actix_web::{HttpRequest, HttpResponse, web};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    api::error::ApiError,
    auth::service as auth_service,
    characters::service::{RefreshableCharacter, load_refreshable_character},
    state::AppState,
    warcraftlogs::{
        budget,
        client::{WarcraftLogsClient, WarcraftLogsError},
        dto::GuildMembersResponse,
        normalize::{LOGS_VERSION, RaidLogs, normalize_raid_logs, same_character_name},
        queries::{GUILD_MEMBERS, Metric, character_rankings_query},
        raids::{Site, raids_for},
    },
};

/// Guild member lists are paged 100 at a time; no guild needs more than this.
const MAX_GUILD_MEMBER_PAGES: i64 = 10;

#[derive(Debug, FromRow)]
struct SnapshotRow {
    character_id: Uuid,
    warcraftlogs_character_id: Option<i64>,
    rankings: Option<Value>,
    best_performance_average: Option<f64>,
    median_performance_average: Option<f64>,
    total_kills: i32,
    fetched_at: Option<DateTime<Utc>>,
    error: Option<String>,
    partial: bool,
}

#[derive(Debug, Clone)]
pub struct SnapshotDraft {
    pub character_id: Uuid,
    pub warcraftlogs_character_id: Option<i64>,
    pub rankings: Value,
    pub best_performance_average: Option<f64>,
    pub median_performance_average: Option<f64>,
    pub total_kills: i32,
    pub raw: Value,
}

#[derive(Debug, Serialize)]
pub struct WarcraftLogsSnapshotResponseDto {
    pub snapshot: WarcraftLogsSnapshotDto,
}

#[derive(Debug, Serialize)]
pub struct WarcraftLogsSnapshotDto {
    pub character_id: Uuid,
    pub warcraftlogs_character_id: Option<i64>,
    pub rankings: Option<Value>,
    pub best_performance_average: Option<f64>,
    pub median_performance_average: Option<f64>,
    pub total_kills: i32,
    pub fetched_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub partial: bool,
}

pub async fn refresh_character_warcraftlogs_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    character_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;

    let snapshot = refresh_character_snapshot(&state, context.user_id, character_id).await?;

    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.json(WarcraftLogsSnapshotResponseDto {
        snapshot: snapshot_row_to_dto(snapshot),
    }))
}

async fn refresh_character_snapshot(
    state: &AppState,
    user_id: Uuid,
    character_id: Uuid,
) -> Result<SnapshotRow, ApiError> {
    let character = load_refreshable_character(&state.db_pool, user_id, character_id).await?;
    // Logs change only when a raid is logged, so each character asks Warcraft Logs at most once
    // per refresh interval, whoever opens the page; a miss is remembered as long as a hit.
    if let Some(recent) = recent_snapshot(state, character.id).await? {
        return match recent.error {
            Some(_) => Err(character_not_found()),
            None => Ok(recent),
        };
    }
    let Some((site, raids)) = raids_for(&character.game_version) else {
        return Err(ApiError::not_found(
            "warcraftlogs.game_not_supported",
            "Warcraft Logs has no raids for this game.",
        ));
    };

    let client = WarcraftLogsClient::new(&state.http_client, &state.config.warcraftlogs);
    let token = access_token(state, &client).await?;

    let known_id = known_warcraftlogs_id(&state.db_pool, character.id).await?;
    let warcraftlogs_id = match (site, known_id) {
        (_, Some(id)) => Some(id),
        // Forever characters cannot be found by name, only in their guild's member list.
        (Site::Main, None) => {
            let Some(id) = find_in_guild(state, &client, &token, &character).await? else {
                record_miss(&state.db_pool, character.id).await?;
                return Err(character_not_found());
            };
            delay_between_wcl_calls(state.config.warcraftlogs.api_delay_ms).await;
            Some(id)
        }
        (Site::Fresh, None) => None,
    };
    let variables = match warcraftlogs_id {
        Some(id) => json!({ "id": id }),
        None => json!({
            "name": character.name.trim(),
            "serverSlug": character.server.trim().to_ascii_lowercase(),
            "serverRegion": character.region.trim().to_ascii_lowercase(),
        }),
    };

    let metric = Metric::for_role(&character.role);
    let response = query::<Value>(
        state,
        &client,
        site,
        &token,
        &character_rankings_query(raids, metric),
        variables,
    )
    .await?;
    let Some(wcl_character) = response
        .pointer("/characterData/character")
        .filter(|character| !character.is_null())
    else {
        record_miss(&state.db_pool, character.id).await?;
        return Err(character_not_found());
    };

    let logs = normalize_raid_logs(wcl_character, raids, metric);
    let snapshot = build_snapshot(
        character.id,
        wcl_character.get("id").and_then(Value::as_i64),
        logs,
        wcl_character.clone(),
    );
    upsert_snapshot(&state.db_pool, snapshot).await
}

/// The character's id among its guild's members on Warcraft Logs.
async fn find_in_guild(
    state: &AppState,
    client: &WarcraftLogsClient<'_>,
    token: &str,
    character: &RefreshableCharacter,
) -> Result<Option<i64>, ApiError> {
    let guild_id: Option<i64> = match character.guild_id {
        Some(guild) => sqlx::query_scalar("select warcraftlogs_guild_id from guilds where id = $1")
            .bind(guild)
            .fetch_optional(&state.db_pool)
            .await?
            .flatten(),
        None => None,
    };
    let Some(guild_id) = guild_id else {
        return Err(ApiError::conflict(
            "warcraftlogs.guild_link_missing",
            "Add the guild's Warcraft Logs link in guild settings to see Forever logs.",
        ));
    };

    for page in 1..=MAX_GUILD_MEMBER_PAGES {
        let response = query::<GuildMembersResponse>(
            state,
            client,
            Site::Main,
            token,
            GUILD_MEMBERS,
            json!({ "id": guild_id, "page": page }),
        )
        .await?;
        let Some(guild) = response.guild_data.guild else {
            break;
        };
        if let Some(member) = guild
            .members
            .data
            .iter()
            .find(|member| same_character_name(&member.name, &character.display_name))
        {
            return Ok(Some(member.id));
        }
        if !guild.members.has_more_pages {
            break;
        }
    }
    Ok(None)
}

/// The cached token, or a new one paid for from the hourly allowance.
async fn access_token(
    state: &AppState,
    client: &WarcraftLogsClient<'_>,
) -> Result<String, ApiError> {
    if let Some(token) = WarcraftLogsClient::cached_token() {
        return Ok(token);
    }
    budget::take_call(state).await?;
    match client.access_token().await {
        Ok(token) => Ok(token),
        Err(error) => Err(upstream_error(state, error).await),
    }
}

/// One GraphQL call, paid for from the hourly allowance.
async fn query<T: DeserializeOwned>(
    state: &AppState,
    client: &WarcraftLogsClient<'_>,
    site: Site,
    token: &str,
    query: &str,
    variables: Value,
) -> Result<T, ApiError> {
    budget::take_call(state).await?;
    match client.query_site(site, token, query, variables).await {
        Ok(data) => Ok(data),
        Err(error) => Err(upstream_error(state, error).await),
    }
}

/// A 429 means the quota is spent: every call stops for a while instead of making it worse.
async fn upstream_error(state: &AppState, error: WarcraftLogsError) -> ApiError {
    if let WarcraftLogsError::HttpStatus { status, .. } = &error
        && *status == StatusCode::TOO_MANY_REQUESTS
    {
        budget::pause(state).await;
        return budget::busy();
    }
    wcl_bad_gateway(error)
}

fn character_not_found() -> ApiError {
    ApiError::not_found(
        "warcraftlogs.character_not_found",
        "Warcraft Logs has no logs for this character.",
    )
}

/// Remembers that Warcraft Logs has no such character, keeping any logs found before.
async fn record_miss(pool: &PgPool, character_id: Uuid) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        insert into character_warcraftlogs_snapshots (character_id, fetched_at, error)
        values ($1, now(), 'not_found')
        on conflict (character_id) do update
        set fetched_at = now(), error = 'not_found'
        "#,
    )
    .bind(character_id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn known_warcraftlogs_id(pool: &PgPool, character_id: Uuid) -> Result<Option<i64>, ApiError> {
    Ok(sqlx::query_scalar(
        "select warcraftlogs_character_id from character_warcraftlogs_snapshots where character_id = $1",
    )
    .bind(character_id)
    .fetch_optional(pool)
    .await?
    .flatten())
}

/// The character's logs or miss from within the refresh interval. Logs saved in an older shape
/// do not count, so they are replaced at once.
async fn recent_snapshot(
    state: &AppState,
    character_id: Uuid,
) -> Result<Option<SnapshotRow>, ApiError> {
    Ok(sqlx::query_as::<_, SnapshotRow>(
        r#"
        select character_id, warcraftlogs_character_id, rankings, best_performance_average,
               median_performance_average, total_kills, fetched_at, error, partial
        from character_warcraftlogs_snapshots
        where character_id = $1
          and (error is not null or (rankings ->> 'version')::int = $3)
          and fetched_at > now() - make_interval(mins => $2)
        "#,
    )
    .bind(character_id)
    .bind(i32::try_from(state.config.warcraftlogs.refresh_interval_minutes).unwrap_or(i32::MAX))
    .bind(LOGS_VERSION as i32)
    .fetch_optional(&state.db_pool)
    .await?)
}

pub fn build_snapshot(
    character_id: Uuid,
    warcraftlogs_character_id: Option<i64>,
    logs: RaidLogs,
    raw: Value,
) -> SnapshotDraft {
    SnapshotDraft {
        character_id,
        warcraftlogs_character_id,
        rankings: logs.value,
        best_performance_average: logs.best_performance_average,
        median_performance_average: logs.median_performance_average,
        total_kills: logs.total_kills,
        raw,
    }
}

/// Gear is no longer read from logs; Battle.net reports what the character wears.
async fn upsert_snapshot(
    db_pool: &PgPool,
    snapshot: SnapshotDraft,
) -> Result<SnapshotRow, ApiError> {
    sqlx::query_as::<_, SnapshotRow>(
        r#"
        insert into character_warcraftlogs_snapshots (
            character_id,
            warcraftlogs_character_id,
            gear,
            rankings,
            best_performance_average,
            median_performance_average,
            total_kills,
            fetched_at,
            error,
            partial,
            raw
        )
        values ($1, $2, null, $3, $4, $5, $6, now(), null, false, $7)
        on conflict (character_id) do update
        set warcraftlogs_character_id = excluded.warcraftlogs_character_id,
            gear = null,
            rankings = excluded.rankings,
            best_performance_average = excluded.best_performance_average,
            median_performance_average = excluded.median_performance_average,
            total_kills = excluded.total_kills,
            fetched_at = excluded.fetched_at,
            error = null,
            partial = false,
            raw = excluded.raw
        returning character_id, warcraftlogs_character_id, rankings, best_performance_average,
               median_performance_average, total_kills, fetched_at, error, partial
        "#,
    )
    .bind(snapshot.character_id)
    .bind(snapshot.warcraftlogs_character_id)
    .bind(snapshot.rankings)
    .bind(snapshot.best_performance_average)
    .bind(snapshot.median_performance_average)
    .bind(snapshot.total_kills)
    .bind(snapshot.raw)
    .fetch_one(db_pool)
    .await
    .map_err(ApiError::from)
}

fn snapshot_row_to_dto(row: SnapshotRow) -> WarcraftLogsSnapshotDto {
    WarcraftLogsSnapshotDto {
        character_id: row.character_id,
        warcraftlogs_character_id: row.warcraftlogs_character_id,
        rankings: row.rankings,
        best_performance_average: row.best_performance_average,
        median_performance_average: row.median_performance_average,
        total_kills: row.total_kills,
        fetched_at: row.fetched_at,
        error: row.error,
        partial: row.partial,
    }
}

async fn delay_between_wcl_calls(delay_ms: u64) {
    if delay_ms > 0 {
        actix_web::rt::time::sleep(Duration::from_millis(delay_ms)).await;
    }
}

fn wcl_bad_gateway(error: WarcraftLogsError) -> ApiError {
    eprintln!("warcraft logs error: {error}");
    ApiError::bad_gateway(
        "warcraftlogs.upstream_failed",
        "Warcraft Logs request failed.",
    )
}
