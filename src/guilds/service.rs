use actix_web::{HttpRequest, HttpResponse, web};
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    api::error::ApiError,
    auth::{discord::avatar_url, service as auth_service},
    guilds::dto::{
        GuildDto, GuildMemberDiscordDto, GuildMemberDto, GuildMembersResponseDto, GuildResponseDto,
        GuildRole, GuildsResponseDto, UpdateGuildMemberRoleRequestDto, UpdateGuildRequestDto,
    },
    state::AppState,
};

#[derive(Debug, FromRow)]
struct GuildRow {
    id: Uuid,
    code: String,
    name: String,
    realm: String,
    region: String,
    faction: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    membership_role: String,
    game_versions: Vec<String>,
    warcraftlogs_guild_id: Option<i64>,
}

#[derive(Debug, FromRow)]
struct MembershipRow {
    role: String,
}

#[derive(Debug, FromRow)]
struct GuildMemberRow {
    user_id: Uuid,
    role: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    discord_user_id: String,
    discord_username: Option<String>,
    discord_global_name: Option<String>,
    discord_avatar: Option<String>,
    discord_discriminator: Option<String>,
    discord_server_nick: Option<String>,
    discord_display_name: Option<String>,
}

pub async fn list_guilds_response(
    state: web::Data<AppState>,
    req: HttpRequest,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    let guilds = sqlx::query_as::<_, GuildRow>(
        r#"
        select g.id, g.code, g.name, g.realm, g.region, g.faction,
               g.created_at, g.updated_at, g.deleted_at, gm.role as membership_role,
               guild_game_versions(g.id) as game_versions, g.warcraftlogs_guild_id
        from guilds g
        join guild_memberships gm on gm.guild_id = g.id
        where gm.user_id = $1
          and gm.deleted_at is null
          and g.deleted_at is null
        order by g.created_at desc
        "#,
    )
    .bind(context.user_id)
    .fetch_all(&state.db_pool)
    .await?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        GuildsResponseDto {
            guilds: guilds
                .into_iter()
                .map(guild_row_to_dto)
                .collect::<Result<Vec<_>, _>>()?,
        },
    ))
}

pub async fn get_guild_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    let guild = load_visible_guild(&state.db_pool, guild_id, context.user_id).await?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        GuildResponseDto {
            guild: guild_row_to_dto(guild)?,
        },
    ))
}

/// The guild a short link names, for members only; others get the same 404 as an unknown code.
pub async fn get_guild_by_code_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    code: String,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    let guild_id = sqlx::query_scalar::<_, Uuid>(
        "select id from guilds where code = $1 and deleted_at is null",
    )
    .bind(code.trim().to_ascii_lowercase())
    .fetch_optional(&state.db_pool)
    .await?
    .ok_or_else(guild_not_found)?;
    let guild = load_visible_guild(&state.db_pool, guild_id, context.user_id).await?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        GuildResponseDto {
            guild: guild_row_to_dto(guild)?,
        },
    ))
}

/// Keeps the guild with the account as the one the app shows. Any membership will do: applicants
/// see their pending notice there.
pub async fn select_guild_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    require_membership(&state.db_pool, guild_id, context.user_id).await?;
    sqlx::query("update users set selected_guild_id = $2 where id = $1")
        .bind(context.user_id)
        .bind(guild_id)
        .execute(&state.db_pool)
        .await?;

    let mut response = HttpResponse::NoContent();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.finish())
}

pub async fn update_guild_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    payload: UpdateGuildRequestDto,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    require_admin(&state.db_pool, guild_id, context.user_id).await?;

    let current = load_visible_guild(&state.db_pool, guild_id, context.user_id).await?;
    let name = payload.name.as_deref().unwrap_or(&current.name);
    let realm = payload.realm.as_deref().unwrap_or(&current.realm);
    let region = payload.region.as_deref().unwrap_or(&current.region);
    let faction = payload.faction.as_deref().unwrap_or(&current.faction);
    validate_guild_fields(name, realm, region, faction)?;
    let warcraftlogs_guild_id = match payload.warcraftlogs_url.as_deref().map(str::trim) {
        None => current.warcraftlogs_guild_id,
        Some("") => None,
        Some(url) => Some(parse_warcraftlogs_guild_id(url).ok_or_else(|| {
            ApiError::bad_request(
                "guilds.invalid_warcraftlogs_url",
                "Paste a Warcraft Logs guild link, such as https://www.warcraftlogs.com/guild/id/123.",
            )
        })?),
    };

    let guild = sqlx::query_as::<_, GuildRow>(
        r#"
        update guilds
        set name = $2,
            realm = $3,
            region = $4,
            faction = $5,
            warcraftlogs_guild_id = $6
        where id = $1
          and deleted_at is null
        returning id, code, name, realm, region, faction, created_at, updated_at, deleted_at,
                  'admin'::text as membership_role, guild_game_versions(id) as game_versions, warcraftlogs_guild_id
        "#,
    )
    .bind(guild_id)
    .bind(name.trim())
    .bind(realm.trim())
    .bind(region.trim().to_ascii_lowercase())
    .bind(faction.trim().to_ascii_lowercase())
    .bind(warcraftlogs_guild_id)
    .fetch_optional(&state.db_pool)
    .await?
    .ok_or_else(guild_not_found)?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        GuildResponseDto {
            guild: guild_row_to_dto(guild)?,
        },
    ))
}

