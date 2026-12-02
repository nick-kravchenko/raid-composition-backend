use std::collections::{HashMap, HashSet};

use actix_web::{HttpRequest, HttpResponse, web};
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool, types::Json};
use uuid::Uuid;

use crate::{
    api::error::ApiError,
    auth::service as auth_service,
    characters::dto::GameVersion,
    compositions::dto::{
        CompositionDto, CompositionRaidDto, CompositionResponseDto, CompositionsQuery,
        CompositionsResponseDto, CreateCompositionRequestDto, FlexDto, FlexSpecDto,
        UpdateCompositionRequestDto,
    },
    guilds::service as guild_service,
    state::AppState,
};

const RAID_SIZES: [i32; 4] = [10, 20, 25, 40];
const MAX_RAIDS: usize = 20;
const MAX_TITLE_CHARS: usize = 100;
const MAX_NAME_CHARS: usize = 100;
const MAX_SPEC_CHARS: usize = 32;
const FLEX_ROLES: [&str; 4] = ["tank", "heal", "melee", "ranged"];

#[derive(Debug, FromRow)]
struct CompositionRow {
    id: Uuid,
    number: i32,
    guild_id: Uuid,
    game_version: String,
    name: String,
    raid_size: i32,
    raids: Json<Vec<CompositionRaidDto>>,
    flex: Json<FlexDto>,
    revision: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, FromRow)]
struct RosterRow {
    id: Uuid,
    user_id: Option<Uuid>,
    player_name: Option<String>,
}

/// Identifies who plays a character, so one person cannot fill two slots of a raid.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Player {
    User(Uuid),
    Named(String),
}

pub async fn list_compositions_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    query: CompositionsQuery,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    guild_service::require_roster_access(&state.db_pool, guild_id, context.user_id).await?;
    let game_version = query
        .game_version
        .as_deref()
        .map(parse_game_version)
        .transpose()?;

    let rows = sqlx::query_as::<_, CompositionRow>(
        r#"
        select id, number, guild_id, game_version, name, raid_size, raids, flex, revision, created_at, updated_at
        from compositions
        where guild_id = $1
          and deleted_at is null
          and ($2::text is null or game_version = $2)
        order by updated_at desc
        "#,
    )
    .bind(guild_id)
    .bind(game_version.map(GameVersion::as_str))
    .fetch_all(&state.db_pool)
    .await?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        CompositionsResponseDto {
            compositions: rows
                .into_iter()
                .map(row_to_dto)
                .collect::<Result<Vec<_>, _>>()?,
        },
    ))
}

pub async fn get_composition_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    composition_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    guild_service::require_roster_access(&state.db_pool, guild_id, context.user_id).await?;
    let row = load_composition(&state.db_pool, guild_id, composition_id).await?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        CompositionResponseDto {
            composition: row_to_dto(row)?,
        },
    ))
}

/// The composition a short link names by its number within the guild.
pub async fn get_composition_by_number_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    number: i32,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    guild_service::require_roster_access(&state.db_pool, guild_id, context.user_id).await?;
    let composition_id = sqlx::query_scalar::<_, Uuid>(
        "select id from compositions where guild_id = $1 and number = $2 and deleted_at is null",
    )
    .bind(guild_id)
    .bind(number)
    .fetch_optional(&state.db_pool)
    .await?
    .ok_or_else(composition_not_found)?;
    let row = load_composition(&state.db_pool, guild_id, composition_id).await?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        CompositionResponseDto {
            composition: row_to_dto(row)?,
        },
    ))
}

pub async fn create_composition_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    payload: CreateCompositionRequestDto,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    require_editor(&state.db_pool, guild_id, context.user_id).await?;

    let game_version = parse_game_version(&payload.game_version)?;
    let name = validate_name(&payload.name)?;
    validate_raid_size(payload.raid_size)?;
    let raids = vec![CompositionRaidDto {
        title: "Raid #1".to_string(),
        slots: vec![None; payload.raid_size as usize],
        bench: Vec::new(),
    }];

    let row = sqlx::query_as::<_, CompositionRow>(
        r#"
        insert into compositions (guild_id, game_version, name, raid_size, raids, created_by_user_id)
        values ($1, $2, $3, $4, $5, $6)
        returning id, number, guild_id, game_version, name, raid_size, raids, flex, revision, created_at, updated_at
        "#,
    )
    .bind(guild_id)
    .bind(game_version.as_str())
    .bind(name)
    .bind(payload.raid_size)
    .bind(Json(raids))
    .bind(context.user_id)
    .fetch_one(&state.db_pool)
    .await?;

    Ok(json_response(
        HttpResponse::Created(),
        refreshed_cookie,
        CompositionResponseDto {
            composition: row_to_dto(row)?,
        },
    ))
}

