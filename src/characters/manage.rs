//! Preference edits. Identity, ownership and guild placement come from Battle.net imports only.
use actix_web::{HttpRequest, HttpResponse, web};
use serde::Deserialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    api::error::ApiError,
    auth::service as auth_service,
    battlenet::persistence::recompute_provider_memberships,
    characters::{
        dto::{CharacterRank, CharacterResponseDto, CharacterRole},
        service::{character_not_found, fetch_character_dto},
    },
    guilds::{dto::GuildRole, service as guild_service},
    state::AppState,
};

#[derive(Debug, Deserialize)]
pub struct UpdateCharacterRequestDto {
    /// An empty spec with an unknown role follows the imported talents.
    pub spec: String,
    pub role: String,
    /// `main` or `alt` overrides the in-game rank mapping; `auto` follows it.
    pub rank: String,
    pub player_name: Option<String>,
}

#[derive(Debug, PartialEq)]
struct ValidatedPreferences {
    spec: String,
    role: String,
    spec_manual: bool,
    rank_override: Option<&'static str>,
}

#[derive(Debug, FromRow)]
struct ManagedCharacterRow {
    guild_id: Option<Uuid>,
    user_id: Option<Uuid>,
    provider_managed: bool,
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
    let preferences = validate_preferences(&payload)?;
    let player_name = character
        .user_id
        .is_none()
        .then(|| normalize_player_name(payload.player_name.as_deref()))
        .flatten();

    let mut transaction = state.db_pool.begin().await?;
    // Locked before the mapping is read below, so a mapping saved meanwhile is not overwritten.
    sqlx::query("select id from characters where id = $1 for update")
        .bind(character_id)
        .execute(&mut *transaction)
        .await?;
    sqlx::query(
        r#"
        update characters c
        set spec = case when $6 then $2 else coalesce(t.spec, '') end,
            role = case when $6 then $3 else coalesce(t.role, 'unknown') end,
            spec_manual = $6, rank_override = $4, player_name = $5,
            rank = character_effective_rank(c.id, $4)
        from (select $1::uuid as id) target
        left join character_talents t on t.character_id = target.id
        where c.id = target.id
          and c.deleted_at is null
        "#,
    )
    .bind(character_id)
    .bind(&preferences.spec)
    .bind(&preferences.role)
    .bind(preferences.rank_override)
    .bind(player_name)
    .bind(preferences.spec_manual)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;

    let character = fetch_character_dto(&state.db_pool, character_id, context.user_id).await?;
    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.json(CharacterResponseDto { character }))
}

pub async fn delete_character_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    character_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    let character = load_managed_character(&state.db_pool, character_id, context.user_id).await?;
    // A deleted identity would collide with the next import of the same Battle.net character.
    if character.provider_managed {
        return Err(provider_managed());
    }

    let deleted = sqlx::query(
        r#"
        update characters c
        set deleted_at = now()
        where c.id = $1
          and c.deleted_at is null
          and not exists (select 1 from bnet_character_identities bi where bi.character_id = c.id)
        "#,
    )
    .bind(character_id)
    .execute(&state.db_pool)
    .await?;
    if deleted.rows_affected() != 1 {
        return Err(provider_managed());
    }

    let mut response = HttpResponse::NoContent();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.finish())
}