pub async fn delete_guild_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    require_admin(&state.db_pool, guild_id, context.user_id).await?;

    let result = sqlx::query(
        r#"
        update guilds
        set deleted_at = now()
        where id = $1
          and deleted_at is null
        "#,
    )
    .bind(guild_id)
    .execute(&state.db_pool)
    .await?;

    if result.rows_affected() != 1 {
        return Err(guild_not_found());
    }

    let mut response = HttpResponse::NoContent();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.finish())
}

pub async fn list_members_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    require_roster_access(&state.db_pool, guild_id, context.user_id).await?;

    let members = sqlx::query_as::<_, GuildMemberRow>(
        r#"
        select
            gm.user_id,
            gm.role,
            gm.created_at,
            gm.updated_at,
            di.discord_user_id,
            dp.username as discord_username,
            dp.global_name as discord_global_name,
            dp.avatar as discord_avatar,
            dp.discriminator as discord_discriminator,
            sm.nick as discord_server_nick,
            coalesce(sm.nick, sm.global_name, dp.global_name, sm.username, dp.username)
                as discord_display_name
        from guild_memberships gm
        join discord_identities di on di.user_id = gm.user_id
        left join discord_profiles dp on dp.discord_identity_id = di.id
        left join guild_discord_links gl on gl.guild_id = gm.guild_id
        left join discord_server_members sm
               on sm.discord_guild_id = gl.discord_guild_id
              and sm.discord_user_id = di.discord_user_id
              and sm.left_at is null
        where gm.guild_id = $1
          and gm.deleted_at is null
        order by gm.created_at asc
        "#,
    )
    .bind(guild_id)
    .fetch_all(&state.db_pool)
    .await?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        GuildMembersResponseDto {
            members: members
                .into_iter()
                .map(member_row_to_dto)
                .collect::<Result<Vec<_>, _>>()?,
        },
    ))
}

pub async fn update_member_role_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    user_id: Uuid,
    payload: UpdateGuildMemberRoleRequestDto,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    require_admin(&state.db_pool, guild_id, context.user_id).await?;

    if !payload.role.is_allowed_promotion_target() {
        return Err(ApiError::bad_request(
            "guild.invalid_role",
            "Guild member role is invalid for this operation.",
        ));
    }

    let member = sqlx::query_as::<_, GuildMemberRow>(
        r#"
        with updated_membership as (
            update guild_memberships
            set role = $3
            where guild_id = $1
              and user_id = $2
              and role = 'applicant'
              and deleted_at is null
            returning user_id, role, created_at, updated_at
        )
        select
            um.user_id,
            um.role,
            um.created_at,
            um.updated_at,
            di.discord_user_id,
            dp.username as discord_username,
            dp.global_name as discord_global_name,
            dp.avatar as discord_avatar,
            dp.discriminator as discord_discriminator,
            sm.nick as discord_server_nick,
            coalesce(sm.nick, sm.global_name, dp.global_name, sm.username, dp.username)
                as discord_display_name
        from updated_membership um
        join discord_identities di on di.user_id = um.user_id
        left join discord_profiles dp on dp.discord_identity_id = di.id
        left join guild_discord_links gl on gl.guild_id = $1
        left join discord_server_members sm
               on sm.discord_guild_id = gl.discord_guild_id
              and sm.discord_user_id = di.discord_user_id
              and sm.left_at is null
        "#,
    )
    .bind(guild_id)
    .bind(user_id)
    .bind(payload.role.as_str())
    .fetch_optional(&state.db_pool)
    .await?
    .ok_or_else(|| {
        ApiError::not_found(
            "guild.member_not_found",
            "Guild applicant was not found for promotion.",
        )
    })?;

    Ok(json_response(
        HttpResponse::Ok(),
        refreshed_cookie,
        member_row_to_dto(member)?,
    ))
}