pub async fn update_composition_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    composition_id: Uuid,
    payload: UpdateCompositionRequestDto,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    require_editor(&state.db_pool, guild_id, context.user_id).await?;

    let current = load_composition(&state.db_pool, guild_id, composition_id).await?;
    let name = validate_name(&payload.name)?;
    validate_raid_size(payload.raid_size)?;
    let roster = load_roster(&state.db_pool, guild_id, &current.game_version).await?;
    validate_raids(&payload.raids, payload.raid_size, &roster)?;
    let flex = payload
        .flex
        .as_ref()
        .map(|flex| validate_flex(flex, &payload.raids))
        .transpose()?;

    let row = sqlx::query_as::<_, CompositionRow>(
        r#"
        update compositions
        set name = $3, raid_size = $4, raids = $5, flex = coalesce($7, flex),
            revision = revision + 1
        where id = $1
          and guild_id = $2
          and revision = $6
          and deleted_at is null
        returning id, number, guild_id, game_version, name, raid_size, raids, flex, revision, created_at, updated_at
        "#,
    )
    .bind(composition_id)
    .bind(guild_id)
    .bind(name)
    .bind(payload.raid_size)
    .bind(Json(&payload.raids))
    .bind(payload.revision)
    .bind(flex.map(Json))
    .fetch_optional(&state.db_pool)
    .await?
    .ok_or_else(|| {
        ApiError::conflict(
            "composition.revision_conflict",
            "This composition was changed by someone else. Reload to continue.",
        )
    })?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        CompositionResponseDto {
            composition: row_to_dto(row)?,
        },
    ))
}

pub async fn delete_composition_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    composition_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    require_editor(&state.db_pool, guild_id, context.user_id).await?;

    let result = sqlx::query(
        r#"
        update compositions
        set deleted_at = now()
        where id = $1
          and guild_id = $2
          and deleted_at is null
        "#,
    )
    .bind(composition_id)
    .bind(guild_id)
    .execute(&state.db_pool)
    .await?;

    if result.rows_affected() != 1 {
        return Err(composition_not_found());
    }

    let mut response = HttpResponse::NoContent();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.finish())
}

async fn require_editor(pool: &PgPool, guild_id: Uuid, user_id: Uuid) -> Result<(), ApiError> {
    let role = guild_service::require_roster_access(pool, guild_id, user_id).await?;
    if !role.can_manage_roster() {
        return Err(ApiError::forbidden(
            "composition.edit_required",
            "Only guild admins and officers can edit compositions.",
        ));
    }
    Ok(())
}

async fn load_composition(
    pool: &PgPool,
    guild_id: Uuid,
    composition_id: Uuid,
) -> Result<CompositionRow, ApiError> {
    sqlx::query_as::<_, CompositionRow>(
        r#"
        select id, number, guild_id, game_version, name, raid_size, raids, flex, revision, created_at, updated_at
        from compositions
        where id = $1
          and guild_id = $2
          and deleted_at is null
        "#,
    )
    .bind(composition_id)
    .bind(guild_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(composition_not_found)
}

async fn load_roster(
    pool: &PgPool,
    guild_id: Uuid,
    game_version: &str,
) -> Result<HashMap<Uuid, Option<Player>>, ApiError> {
    let rows = sqlx::query_as::<_, RosterRow>(
        r#"
        select id, user_id, player_name
        from characters
        where guild_id = $1
          and game_version = $2
          and deleted_at is null
        "#,
    )
    .bind(guild_id)
    .bind(game_version)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let player = match (row.user_id, row.player_name) {
                (Some(user_id), _) => Some(Player::User(user_id)),
                (None, Some(name)) => Some(Player::Named(name.trim().to_lowercase())),
                (None, None) => None,
            };
            (row.id, player)
        })
        .collect())
}

