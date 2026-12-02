use actix_web::{HttpRequest, HttpResponse, web};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    api::error::ApiError,
    auth::service as auth_service,
    characters::dto::{
        CharacterBattleNetSnapshotDto, CharacterDto, CharacterOwnerDto, CharacterRank,
        CharacterResponseDto, CharacterRole, CharacterWarcraftLogsSnapshotDto,
        CharactersResponseDto,
    },
    guilds::service as guild_service,
    state::AppState,
};

#[derive(Debug, FromRow)]
struct CharacterRow {
    id: Uuid,
    level: Option<i32>,
    guild_id: Option<Uuid>,
    game_version: String,
    user_id: Option<Uuid>,
    player_name: Option<String>,
    owner_discord_id: Option<String>,
    owner_display_name: Option<String>,
    owner_server_nick: Option<String>,
    can_manage: bool,
    provider_managed: bool,
    can_release_owner: bool,
    name: String,
    region: String,
    server: Option<String>,
    class: String,
    race: String,
    spec: String,
    role: String,
    spec_manual: bool,
    talents: Option<Value>,
    talent_spec: Option<String>,
    rank: String,
    rank_override: Option<String>,
    automatic_rank: String,
    guild_rank: Option<i32>,
    guild_rank_name: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    battlenet_snapshot_character_id: Option<Uuid>,
    battlenet_character_id: Option<i64>,
    battlenet_race_id: Option<i32>,
    battlenet_race_name: Option<String>,
    battlenet_class_id: Option<i32>,
    battlenet_class_name: Option<String>,
    battlenet_gender: Option<String>,
    battlenet_faction: Option<String>,
    battlenet_level: Option<i32>,
    battlenet_active_spec_id: Option<i32>,
    battlenet_active_spec_name: Option<String>,
    battlenet_average_item_level: Option<i32>,
    battlenet_equipped_item_level: Option<i32>,
    battlenet_avatar_url: Option<String>,
    battlenet_main_raw_url: Option<String>,
    battlenet_equipment: Option<Value>,
    battlenet_fetched_at: Option<DateTime<Utc>>,
    battlenet_error: Option<String>,
    battlenet_created_at: Option<DateTime<Utc>>,
    battlenet_updated_at: Option<DateTime<Utc>>,
    warcraftlogs_snapshot_character_id: Option<Uuid>,
    warcraftlogs_character_id: Option<i64>,
    warcraftlogs_gear: Option<Value>,
    warcraftlogs_rankings: Option<Value>,
    warcraftlogs_best_performance_average: Option<f64>,
    warcraftlogs_median_performance_average: Option<f64>,
    warcraftlogs_total_kills: Option<i32>,
    warcraftlogs_fetched_at: Option<DateTime<Utc>>,
    warcraftlogs_error: Option<String>,
    warcraftlogs_partial: Option<bool>,
    warcraftlogs_created_at: Option<DateTime<Utc>>,
    warcraftlogs_updated_at: Option<DateTime<Utc>>,
}

const CHARACTER_JOINS: &str = r#"
        from characters c
        left join discord_identities owner_identity on owner_identity.user_id = c.user_id
        left join discord_profiles owner_profile on owner_profile.discord_identity_id = owner_identity.id
        left join guild_discord_links owner_link on owner_link.guild_id = c.guild_id
        left join discord_server_members owner_member
               on owner_member.discord_guild_id = owner_link.discord_guild_id
              and owner_member.discord_user_id = owner_identity.discord_user_id
              and owner_member.left_at is null
        left join character_battlenet_snapshots b on b.character_id = c.id
        left join character_warcraftlogs_snapshots w on w.character_id = c.id
"#;

#[derive(Debug, FromRow)]
pub(crate) struct RefreshableCharacter {
    pub id: Uuid,
    /// The name providers look the character up by: Battle.net's slug on Forever.
    pub name: String,
    /// The name as the roster shows it.
    pub display_name: String,
    pub region: String,
    pub server: String,
    pub game_version: String,
    pub role: String,
    pub guild_id: Option<Uuid>,
}

