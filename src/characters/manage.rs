use actix_web::{HttpRequest, HttpResponse, web};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    api::error::ApiError,
    auth::service as auth_service,
    battlenet::{
        client::BattleNetClient, normalize::normalize_character, service::battlenet_bad_gateway,
    },
    characters::{
        dto::{CharacterRank, CharacterResponseDto, CharacterRole, GameVersion},
        service::{character_not_found, fetch_character_dto},
    },
    guilds::service as guild_service,
    state::AppState,
};

const WOW_CLASSES: [&str; 9] = [
    "warrior", "paladin", "hunter", "rogue", "priest", "shaman", "mage", "warlock", "druid",
];
const REGIONS: [&str; 5] = ["us", "eu", "kr", "tw", "cn"];

#[derive(Debug, Deserialize)]
pub struct CreateCharacterRequestDto {
    pub game_version: String,
    #[serde(flatten)]
    pub fields: CharacterFieldsDto,
    pub user_id: Option<Uuid>,
    pub player_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateCharacterRequestDto {
    #[serde(flatten)]
    pub fields: CharacterFieldsDto,
    pub player_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CharacterFieldsDto {
    pub name: String,
    pub region: String,
    pub server: Option<String>,
    pub class: String,
    pub race: String,
    pub spec: String,
    pub role: String,
    pub rank: String,
}

#[derive(Debug, Deserialize)]
pub struct BindCharacterRequestDto {
    pub user_id: Option<Uuid>,
    pub player_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CharacterLookupQuery {
    pub name: String,
    pub server: String,
    pub region: String,
}

#[derive(Debug, Serialize)]
pub struct CharacterLookupResponseDto {
    pub class: Option<String>,
    pub race: Option<String>,
    pub spec: Option<String>,
    pub faction: Option<String>,
    pub level: Option<i32>,
}

#[derive(Debug, PartialEq)]
struct ValidatedFields {
    name: String,
    region: String,
    server: Option<String>,
    class: String,
    race: String,
    spec: String,
    role: String,
    rank: String,
}

#[derive(Debug, FromRow)]
struct ManagedCharacterRow {
    game_version: String,
    guild_id: Option<Uuid>,
    user_id: Option<Uuid>,
}

pub async fn create_character_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    payload: CreateCharacterRequestDto,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    let role =
        guild_service::require_roster_access(&state.db_pool, guild_id, context.user_id).await?;

    let game_version: GameVersion = payload
        .game_version
        .trim()
        .parse()
        .map_err(|_| validation_failed())?;
    let fields = validate_fields(game_version, &payload.fields)?;

    let (user_id, player_name) = if role.can_manage_roster() {
        if let Some(user_id) = payload.user_id {
            require_active_member(&state.db_pool, guild_id, user_id).await?;
        }
        let player_name = payload
            .user_id
            .is_none()
            .then(|| normalize_player_name(payload.player_name.as_deref()))
            .flatten();
        (payload.user_id, player_name)
    } else {
        // Raiders can only add their own characters.
        if payload
            .user_id
            .is_some_and(|user_id| user_id != context.user_id)
        {
            return Err(ApiError::forbidden(
                "character.manage_required",
                "Only guild admins and officers can add characters for others.",
            ));
        }
        (Some(context.user_id), None)
    };

    let character_id = sqlx::query_scalar::<_, Uuid>(
        r#"
        insert into characters (
            guild_id, game_version, user_id, player_name,
            name, region, server, class, race, spec, role, rank
        )
        values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
        returning id
        "#,
    )
    .bind(guild_id)
    .bind(game_version.as_str())
    .bind(user_id)
    .bind(player_name)
    .bind(&fields.name)
    .bind(&fields.region)
    .bind(&fields.server)
    .bind(&fields.class)
    .bind(&fields.race)
    .bind(&fields.spec)
    .bind(&fields.role)
    .bind(&fields.rank)
    .fetch_one(&state.db_pool)
    .await
    .map_err(map_duplicate_character)?;

    character_response(
        &state,
        HttpResponse::Created(),
        refreshed_cookie,
        character_id,
        context.user_id,
    )
    .await
}

pub async fn update_character_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    character_id: Uuid,
    payload: UpdateCharacterRequestDto,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    let character = load_managed_character(&state.db_pool, character_id, context.user_id).await?;
    let game_version: GameVersion = character
        .game_version
        .parse()
        .map_err(|_| ApiError::internal())?;
    let fields = validate_fields(game_version, &payload.fields)?;
    let player_name = character
        .user_id
        .is_none()
        .then(|| normalize_player_name(payload.player_name.as_deref()))
        .flatten();

    sqlx::query(
        r#"
        update characters
        set name = $2, region = $3, server = $4, class = $5, race = $6,
            spec = $7, role = $8, rank = $9, player_name = $10
        where id = $1
          and deleted_at is null
        "#,
    )
    .bind(character_id)
    .bind(&fields.name)
    .bind(&fields.region)
    .bind(&fields.server)
    .bind(&fields.class)
    .bind(&fields.race)
    .bind(&fields.spec)
    .bind(&fields.role)
    .bind(&fields.rank)
    .bind(player_name)
    .execute(&state.db_pool)
    .await
    .map_err(map_duplicate_character)?;

    character_response(
        &state,
        HttpResponse::Ok(),
        refreshed_cookie,
        character_id,
        context.user_id,
    )
    .await
}

pub async fn delete_character_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    character_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    load_managed_character(&state.db_pool, character_id, context.user_id).await?;