fn validate_raids(
    raids: &[CompositionRaidDto],
    raid_size: i32,
    roster: &HashMap<Uuid, Option<Player>>,
) -> Result<(), ApiError> {
    if raids.len() > MAX_RAIDS {
        return Err(invalid_raids("A composition can hold at most 20 raids."));
    }

    let mut placed_characters = HashSet::new();
    for raid in raids {
        if raid.title.chars().count() > MAX_TITLE_CHARS {
            return Err(invalid_raids("Raid title is too long."));
        }
        if raid.slots.len() != raid_size as usize {
            return Err(invalid_raids("Raid does not match the composition size."));
        }

        let mut players_in_raid = HashSet::new();
        for character_id in raid.slots.iter().flatten() {
            place_character(*character_id, roster, &mut placed_characters)?;
            if let Some(player) = &roster[character_id]
                && !players_in_raid.insert(player)
            {
                return Err(invalid_raids("A player can only be in a raid once."));
            }
        }
        for character_id in &raid.bench {
            place_character(*character_id, roster, &mut placed_characters)?;
        }
    }

    Ok(())
}

/// Keeps the flex of characters placed in `raids` and drops the rest, so a save racing a
/// removal never fails. Which specs a class has is the client's concern, as for a character's
/// own spec.
fn validate_flex(flex: &FlexDto, raids: &[CompositionRaidDto]) -> Result<FlexDto, ApiError> {
    let placed: HashSet<Uuid> = raids
        .iter()
        .flat_map(|raid| raid.slots.iter().flatten().chain(&raid.bench))
        .copied()
        .collect();
    let mut kept = FlexDto::new();
    for (character_id, choice) in flex {
        let spec = choice.spec.trim();
        if spec.is_empty()
            || spec.chars().count() > MAX_SPEC_CHARS
            || !FLEX_ROLES.contains(&choice.role.as_str())
        {
            return Err(invalid_raids("A flexed spec is invalid."));
        }
        if placed.contains(character_id) {
            kept.insert(
                *character_id,
                FlexSpecDto {
                    spec: spec.to_string(),
                    role: choice.role.clone(),
                },
            );
        }
    }
    Ok(kept)
}

fn place_character(
    character_id: Uuid,
    roster: &HashMap<Uuid, Option<Player>>,
    placed_characters: &mut HashSet<Uuid>,
) -> Result<(), ApiError> {
    if !roster.contains_key(&character_id) {
        return Err(invalid_raids(
            "A character is not on this roster for this game version.",
        ));
    }
    if !placed_characters.insert(character_id) {
        return Err(invalid_raids("A character can only be placed once."));
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<&str, ApiError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(validation_failed());
    }
    Ok(name)
}

fn validate_raid_size(raid_size: i32) -> Result<(), ApiError> {
    if !RAID_SIZES.contains(&raid_size) {
        return Err(validation_failed());
    }
    Ok(())
}

fn parse_game_version(value: &str) -> Result<GameVersion, ApiError> {
    value.trim().parse().map_err(|_| validation_failed())
}