pub async fn list_guild_characters_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    guild_service::require_roster_access(&state.db_pool, guild_id, context.user_id).await?;

    let characters = sqlx::query_as::<_, CharacterRow>(sqlx::AssertSqlSafe(format!(
        r#"
        select {}
        {}
        where c.guild_id = $1
          and c.deleted_at is null
        order by c.created_at asc
        "#,
        select_character_columns(),
        CHARACTER_JOINS
    )))
    .bind(guild_id)
    .bind(context.user_id)
    .fetch_all(&state.db_pool)
    .await?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        CharactersResponseDto {
            characters: characters
                .into_iter()
                .map(character_row_to_dto)
                .collect::<Result<Vec<_>, _>>()?,
        },
    ))
}

pub async fn get_character_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    character_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;

    let character = fetch_character_dto(&state.db_pool, character_id, context.user_id).await?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        CharacterResponseDto { character },
    ))
}

/// A character the viewer may see: their own, or one on a guild roster they can read.
pub(crate) async fn fetch_character_dto(
    pool: &PgPool,
    character_id: Uuid,
    viewer_id: Uuid,
) -> Result<CharacterDto, ApiError> {
    let character = sqlx::query_as::<_, CharacterRow>(sqlx::AssertSqlSafe(format!(
        r#"
        select {}
        {}
        where c.id = $1
          and c.deleted_at is null
          and (
            c.user_id = $2
            or exists (
                select 1
                from guild_memberships viewer
                join guilds g on g.id = viewer.guild_id
                where viewer.guild_id = c.guild_id
                  and viewer.user_id = $2
                  and viewer.role <> 'applicant'
                  and viewer.deleted_at is null
                  and g.deleted_at is null
            )
          )
        "#,
        select_character_columns(),
        CHARACTER_JOINS
    )))
    .bind(character_id)
    .bind(viewer_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(character_not_found)?;

    character_row_to_dto(character)
}

/// Provider refreshes run for the owner or a guild admin or officer. Forever has no confirmed API
/// support yet, so its characters are maintained by hand.
/// A character whose Battle.net or Warcraft Logs data the user may refresh: their own, or any in
/// a guild they belong to past the applicant stage. The data is public, so viewing the page is
/// reason enough to bring it up to date.
pub(crate) async fn load_refreshable_character(
    pool: &PgPool,
    user_id: Uuid,
    character_id: Uuid,
) -> Result<RefreshableCharacter, ApiError> {
    sqlx::query_as::<_, RefreshableCharacter>(
        r#"
        select c.id,
               case when c.game_version = 'forever'
                    then coalesce((select bi.slug from bnet_character_identities bi where bi.character_id = c.id),
                                  replace(lower(c.name), ' ', '-'))
                    else c.name end as name,
               c.name as display_name,
               c.region, coalesce(c.server, '') as server, c.game_version, c.role, c.guild_id
        from characters c
        where c.id = $1
          and c.game_version in ('classicann', 'forever')
          and (c.game_version = 'forever' or c.server is not null)
          and c.deleted_at is null
          and (
            c.user_id = $2
            or exists (
                select 1
                from guild_memberships member
                join guilds g on g.id = member.guild_id
                where member.guild_id = c.guild_id
                  and member.user_id = $2
                  and member.role <> 'applicant'
                  and member.deleted_at is null
                  and g.deleted_at is null
            )
          )
        "#,
    )
    .bind(character_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(character_not_found)
}

fn select_character_columns() -> &'static str {
    r#"
        c.id,
        c.guild_id,
        c.game_version,
        c.user_id,
        c.player_name,
        owner_identity.discord_user_id as owner_discord_id,
        -- What the guild's Discord server shows, falling back to the login profile.
        coalesce(
            owner_member.nick,
            owner_member.global_name,
            owner_profile.global_name,
            owner_member.username,
            owner_profile.username
        ) as owner_display_name,
        owner_member.nick as owner_server_nick,
        (
            c.user_id is not distinct from $2
            or exists (
                select 1
                from guild_memberships manager
                join guilds manager_guild on manager_guild.id = manager.guild_id
                where manager.guild_id = c.guild_id
                  and manager.user_id = $2
                  and manager.role in ('admin', 'officer')
                  and manager.deleted_at is null
                  and manager_guild.deleted_at is null
            )
        ) as can_manage,
        exists(select 1 from bnet_character_identities bi where bi.character_id=c.id) as provider_managed,
        (
            c.user_id is not null
            and exists (
                select 1
                from guild_memberships leader
                join guilds leader_guild on leader_guild.id = leader.guild_id
                where leader.guild_id = c.guild_id
                  and leader.user_id = $2
                  and leader.role in ('admin', 'officer')
                  and leader.deleted_at is null
                  and leader_guild.deleted_at is null
                  and not exists (
                    select 1
                    from bnet_owned_characters oc
                    join bnet_connections bc on bc.id = oc.connection_id
                    where oc.character_id = c.id
                      and oc.active
                      and (
                        leader.role <> 'admin'
                        or (not bc.reconnect_required and bc.token_expires_at > clock_timestamp())
                      )
                  )
            )
        ) as can_release_owner,
        c.name,
        c.region,
        c.server,
        c.class,
        c.race,
        c.spec,
        c.role,
        c.spec_manual,
        (select t.trees from character_talents t where t.character_id = c.id) as talents,
        (select t.spec from character_talents t where t.character_id = c.id) as talent_spec,
        c.rank,
        c.rank_override,
        greatest(c.level, b.level) as level,
        character_effective_rank(c.id, null) as automatic_rank,
        (select rm.guild_rank from bnet_roster_members rm where rm.character_id = c.id and rm.active limit 1) as guild_rank,
        (
            select coalesce(m.name, rm.guild_rank_name)
            from bnet_roster_members rm
            join bnet_guilds bg on bg.id = rm.bnet_guild_id
            left join guild_rank_mappings m
                on m.guild_id = bg.guild_id
                and m.game_version = bg.game_version
                and m.guild_rank = rm.guild_rank
            where rm.character_id = c.id and rm.active
            limit 1
        ) as guild_rank_name,
        c.created_at,
        c.updated_at,
        c.deleted_at,
        b.character_id as battlenet_snapshot_character_id,
        b.battlenet_character_id,
        b.race_id as battlenet_race_id,
        b.race_name as battlenet_race_name,
        b.class_id as battlenet_class_id,
        b.class_name as battlenet_class_name,
        b.gender as battlenet_gender,
        b.faction as battlenet_faction,
        b.level as battlenet_level,
        b.active_spec_id as battlenet_active_spec_id,
        b.active_spec_name as battlenet_active_spec_name,
        b.average_item_level as battlenet_average_item_level,
        b.equipped_item_level as battlenet_equipped_item_level,
        b.avatar_url as battlenet_avatar_url,
        b.main_raw_url as battlenet_main_raw_url,
        b.equipment as battlenet_equipment,
        b.fetched_at as battlenet_fetched_at,
        b.error as battlenet_error,
        b.created_at as battlenet_created_at,
        b.updated_at as battlenet_updated_at,
        w.character_id as warcraftlogs_snapshot_character_id,
        w.warcraftlogs_character_id,
        w.gear as warcraftlogs_gear,
        w.rankings as warcraftlogs_rankings,
        w.best_performance_average as warcraftlogs_best_performance_average,
        w.median_performance_average as warcraftlogs_median_performance_average,
        w.total_kills as warcraftlogs_total_kills,
        w.fetched_at as warcraftlogs_fetched_at,
        w.error as warcraftlogs_error,
        w.partial as warcraftlogs_partial,
        w.created_at as warcraftlogs_created_at,
        w.updated_at as warcraftlogs_updated_at
    "#
}

fn character_row_to_dto(row: CharacterRow) -> Result<CharacterDto, ApiError> {
    let battlenet = battlenet_snapshot_to_dto(&row)?;
    let warcraftlogs = warcraftlogs_snapshot_to_dto(&row)?;
    let owner = row.owner_discord_id.map(|discord_id| CharacterOwnerDto {
        discord_id,
        display_name: row.owner_display_name,
        server_nick: row.owner_server_nick,
    });

    Ok(CharacterDto {
        id: row.id,
        level: row.level,
        guild_id: row.guild_id,
        game_version: row.game_version.parse().map_err(|_| ApiError::internal())?,
        user_id: row.user_id,
        player_name: row.player_name,
        owner,
        can_manage: row.can_manage,
        provider_managed: row.provider_managed,
        can_release_owner: row.can_release_owner,
        name: row.name,
        region: row.region,
        server: row.server,
        class: row.class,
        race: row.race,
        spec: row.spec,
        role: parse_role(&row.role)?,
        spec_manual: row.spec_manual,
        talents: row.talents,
        talent_spec: row.talent_spec,
        rank: parse_rank(&row.rank)?,
        rank_override: row.rank_override.as_deref().map(parse_rank).transpose()?,
        automatic_rank: parse_rank(&row.automatic_rank)?,
        guild_rank: row.guild_rank,
        guild_rank_name: row.guild_rank_name,
        battlenet,
        warcraftlogs,
        created_at: row.created_at,
        updated_at: row.updated_at,
        deleted_at: row.deleted_at,
    })
}

fn battlenet_snapshot_to_dto(
    row: &CharacterRow,
) -> Result<Option<CharacterBattleNetSnapshotDto>, ApiError> {
    if row.battlenet_snapshot_character_id.is_none() {
        return Ok(None);
    }

    Ok(Some(CharacterBattleNetSnapshotDto {
        battlenet_character_id: row.battlenet_character_id,
        race_id: row.battlenet_race_id,
        race_name: row.battlenet_race_name.clone(),
        class_id: row.battlenet_class_id,
        class_name: row.battlenet_class_name.clone(),
        gender: row.battlenet_gender.clone(),
        faction: row.battlenet_faction.clone(),
        level: row.battlenet_level,
        active_spec_id: row.battlenet_active_spec_id,
        active_spec_name: row.battlenet_active_spec_name.clone(),
        average_item_level: row.battlenet_average_item_level,
        equipped_item_level: row.battlenet_equipped_item_level,
        avatar_url: row.battlenet_avatar_url.clone(),
        main_raw_url: row.battlenet_main_raw_url.clone(),
        equipment: row.battlenet_equipment.clone(),
        fetched_at: row.battlenet_fetched_at,
        error: row.battlenet_error.clone(),
        created_at: row.battlenet_created_at.ok_or_else(ApiError::internal)?,
        updated_at: row.battlenet_updated_at.ok_or_else(ApiError::internal)?,
    }))
}

fn warcraftlogs_snapshot_to_dto(
    row: &CharacterRow,
) -> Result<Option<CharacterWarcraftLogsSnapshotDto>, ApiError> {
    if row.warcraftlogs_snapshot_character_id.is_none() {
        return Ok(None);
    }

    Ok(Some(CharacterWarcraftLogsSnapshotDto {
        warcraftlogs_character_id: row.warcraftlogs_character_id,
        gear: row.warcraftlogs_gear.clone(),
        rankings: row.warcraftlogs_rankings.clone(),
        best_performance_average: row.warcraftlogs_best_performance_average,
        median_performance_average: row.warcraftlogs_median_performance_average,
        total_kills: row
            .warcraftlogs_total_kills
            .ok_or_else(ApiError::internal)?,
        fetched_at: row.warcraftlogs_fetched_at,
        error: row.warcraftlogs_error.clone(),
        partial: row.warcraftlogs_partial.ok_or_else(ApiError::internal)?,
        created_at: row.warcraftlogs_created_at.ok_or_else(ApiError::internal)?,
        updated_at: row.warcraftlogs_updated_at.ok_or_else(ApiError::internal)?,
    }))
}

fn parse_role(value: &str) -> Result<CharacterRole, ApiError> {
    value.parse().map_err(|_| ApiError::internal())
}

fn parse_rank(value: &str) -> Result<CharacterRank, ApiError> {
    value.parse().map_err(|_| ApiError::internal())
}

pub(crate) fn character_not_found() -> ApiError {
    ApiError::not_found("character.not_found", "Character was not found.")
}

fn json_response<T: serde::Serialize>(
    mut builder: actix_web::HttpResponseBuilder,
    refreshed_cookie: Option<actix_web::cookie::Cookie<'static>>,
    payload: T,
) -> HttpResponse {
    if let Some(cookie) = refreshed_cookie {
        builder.cookie(cookie);
    }
    builder.json(payload)
}