    sqlx::query("update characters set deleted_at = now() where id = $1 and deleted_at is null")
        .bind(character_id)
        .execute(&state.db_pool)
        .await?;

    let mut response = HttpResponse::NoContent();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.finish())
}

/// Binds a character to a guild member, or releases it when `user_id` is absent.
pub async fn bind_character_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    character_id: Uuid,
    payload: BindCharacterRequestDto,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    let character = load_managed_character(&state.db_pool, character_id, context.user_id).await?;
    let guild_id = character.guild_id.ok_or_else(character_not_found)?;

    let role =
        guild_service::require_roster_access(&state.db_pool, guild_id, context.user_id).await?;
    if !role.can_manage_roster() {
        return Err(ApiError::forbidden(
            "character.manage_required",
            "Only guild admins and officers can bind characters.",
        ));
    }
    if let Some(user_id) = payload.user_id {
        require_active_member(&state.db_pool, guild_id, user_id).await?;
    }
    let player_name = payload
        .user_id
        .is_none()
        .then(|| normalize_player_name(payload.player_name.as_deref()))
        .flatten();

    sqlx::query(
        r#"
        update characters
        set user_id = $2, player_name = $3
        where id = $1
          and deleted_at is null
        "#,
    )
    .bind(character_id)
    .bind(payload.user_id)
    .bind(player_name)
    .execute(&state.db_pool)
    .await?;

    character_response(
        &state,
        HttpResponse::Ok(),
        refreshed_cookie,
        character_id,
        context.user_id,
    )
    .await
}

pub async fn lookup_character_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    query: CharacterLookupQuery,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    guild_service::require_roster_access(&state.db_pool, guild_id, context.user_id).await?;

    let name = query.name.trim();
    let realm_slug = query.server.trim().to_ascii_lowercase();
    let region = query.region.trim().to_ascii_lowercase();
    if name.is_empty() || realm_slug.is_empty() || !REGIONS.contains(&region.as_str()) {
        return Err(validation_failed());
    }

    let client = BattleNetClient::new(&state.http_client, &state.config.battlenet);
    let token = client
        .access_token(&region)
        .await
        .map_err(battlenet_bad_gateway)?;
    let profile = client
        .character(&token, &region, &realm_slug, name)
        .await
        .map_err(battlenet_bad_gateway)?
        .ok_or_else(|| {
            ApiError::not_found(
                "battlenet.character_not_found",
                "Battle.net character was not found.",
            )
        })?;
    let summary = normalize_character(&profile, None::<&Value>, &realm_slug, &region);

    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.json(CharacterLookupResponseDto {
        class: summary.class_name.map(|class| class.to_lowercase()),
        race: summary.race_name,
        spec: summary.active_spec_name,
        faction: summary.faction,
        level: summary.level,
    }))
}

async fn character_response(
    state: &AppState,
    mut builder: actix_web::HttpResponseBuilder,
    refreshed_cookie: Option<actix_web::cookie::Cookie<'static>>,
    character_id: Uuid,
    viewer_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let character = fetch_character_dto(&state.db_pool, character_id, viewer_id).await?;
    if let Some(cookie) = refreshed_cookie {
        builder.cookie(cookie);
    }
    Ok(builder.json(CharacterResponseDto { character }))
}