/// Turns down an applicant. Manually bound characters stay on the roster, unbound; ownership that
/// Battle.net verified is independent of guild membership and is kept.
pub async fn reject_applicant_response(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    user_id: Uuid,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed_cookie) = auth_service::authenticate(&state, &req).await?;
    auth_service::validate_csrf_async(&state, &req, context.session_id).await?;
    require_admin(&state.db_pool, guild_id, context.user_id).await?;

    let mut transaction = state.db_pool.begin().await?;
    let result = sqlx::query(
        r#"
        update guild_memberships
        set deleted_at = now()
        where guild_id = $1
          and user_id = $2
          and role = 'applicant'
          and deleted_at is null
        "#,
    )
    .bind(guild_id)
    .bind(user_id)
    .execute(&mut *transaction)
    .await?;

    if result.rows_affected() != 1 {
        return Err(ApiError::not_found(
            "guild.member_not_found",
            "Guild applicant was not found.",
        ));
    }

    sqlx::query(
        r#"
        update characters c
        set user_id = null
        where c.guild_id = $1
          and c.user_id = $2
          and not exists (
            select 1 from bnet_owned_characters oc where oc.character_id = c.id and oc.active
          )
        "#,
    )
    .bind(guild_id)
    .bind(user_id)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;

    let mut response = HttpResponse::NoContent();
    if let Some(cookie) = refreshed_cookie {
        response.cookie(cookie);
    }
    Ok(response.finish())
}

pub fn validate_guild_fields(
    name: &str,
    realm: &str,
    region: &str,
    faction: &str,
) -> Result<(), ApiError> {
    if name.trim().is_empty()
        || realm.trim().is_empty()
        || !matches!(
            region.trim().to_ascii_lowercase().as_str(),
            "us" | "eu" | "kr" | "tw" | "cn"
        )
        || !matches!(
            faction.trim().to_ascii_lowercase().as_str(),
            "alliance" | "horde"
        )
    {
        return Err(ApiError::bad_request(
            "guild.validation_failed",
            "Guild payload is invalid.",
        ));
    }

    Ok(())
}