/// Lets guild leaders undo a manual binding so that the verified owner can be imported. Nothing can
/// be bound this way, and ownership Battle.net currently confirms cannot be released.
pub async fn release_owner_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    character_id: Uuid,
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
            "Only guild admins and officers can release characters.",
        ));
    }

    let mut transaction = state.db_pool.begin().await?;
    // Imports lock this row before recording ownership, so the check below sees their result. The
    // guild is matched again because an import may have moved the character meanwhile.
    sqlx::query_scalar::<_, Uuid>(
        "select id from characters where id = $1 and guild_id = $2 and deleted_at is null for update",
    )
    .bind(character_id)
    .bind(guild_id)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or_else(character_not_found)?;
    // Ownership that was verified once but can no longer be rechecked is an admin's decision.
    let verification: Option<bool> = sqlx::query_scalar(
        r#"
        select not bc.reconnect_required and bc.token_expires_at > clock_timestamp()
        from bnet_owned_characters oc
        join bnet_connections bc on bc.id = oc.connection_id
        where oc.character_id = $1 and oc.active
        "#,
    )
    .bind(character_id)
    .fetch_optional(&mut *transaction)
    .await?;
    match verification {
        Some(true) => {
            return Err(ApiError::conflict(
                "character.ownership_verified",
                "Battle.net verified this character's owner; it cannot be released.",
            ));
        }
        Some(false) if role != GuildRole::Admin => {
            return Err(ApiError::forbidden(
                "character.admin_required",
                "Only guild admins can release an owner Battle.net verified earlier.",
            ));
        }
        _ => {}
    }
    sqlx::query(
        "update bnet_owned_characters set active = false, observed_at = now() where character_id = $1 and active",
    )
    .bind(character_id)
    .execute(&mut *transaction)
    .await?;
    sqlx::query("update characters set user_id = null where id = $1")
        .bind(character_id)
        .execute(&mut *transaction)
        .await?;
    let guilds: Vec<Uuid> = sqlx::query_scalar(
        "select bg.guild_id from bnet_roster_members rm join bnet_guilds bg on bg.id = rm.bnet_guild_id where rm.character_id = $1 and rm.active",
    )
    .bind(character_id)
    .fetch_all(&mut *transaction)
    .await?;
    recompute_provider_memberships(&mut transaction, &guilds).await?;
    transaction.commit().await?;

    let character = fetch_character_dto(&state.db_pool, character_id, context.user_id).await?;
    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.json(CharacterResponseDto { character }))
}

/// The owner, or an admin or officer of the character's guild.
async fn load_managed_character(
    pool: &PgPool,
    character_id: Uuid,
    user_id: Uuid,
) -> Result<ManagedCharacterRow, ApiError> {
    sqlx::query_as::<_, ManagedCharacterRow>(
        r#"
        select c.guild_id, c.user_id,
            exists (
                select 1 from bnet_character_identities bi where bi.character_id = c.id
            ) as provider_managed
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

/// Imported characters start with no spec and an unknown role, so both stay valid choices.
fn validate_preferences(
    payload: &UpdateCharacterRequestDto,
) -> Result<ValidatedPreferences, ApiError> {
    let role = payload.role.trim().to_ascii_lowercase();
    let rank = payload.rank.trim().to_ascii_lowercase();
    let rank_override = match rank.as_str() {
        "auto" => None,
        value => Some(
            value
                .parse::<CharacterRank>()
                .map_err(|_| validation_failed())?
                .as_str(),
        ),
    };
    if role.parse::<CharacterRole>().is_err() {
        return Err(validation_failed());
    }
    let spec = payload.spec.trim().to_string();
    Ok(ValidatedPreferences {
        spec_manual: !spec.is_empty() || role != "unknown",
        spec,
        role,
        rank_override,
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

fn provider_managed() -> ApiError {
    ApiError::conflict(
        "character.provider_managed",
        "Battle.net manages this character; it cannot be deleted manually.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(spec: &str, role: &str, rank: &str) -> UpdateCharacterRequestDto {
        UpdateCharacterRequestDto {
            spec: spec.to_string(),
            role: role.to_string(),
            rank: rank.to_string(),
            player_name: None,
        }
    }

    #[test]
    fn preferences_are_normalized() {
        assert_eq!(
            validate_preferences(&payload(" Fury ", "Melee", "MAIN")).expect("valid"),
            ValidatedPreferences {
                spec: "Fury".to_string(),
                role: "melee".to_string(),
                spec_manual: true,
                rank_override: Some("main"),
            }
        );
    }

    #[test]
    fn unset_imported_preferences_can_be_saved() {
        assert_eq!(
            validate_preferences(&payload("", "unknown", "auto")).expect("valid"),
            ValidatedPreferences {
                spec: String::new(),
                role: "unknown".to_string(),
                spec_manual: false,
                rank_override: None,
            }
        );
    }

    #[test]
    fn unknown_preference_values_are_rejected() {
        assert!(validate_preferences(&payload("Fury", "healer", "main")).is_err());
        assert!(validate_preferences(&payload("Fury", "melee", "trial")).is_err());
    }

    #[test]
    fn identity_fields_in_the_payload_are_ignored() {
        let parsed: UpdateCharacterRequestDto = serde_json::from_value(serde_json::json!({
            "name": "Someone Else", "region": "us", "class": "mage",
            "spec": "Fury", "role": "melee", "rank": "main",
        }))
        .expect("extra fields are ignored");
        assert_eq!(parsed.spec, "Fury");
    }
}