/// The owner, or an admin or officer of the character's guild.
async fn load_managed_character(
    pool: &PgPool,
    character_id: Uuid,
    user_id: Uuid,
) -> Result<ManagedCharacterRow, ApiError> {
    sqlx::query_as::<_, ManagedCharacterRow>(
        r#"
        select c.game_version, c.guild_id, c.user_id
        from characters c
        where c.id = $1
          and c.deleted_at is null
          and (
            c.user_id = $2
            or exists (
                select 1
                from guild_memberships manager
                join guilds g on g.id = manager.guild_id
                where manager.guild_id = c.guild_id
                  and manager.user_id = $2
                  and manager.role in ('admin', 'officer')
                  and manager.deleted_at is null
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

async fn require_active_member(
    pool: &PgPool,
    guild_id: Uuid,
    user_id: Uuid,
) -> Result<(), ApiError> {
    let exists: bool = sqlx::query_scalar(
        r#"
        select exists (
            select 1
            from guild_memberships
            where guild_id = $1
              and user_id = $2
              and deleted_at is null
        )
        "#,
    )
    .bind(guild_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;

    if !exists {
        return Err(ApiError::bad_request(
            "guild.member_not_found",
            "User is not a member of this guild.",
        ));
    }
    Ok(())
}

fn validate_fields(
    game_version: GameVersion,
    fields: &CharacterFieldsDto,
) -> Result<ValidatedFields, ApiError> {
    let name = fields.name.trim();
    let region = fields.region.trim().to_ascii_lowercase();
    let server = fields
        .server
        .as_deref()
        .map(str::trim)
        .filter(|server| !server.is_empty())
        .map(str::to_string);
    let class = fields.class.trim().to_ascii_lowercase();
    let race = fields.race.trim();
    let spec = fields.spec.trim();
    let role = fields.role.trim().to_ascii_lowercase();
    let rank = fields.rank.trim().to_ascii_lowercase();

    let server_is_valid = server.is_some() || game_version.allows_missing_server();
    if name.is_empty()
        || race.is_empty()
        || spec.is_empty()
        || !server_is_valid
        || !REGIONS.contains(&region.as_str())
        || !WOW_CLASSES.contains(&class.as_str())
        || role.parse::<CharacterRole>().is_err()
        || rank.parse::<CharacterRank>().is_err()
    {
        return Err(validation_failed());
    }

    Ok(ValidatedFields {
        name: name.to_string(),
        region,
        server,
        class,
        race: race.to_string(),
        spec: spec.to_string(),
        role,
        rank,
    })
}

fn normalize_player_name(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn validation_failed() -> ApiError {
    ApiError::bad_request(
        "character.validation_failed",
        "Character payload is invalid.",
    )
}

fn map_duplicate_character(error: sqlx::Error) -> ApiError {
    if let sqlx::Error::Database(database_error) = &error
        && database_error.is_unique_violation()
    {
        return ApiError::conflict(
            "character.already_exists",
            "This character is already on the guild roster.",
        );
    }
    error.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(server: Option<&str>) -> CharacterFieldsDto {
        CharacterFieldsDto {
            name: " Kravá ".to_string(),
            region: "EU".to_string(),
            server: server.map(str::to_string),
            class: "Warrior".to_string(),
            race: "Orc".to_string(),
            spec: "Fury".to_string(),
            role: "melee".to_string(),
            rank: "main".to_string(),
        }
    }

    #[test]
    fn validate_fields_normalizes_input() {
        let validated = validate_fields(GameVersion::ClassicAnn, &fields(Some(" spineshatter ")))
            .expect("valid");

        assert_eq!(validated.name, "Kravá");
        assert_eq!(validated.region, "eu");
        assert_eq!(validated.class, "warrior");
        assert_eq!(validated.server.as_deref(), Some("spineshatter"));
    }

    #[test]
    fn server_is_required_except_for_forever() {
        for server in [None, Some("  ")] {
            let error =
                validate_fields(GameVersion::ClassicAnn, &fields(server)).expect_err("invalid");
            assert_eq!(error.code, "character.validation_failed");

            let validated = validate_fields(GameVersion::Forever, &fields(server)).expect("valid");
            assert_eq!(validated.server, None);
        }
    }

    #[test]
    fn validate_fields_rejects_unknown_values() {
        let cases: [fn(&mut CharacterFieldsDto); 4] = [
            |f| f.class = "deathknight".to_string(),
            |f| f.role = "healer".to_string(),
            |f| f.rank = "trial".to_string(),
            |f| f.region = "moon".to_string(),
        ];
        for mutate in cases {
            let mut invalid = fields(Some("spineshatter"));
            mutate(&mut invalid);
            assert!(validate_fields(GameVersion::ClassicAnn, &invalid).is_err());
        }
    }
}