fn row_to_dto(row: CompositionRow) -> Result<CompositionDto, ApiError> {
    Ok(CompositionDto {
        id: row.id,
        number: row.number,
        guild_id: row.guild_id,
        game_version: row.game_version.parse().map_err(|_| ApiError::internal())?,
        name: row.name,
        raid_size: row.raid_size,
        raids: row.raids.0,
        flex: row.flex.0,
        revision: row.revision,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn validation_failed() -> ApiError {
    ApiError::bad_request(
        "composition.validation_failed",
        "Composition payload is invalid.",
    )
}

fn invalid_raids(message: &'static str) -> ApiError {
    ApiError::bad_request("composition.invalid_raids", message)
}

fn composition_not_found() -> ApiError {
    ApiError::not_found("composition.not_found", "Composition was not found.")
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

#[cfg(test)]
mod tests {
    use super::*;

    fn raid(slots: Vec<Option<Uuid>>, bench: Vec<Uuid>) -> CompositionRaidDto {
        CompositionRaidDto {
            title: "Raid".to_string(),
            slots,
            bench,
        }
    }

    fn slots(characters: &[Uuid]) -> Vec<Option<Uuid>> {
        let mut slots = vec![None; 10];
        for (slot, character) in slots.iter_mut().zip(characters) {
            *slot = Some(*character);
        }
        slots
    }

    fn roster(players: &[(Uuid, Option<Player>)]) -> HashMap<Uuid, Option<Player>> {
        players.iter().cloned().collect()
    }

    #[test]
    fn accepts_a_valid_composition() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let roster = roster(&[
            (a, Some(Player::User(Uuid::new_v4()))),
            (b, None),
            (c, Some(Player::Named("lazykit".to_string()))),
        ]);

        validate_raids(&[raid(slots(&[a, b]), vec![c])], 10, &roster).expect("valid");
    }

    #[test]
    fn rejects_slot_count_that_differs_from_raid_size() {
        let error = validate_raids(&[raid(vec![None; 25], vec![])], 10, &HashMap::new())
            .expect_err("invalid");
        assert_eq!(error.code, "composition.invalid_raids");
    }

    #[test]
    fn rejects_a_character_placed_twice_across_raids_and_benches() {
        let a = Uuid::new_v4();
        let roster = roster(&[(a, None)]);

        assert!(
            validate_raids(
                &[raid(slots(&[a]), vec![]), raid(slots(&[a]), vec![])],
                10,
                &roster
            )
            .is_err()
        );
        assert!(validate_raids(&[raid(slots(&[a]), vec![a])], 10, &roster).is_err());
    }

    #[test]
    fn rejects_two_characters_of_one_player_in_a_raid() {
        let (main, alt) = (Uuid::new_v4(), Uuid::new_v4());
        for player in [
            Player::User(Uuid::new_v4()),
            Player::Named("lazykit".to_string()),
        ] {
            let roster = roster(&[(main, Some(player.clone())), (alt, Some(player))]);

            assert!(validate_raids(&[raid(slots(&[main, alt]), vec![])], 10, &roster).is_err());
            // The same player may fill another raid, and may sit on the bench of their own.
            validate_raids(
                &[raid(slots(&[main]), vec![]), raid(slots(&[alt]), vec![])],
                10,
                &roster,
            )
            .expect("valid");
            validate_raids(&[raid(slots(&[main]), vec![alt])], 10, &roster).expect("valid");
        }
    }

    #[test]
    fn unlabelled_unbound_characters_are_not_treated_as_one_player() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let roster = roster(&[(a, None), (b, None)]);

        validate_raids(&[raid(slots(&[a, b]), vec![])], 10, &roster).expect("valid");
    }

    #[test]
    fn rejects_characters_outside_the_roster() {
        let error = validate_raids(
            &[raid(slots(&[Uuid::new_v4()]), vec![])],
            10,
            &HashMap::new(),
        )
        .expect_err("invalid");
        assert_eq!(error.code, "composition.invalid_raids");
    }

    #[test]
    fn rejects_unsupported_raid_sizes() {
        for size in RAID_SIZES {
            validate_raid_size(size).expect("valid");
        }
        assert!(validate_raid_size(15).is_err());
    }

    fn flex(entries: &[(Uuid, &str, &str)]) -> FlexDto {
        entries
            .iter()
            .map(|(id, spec, role)| {
                (
                    *id,
                    FlexSpecDto {
                        spec: spec.to_string(),
                        role: role.to_string(),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn flex_keeps_placed_characters_and_drops_the_rest() {
        let (slotted, benched, gone) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let raids = [raid(slots(&[slotted]), vec![benched])];
        let kept = validate_flex(
            &flex(&[
                (slotted, " Feral ", "tank"),
                (benched, "Balance", "ranged"),
                (gone, "Holy", "heal"),
            ]),
            &raids,
        )
        .unwrap();
        assert_eq!(
            kept,
            flex(&[(slotted, "Feral", "tank"), (benched, "Balance", "ranged")])
        );
    }

    #[test]
    fn flex_rejects_unknown_roles_and_blank_or_long_specs() {
        let id = Uuid::new_v4();
        let raids = [raid(slots(&[id]), vec![])];
        for (spec, role) in [
            ("Feral", "unknown"),
            ("Feral", "Tank"),
            ("  ", "tank"),
            (&"x".repeat(33)[..], "tank"),
        ] {
            assert!(
                validate_flex(&flex(&[(id, spec, role)]), &raids).is_err(),
                "{spec:?} {role:?}"
            );
        }
    }
}
