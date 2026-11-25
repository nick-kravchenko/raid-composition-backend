//! Main/alt resolution: a manual override, then the guild's in-game rank mapping, then alt.
use std::collections::HashSet;

use actix_web::{HttpRequest, HttpResponse, web};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    api::error::ApiError,
    auth::service as auth_service,
    characters::dto::{CharacterRank, GameVersion},
    guilds::service as guild_service,
    state::AppState,
};

const MAX_GUILD_RANK: i32 = 99;
const MAX_NAME_CHARS: usize = 30;

#[derive(Debug, Deserialize)]
pub struct SaveRankMappingsRequestDto {
    pub game_version: GameVersion,
    pub mappings: Vec<RankMappingDto>,
}

#[derive(Debug, Deserialize)]
pub struct RankMappingDto {
    pub guild_rank: i32,
    pub character_rank: Option<CharacterRank>,
    pub name: Option<String>,
}

impl RankMappingDto {
    fn name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }
}

#[derive(Debug, Serialize, FromRow)]
struct GuildRankRow {
    game_version: String,
    guild_rank: i32,
    guild_rank_name: Option<String>,
    character_rank: Option<String>,
    character_count: i64,
}

#[derive(Debug, Serialize)]
struct GuildRanksResponseDto {
    ranks: Vec<GuildRankRow>,
}

/// Every character that has evidence on this provider roster, current or past.
pub async fn recompute_roster_ranks(
    tx: &mut Transaction<'_, Postgres>,
    bnet_guild_id: Uuid,
) -> Result<(), ApiError> {
    sqlx::query(
        r#"
        with roster as (
            select c.id
            from characters c
            join bnet_character_identities bi on bi.character_id = c.id
            join bnet_roster_members rm on rm.character_id = c.id and rm.bnet_guild_id = $1
            order by bi.provider_id
            for update of c
        )
        update characters c
        set rank = character_effective_rank(c.id, c.rank_override)
        from roster
        where c.id = roster.id
          and c.rank is distinct from character_effective_rank(c.id, c.rank_override)
        "#,
    )
    .bind(bnet_guild_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn list_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    require_leader(&state.db_pool, guild_id, context.user_id).await?;
    ranks_response(&state.db_pool, guild_id, refreshed_cookie).await
}

/// Replaces one game's rank names and mapping. Ranks without a mapping count as alt; overrides are
/// never touched.
pub async fn save_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    payload: SaveRankMappingsRequestDto,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    require_leader(&state.db_pool, guild_id, context.user_id).await?;
    validate(&payload.mappings)?;
    let game = payload.game_version.as_str();

    let mut tx = state.db_pool.begin().await?;
    let (bnet_guild_id, provider_id) = sqlx::query_as::<_, (Uuid, i64)>(
        "select id, provider_id from bnet_guilds where guild_id = $1 and game_version = $2",
    )
    .bind(guild_id)
    .bind(game)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        ApiError::conflict(
            "guild.roster_not_imported",
            "Import this game's guild from Battle.net before mapping its ranks.",
        )
    })?;
    // The roster import takes this lock first too, so neither side works from the other's old state.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("bnet-guild:{game}:{provider_id}"))
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from guild_rank_mappings where guild_id = $1 and game_version = $2")
        .bind(guild_id)
        .bind(game)
        .execute(&mut *tx)
        .await?;
    for mapping in &payload.mappings {
        if mapping.character_rank.is_none() && mapping.name().is_none() {
            continue;
        }
        sqlx::query(
            "insert into guild_rank_mappings (guild_id, game_version, guild_rank, character_rank, name) values ($1, $2, $3, $4, $5)",
        )
        .bind(guild_id)
        .bind(game)
        .bind(mapping.guild_rank)
        .bind(mapping.character_rank.map(CharacterRank::as_str))
        .bind(mapping.name())
        .execute(&mut *tx)
        .await?;
    }
    recompute_roster_ranks(&mut tx, bnet_guild_id).await?;
    tx.commit().await?;

    ranks_response(&state.db_pool, guild_id, refreshed_cookie).await
}

async fn require_leader(pool: &PgPool, guild_id: Uuid, user_id: Uuid) -> Result<(), ApiError> {
    let role = guild_service::require_roster_access(pool, guild_id, user_id).await?;
    if !role.can_manage_roster() {
        return Err(ApiError::forbidden(
            "guild.manage_required",
            "Guild management permission is required.",
        ));
    }
    Ok(())
}

fn validate(mappings: &[RankMappingDto]) -> Result<(), ApiError> {
    let mut seen = HashSet::new();
    if mappings.iter().any(|m| {
        !(0..=MAX_GUILD_RANK).contains(&m.guild_rank)
            || !seen.insert(m.guild_rank)
            || m.name()
                .is_some_and(|name| name.chars().count() > MAX_NAME_CHARS)
    }) {
        return Err(ApiError::bad_request(
            "guild.invalid_rank_mapping",
            "Rank mapping is invalid.",
        ));
    }
    Ok(())
}

async fn ranks_response(
    pool: &PgPool,
    guild_id: Uuid,
    refreshed_cookie: Option<actix_web::cookie::Cookie<'static>>,
) -> Result<HttpResponse, ApiError> {
    // Ranks in use on the current rosters, plus configured ranks nobody holds at the moment.
    let ranks = sqlx::query_as::<_, GuildRankRow>(
        r#"
        with held as (
            select bg.game_version, rm.guild_rank, max(rm.guild_rank_name) as guild_rank_name,
                count(*) as character_count
            from bnet_guilds bg
            join bnet_roster_members rm on rm.bnet_guild_id = bg.id and rm.active
            join characters c on c.id = rm.character_id and c.deleted_at is null
            where bg.guild_id = $1
            group by bg.game_version, rm.guild_rank
        ), mapped as (
            select game_version, guild_rank, character_rank, name
            from guild_rank_mappings
            where guild_id = $1
        )
        select game_version, guild_rank, mapped.character_rank,
            coalesce(mapped.name, held.guild_rank_name) as guild_rank_name,
            coalesce(held.character_count, 0) as character_count
        from held
        full join mapped using (game_version, guild_rank)
        order by game_version, guild_rank
        "#,
    )
    .bind(guild_id)
    .fetch_all(pool)
    .await?;
    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.json(GuildRanksResponseDto { ranks }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping(guild_rank: i32) -> RankMappingDto {
        RankMappingDto {
            guild_rank,
            character_rank: Some(CharacterRank::Main),
            name: None,
        }
    }

    #[test]
    fn mappings_need_distinct_ranks_in_range() {
        assert!(validate(&[]).is_ok());
        assert!(validate(&[mapping(0), mapping(9)]).is_ok());
        assert!(validate(&[mapping(3), mapping(3)]).is_err());
        assert!(validate(&[mapping(-1)]).is_err());
        assert!(validate(&[mapping(MAX_GUILD_RANK + 1)]).is_err());
        let named = |name: &str| RankMappingDto {
            name: Some(name.to_string()),
            ..mapping(1)
        };
        assert!(validate(&[named(&"ї".repeat(MAX_NAME_CHARS))]).is_ok());
        assert!(validate(&[named(&"x".repeat(MAX_NAME_CHARS + 1))]).is_err());
        assert_eq!(named(" Officer ").name(), Some("Officer"));
        assert_eq!(named("  ").name(), None);
    }
}