async fn load_visible_guild(
    pool: &PgPool,
    guild_id: Uuid,
    user_id: Uuid,
) -> Result<GuildRow, ApiError> {
    sqlx::query_as::<_, GuildRow>(
        r#"
        select g.id, g.code, g.name, g.realm, g.region, g.faction,
               g.created_at, g.updated_at, g.deleted_at, gm.role as membership_role,
               guild_game_versions(g.id) as game_versions, g.warcraftlogs_guild_id
        from guilds g
        join guild_memberships gm on gm.guild_id = g.id
        where g.id = $1
          and gm.user_id = $2
          and gm.deleted_at is null
          and g.deleted_at is null
        "#,
    )
    .bind(guild_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(guild_not_found)
}

pub(crate) async fn require_admin(
    pool: &PgPool,
    guild_id: Uuid,
    user_id: Uuid,
) -> Result<(), ApiError> {
    let role = require_membership(pool, guild_id, user_id).await?;
    if role != GuildRole::Admin {
        return Err(ApiError::forbidden(
            "guild.admin_required",
            "Guild admin permission is required.",
        ));
    }

    Ok(())
}

pub(crate) async fn require_roster_access(
    pool: &PgPool,
    guild_id: Uuid,
    user_id: Uuid,
) -> Result<GuildRole, ApiError> {
    let role = require_membership(pool, guild_id, user_id).await?;
    if !role.can_view_roster() {
        return Err(ApiError::forbidden(
            "guild.roster_access_required",
            "Guild roster is not available to applicants.",
        ));
    }

    Ok(role)
}

pub(crate) async fn require_membership(
    pool: &PgPool,
    guild_id: Uuid,
    user_id: Uuid,
) -> Result<GuildRole, ApiError> {
    let membership = sqlx::query_as::<_, MembershipRow>(
        r#"
        select gm.role
        from guild_memberships gm
        join guilds g on g.id = gm.guild_id
        where gm.guild_id = $1
          and gm.user_id = $2
          and gm.deleted_at is null
          and g.deleted_at is null
        "#,
    )
    .bind(guild_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(guild_not_found)?;

    parse_role(&membership.role)
}

fn guild_row_to_dto(row: GuildRow) -> Result<GuildDto, ApiError> {
    Ok(GuildDto {
        id: row.id,
        code: row.code,
        name: row.name,
        realm: row.realm,
        region: row.region,
        faction: row.faction,
        created_at: row.created_at,
        updated_at: row.updated_at,
        deleted_at: row.deleted_at,
        membership_role: parse_role(&row.membership_role)?,
        game_versions: row.game_versions,
        warcraftlogs_guild_id: row.warcraftlogs_guild_id,
    })
}

fn member_row_to_dto(row: GuildMemberRow) -> Result<GuildMemberDto, ApiError> {
    Ok(GuildMemberDto {
        user_id: row.user_id,
        role: parse_role(&row.role)?,
        discord: GuildMemberDiscordDto {
            id: row.discord_user_id.clone(),
            username: row.discord_username,
            global_name: row.discord_global_name,
            server_nick: row.discord_server_nick,
            display_name: row.discord_display_name,
            avatar_url: avatar_url(
                &row.discord_user_id,
                row.discord_avatar.as_deref(),
                row.discord_discriminator.as_deref(),
            ),
        },
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn parse_role(value: &str) -> Result<GuildRole, ApiError> {
    value.parse().map_err(|_| ApiError::internal())
}

fn guild_not_found() -> ApiError {
    ApiError::not_found("guild.not_found", "Guild was not found.")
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

    #[test]
    fn validate_guild_fields_rejects_blank_text() {
        let error = validate_guild_fields(" ", "Draenor", "eu", "horde").expect_err("invalid");

        assert_eq!(error.code, "guild.validation_failed");
    }

    #[test]
    fn validate_guild_fields_accepts_supported_region_and_faction() {
        validate_guild_fields("Raid Team", "Draenor", "eu", "horde").expect("valid");
    }

    #[test]
    fn validate_guild_fields_rejects_unknown_region() {
        let error =
            validate_guild_fields("Raid Team", "Draenor", "moon", "horde").expect_err("invalid");

        assert_eq!(error.code, "guild.validation_failed");
    }

    #[test]
    fn validate_guild_fields_rejects_unknown_faction() {
        let error =
            validate_guild_fields("Raid Team", "Draenor", "eu", "neutral").expect_err("invalid");

        assert_eq!(error.code, "guild.validation_failed");
    }

    #[test]
    fn member_row_to_dto_includes_discord_data() {
        let member = GuildMemberRow {
            user_id: Uuid::nil(),
            role: "raider".to_string(),
            created_at: DateTime::<Utc>::default(),
            updated_at: DateTime::<Utc>::default(),
            discord_user_id: "123456789".to_string(),
            discord_username: Some("thrall".to_string()),
            discord_global_name: Some("Thrall".to_string()),
            discord_avatar: Some("avatar_hash".to_string()),
            discord_discriminator: Some("0001".to_string()),
            discord_server_nick: Some("Warchief".to_string()),
            discord_display_name: Some("Warchief".to_string()),
        };

        let dto = member_row_to_dto(member).expect("dto");

        assert_eq!(dto.discord.id, "123456789");
        assert_eq!(dto.discord.username.as_deref(), Some("thrall"));
        assert_eq!(dto.discord.global_name.as_deref(), Some("Thrall"));
        assert_eq!(dto.discord.server_nick.as_deref(), Some("Warchief"));
        assert_eq!(dto.discord.display_name.as_deref(), Some("Warchief"));
        assert_eq!(
            dto.discord.avatar_url,
            "https://cdn.discordapp.com/avatars/123456789/avatar_hash.png?size=128"
        );
    }
}

/// The guild id in a Warcraft Logs guild link, on any of its sites: `.../guild/id/123`.
pub fn parse_warcraftlogs_guild_id(url: &str) -> Option<i64> {
    let rest = url.split_once("warcraftlogs.com/guild/id/")?.1;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|id| *id > 0)
}

#[cfg(test)]
mod warcraftlogs_link_tests {
    use super::parse_warcraftlogs_guild_id;

    #[test]
    fn reads_the_guild_id_from_links_on_any_site() {
        for url in [
            "https://www.warcraftlogs.com/guild/id/834183",
            "https://forever.warcraftlogs.com/guild/id/834183?zone=3003",
            "fresh.warcraftlogs.com/guild/id/834183/",
        ] {
            assert_eq!(parse_warcraftlogs_guild_id(url), Some(834183), "{url}");
        }
        for url in [
            "https://www.warcraftlogs.com/guild/eu/pvp/izhachok",
            "https://example.com/guild/id/1",
            "https://www.warcraftlogs.com/guild/id/abc",
        ] {
            assert_eq!(parse_warcraftlogs_guild_id(url), None, "{url}");
        }
    }
}
