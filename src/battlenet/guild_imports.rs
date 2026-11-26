use super::{
    client::BattleNetClient,
    dto::ImportGame,
    imports::{self, ImportResult, ImportedCharacter},
    persistence::{self, Connection, SyncGuard, SyncTarget},
    service::battlenet_bad_gateway,
};
use crate::{
    api::error::ApiError,
    auth::{crypto, service as auth},
    guilds::service as guild_service,
    state::AppState,
};
use actix_web::{HttpRequest, HttpResponse, web};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, Postgres, Transaction};
use std::collections::BTreeMap;
use uuid::Uuid;

const IMPORT_SPACING_SECONDS: f64 = 10.0;

#[derive(Clone, FromRow)]
pub struct GuildSource {
    pub id: Uuid,
    pub guild_id: Uuid,
    pub game_version: String,
    pub provider_id: i64,
    pub slug: String,
    pub realm_slug: Option<String>,
}
#[derive(Clone, Debug)]
pub struct RosterMember {
    pub character: ImportedCharacter,
    pub rank: i32,
    pub rank_name: Option<String>,
}
#[derive(FromRow, Serialize)]
pub struct Discovery {
    pub id: Uuid,
    pub game_version: String,
    pub guild_name: String,
    pub realm_slug: Option<String>,
    pub guild_rank: Option<i32>,
    pub provider_guild_id: i64,
    pub existing_guild_id: Option<Uuid>,
    pub eligible: bool,
}
#[derive(FromRow)]
struct ImportDiscovery {
    connection_id: Uuid,
    character_id: Uuid,
    game_version: String,
    provider_guild_id: i64,
    guild_slug: String,
    guild_name: String,
    realm_slug: Option<String>,
    provider_id: i64,
}
#[derive(Deserialize)]
pub struct ImportRequest {
    pub discovery_id: Uuid,
}

pub fn game(value: &str) -> Result<ImportGame, ApiError> {
    match value {
        "classicann" => Ok(ImportGame::ClassicAnn),
        "forever" => Ok(ImportGame::Forever),
        _ => Err(imports::malformed()),
    }
}
pub fn parse_roster(
    value: &Value,
    game: ImportGame,
    guild_id: i64,
) -> Result<Vec<RosterMember>, ApiError> {
    if value.pointer("/guild/id").and_then(Value::as_i64) != Some(guild_id)
        || value.pointer("/_links/next").is_some_and(|v| !v.is_null())
        || value.get("next").is_some_and(|v| !v.is_null())
        || value
            .get("page_count")
            .or_else(|| value.get("pageCount"))
            .and_then(Value::as_i64)
            .is_some_and(|n| n > 1)
    {
        return Err(imports::malformed());
    }
    let mut members = BTreeMap::new();
    for raw in value
        .get("members")
        .and_then(Value::as_array)
        .ok_or_else(imports::malformed)?
    {
        let character =
            imports::parse_character(raw.get("character").ok_or_else(imports::malformed)?, game)?;
        let rank = raw
            .get("rank")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .filter(|v| *v >= 0)
            .ok_or_else(imports::malformed)?;
        let rank_name = raw
            .get("rank_name")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if members
            .insert(
                character.provider_id,
                RosterMember {
                    character,
                    rank,
                    rank_name,
                },
            )
            .is_some()
        {
            return Err(imports::malformed());
        }
    }
    Ok(members.into_values().collect())
}

pub async fn discovery(
    state: web::Data<AppState>,
    req: HttpRequest,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    let suggestions=sqlx::query_as::<_,Discovery>("select distinct on (d.game_version,d.provider_guild_id) d.id,d.game_version,d.guild_name,d.realm_slug,d.guild_rank,d.provider_guild_id,bg.guild_id as existing_guild_id,(d.guild_rank in (0,1)) is true as eligible from bnet_discoveries d join bnet_connections bc on bc.id=d.connection_id join bnet_owned_characters oc on oc.connection_id=bc.id and oc.character_id=d.character_id and oc.active join characters c on c.id=d.character_id and c.user_id=bc.user_id and c.deleted_at is null left join (bnet_guilds bg join guilds g on g.id=bg.guild_id and g.deleted_at is null) on bg.region='eu' and bg.game_version=d.game_version and bg.provider_id=d.provider_guild_id where bc.user_id=$1 order by d.game_version,d.provider_guild_id,d.guild_rank nulls last,d.id")
        .bind(context.user_id).fetch_all(&state.db_pool).await?;
    let connection = super::linking::status_for_user(&state, context.user_id).await?;
    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed {
        response.cookie(cookie);
    }
    Ok(response.json(json!({"connection":connection,"suggestions":suggestions})))
}

/// Fetch and validate the entire roster before making any change to characters or permissions.
pub async fn import_guild(
    state: &AppState,
    source_id: Uuid,
    guard: Option<&SyncGuard>,
) -> Result<ImportResult, ApiError> {
    let observed_after: DateTime<Utc> = sqlx::query_scalar("select clock_timestamp()")
        .fetch_one(&state.db_pool)
        .await?;
    let source=sqlx::query_as::<_,GuildSource>("select bg.* from bnet_guilds bg join guilds g on g.id=bg.guild_id and g.deleted_at is null where bg.id=$1")
        .bind(source_id).fetch_one(&state.db_pool).await?;
    let game = game(&source.game_version)?;
    let client = BattleNetClient::new(&state.http_client, &state.config.battlenet);
    let token = client
        .access_token("eu")
        .await
        .map_err(battlenet_bad_gateway)?;
    let raw = client
        .guild_roster(&token, game, source.realm_slug.as_deref(), &source.slug)
        .await
        .map_err(battlenet_bad_gateway)?;
    let members = parse_roster(&raw, game, source.provider_id)?;
    let mut tx = state.db_pool.begin().await?;
    if let Some(guard) = guard {
        guard.check(&mut tx).await?;
    }
    let result = apply_roster(&mut tx, &source, &members, observed_after).await?;
    tx.commit().await?;
    // The roster above stays applied whatever happens to the slower talent requests.
    if let Some(guard) = guard {
        super::talents::refresh_roster(state, &client, &token, game, &members, guard).await?;
    }
    Ok(result)
}

async fn apply_roster(
    tx: &mut Transaction<'_, Postgres>,
    source: &GuildSource,
    members: &[RosterMember],
    observed_after: DateTime<Utc>,
) -> Result<ImportResult, ApiError> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "bnet-guild:{}:{}",
            source.game_version, source.provider_id
        ))
        .execute(&mut **tx)
        .await?;
    let fresh=sqlx::query_scalar::<_,Uuid>("select bg.id from bnet_guilds bg join guilds g on g.id=bg.guild_id and g.deleted_at is null where bg.id=$1 and bg.observed_at<=$2 and bg.guild_id=$3 for update of bg")
        .bind(source.id).bind(observed_after).bind(source.guild_id).fetch_optional(&mut **tx).await?;
    if fresh.is_none() {
        return Err(ApiError::conflict(
            "battlenet.stale_roster",
            "A newer roster was applied; retry refreshing.",
        ));
    }
    let game = game(&source.game_version)?;
    let mut ids=sqlx::query_scalar::<_,i64>("select bi.provider_id from bnet_roster_members rm join bnet_character_identities bi on bi.character_id=rm.character_id where rm.bnet_guild_id=$1 and rm.active")
        .bind(source.id).fetch_all(&mut **tx).await?;
    ids.extend(members.iter().map(|m| m.character.provider_id));
    ids.sort();
    ids.dedup();
    for id in &ids {
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("bnet:eu:{}:{}", source.game_version, id))
            .execute(&mut **tx)
            .await?;
    }
    let newer:bool=sqlx::query_scalar("select exists(select 1 from bnet_roster_members rm join bnet_character_identities bi on bi.character_id=rm.character_id where bi.game_version=$1 and bi.provider_id=any($2) and rm.observed_at>$3)")
        .bind(&source.game_version).bind(&ids).bind(observed_after).fetch_one(&mut **tx).await?;
    if newer {
        return Err(ApiError::conflict(
            "battlenet.stale_roster",
            "Newer character guild evidence was applied; retry refreshing.",
        ));
    }
    let mut touched = vec![source.guild_id];
    sqlx::query("update bnet_roster_members set active=false,observed_at=clock_timestamp() where bnet_guild_id=$1 and active")
        .bind(source.id)
        .execute(&mut **tx)
        .await?;
    // Names are unique within a site guild. Detaching this roster first lets members swap names, or
    // take the name of one who left, whatever order they are applied in.
    sqlx::query("update characters c set guild_id=null from bnet_character_identities bi where bi.character_id=c.id and c.guild_id=$1 and c.game_version=$2 and bi.provider_id=any($3)")
        .bind(source.guild_id).bind(&source.game_version).bind(&ids).execute(&mut **tx).await?;
    let mut current = Vec::with_capacity(members.len());
    let mut failed_count = 0;
    for member in members {
        let Some(id) =
            imports::try_upsert_character(tx, game, &member.character, None, Some(source.guild_id))
                .await?
        else {
            failed_count += 1;
            // The roster still confirms this member, so a naming conflict must not revoke access.
            sqlx::query("update bnet_roster_members rm set active=true,guild_rank=$3,guild_rank_name=$4 from bnet_character_identities bi where bi.character_id=rm.character_id and rm.bnet_guild_id=$1 and bi.provider_id=$2 and not exists(select 1 from bnet_roster_members other where other.character_id=rm.character_id and other.active)")
                .bind(source.id).bind(member.character.provider_id).bind(member.rank).bind(&member.rank_name).execute(&mut **tx).await?;
            continue;
        };
        let prior=sqlx::query_scalar::<_,Uuid>("select distinct bg.guild_id from bnet_roster_members rm join bnet_guilds bg on bg.id=rm.bnet_guild_id where rm.character_id=$1 and rm.active")
            .bind(id).fetch_all(&mut **tx).await?;
        touched.extend(prior);
        sqlx::query("update bnet_roster_members set active=false,observed_at=clock_timestamp() where character_id=$1 and active")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("insert into bnet_roster_members(bnet_guild_id,character_id,guild_rank,guild_rank_name,observed_at) values($1,$2,$3,$4,clock_timestamp()) on conflict(bnet_guild_id,character_id) do update set guild_rank=excluded.guild_rank,guild_rank_name=excluded.guild_rank_name,active=true,observed_at=clock_timestamp()")
            .bind(source.id).bind(id).bind(member.rank).bind(&member.rank_name).execute(&mut **tx).await?;
        current.push(id);
    }
    // Departures keep the character and all composition references intact.
    sqlx::query("update characters c set guild_id=null where c.guild_id=$1 and c.game_version=$2 and exists(select 1 from bnet_roster_members rm where rm.bnet_guild_id=$3 and rm.character_id=c.id and not rm.active) and not(c.id=any($4))")
        .bind(source.guild_id).bind(&source.game_version).bind(source.id).bind(&current).execute(&mut **tx).await?;
    touched.sort();
    touched.dedup();
    persistence::recompute_provider_memberships(tx, &touched).await?;
    crate::characters::ranks::recompute_roster_ranks(tx, source.id).await?;
    sqlx::query("update bnet_guilds set observed_at=clock_timestamp() where id=$1")
        .bind(source.id)
        .execute(&mut **tx)
        .await?;
    Ok(ImportResult {
        imported_count: current.len() as i32,
        failed_count,
    })
}

/// Only the two highest in-game ranks, held by the character whose ownership was just confirmed.
fn can_import(members: &[RosterMember], provider_id: i64) -> bool {
    members.iter().any(|m| {
        m.character.provider_id == provider_id
            && persistence::role_for_source_rank(m.rank) == Some("admin")
    })
}

struct NewGuild<'a> {
    name: &'a str,
    faction: &'a str,
    slug: &'a str,
    realm_slug: Option<&'a str>,
    importer: Uuid,
}

/// The importer's own site guild for this provider guild, so that its roster and compositions stay
/// together. Only a manual admin can attach it, and only for a game it is not linked to yet. Forever
/// has no realm to compare; there the site guild must already be used for Forever.
async fn attachable_guild(
    tx: &mut Transaction<'_, Postgres>,
    game_version: &str,
    new: &NewGuild<'_>,
) -> Result<Option<Uuid>, ApiError> {
    let candidates: Vec<Uuid> = sqlx::query_scalar(
        r#"
        select g.id
        from guilds g
        join guild_memberships gm on gm.guild_id = g.id
        where g.deleted_at is null
          and gm.user_id = $1
          and gm.manual_role = 'admin'
          and gm.deleted_at is null
          and lower(trim(g.name)) = lower(trim($2))
          and g.region = 'eu'
          and g.faction = $3
          and case
            when $4::text is not null then
                regexp_replace(lower(g.realm), '[^[:alnum:]]', '', 'g')
                    = regexp_replace(lower($4), '[^[:alnum:]]', '', 'g')
            else exists (
                select 1 from characters c
                where c.guild_id = g.id and c.game_version = $5 and c.deleted_at is null
            ) or exists (
                select 1 from compositions co
                where co.guild_id = g.id and co.game_version = $5 and co.deleted_at is null
            )
          end
        order by g.id
        for update of g
        "#,
    )
    .bind(new.importer)
    .bind(new.name)
    .bind(new.faction)
    .bind(new.realm_slug)
    .bind(game_version)
    .fetch_all(&mut **tx)
    .await?;
    // Checked after the rows are locked: a simultaneous import may have linked one of them.
    let free: Vec<Uuid> = sqlx::query_scalar("select g.id from guilds g where g.id=any($1) and not exists(select 1 from bnet_guilds bg where bg.guild_id=g.id and bg.game_version=$2)")
        .bind(&candidates).bind(game_version).fetch_all(&mut **tx).await?;
    match free.as_slice() {
        [] => Ok(None),
        [id] => Ok(Some(*id)),
        _ => Err(ApiError::conflict(
            "battlenet.ambiguous_guild",
            "Several of your site guilds match this guild; rename or delete the extra ones.",
        )),
    }
}

/// Reuse the live association, attach the importer's matching site guild, or create a site guild. An
/// association whose site guild was deleted moves: provider identity is unique and outlives it.
async fn resolve_source(
    tx: &mut Transaction<'_, Postgres>,
    game_version: &str,
    provider_id: i64,
    new: NewGuild<'_>,
) -> Result<GuildSource, ApiError> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("bnet-guild:{game_version}:{provider_id}"))
        .execute(&mut **tx)
        .await?;
    let live=sqlx::query_as::<_,GuildSource>("select bg.* from bnet_guilds bg join guilds g on g.id=bg.guild_id and g.deleted_at is null where bg.region='eu' and bg.game_version=$1 and bg.provider_id=$2")
        .bind(game_version).bind(provider_id).fetch_optional(&mut **tx).await?;
    if let Some(source) = live {
        return Ok(source);
    }
    let guild_id = if let Some(id) = attachable_guild(tx, game_version, &new).await? {
        id
    } else {
        sqlx::query_scalar::<_, Uuid>(
            "insert into guilds(name,realm,region,faction) values($1,$2,'eu',$3) returning id",
        )
        .bind(new.name)
        .bind(new.realm_slug.unwrap_or("WoW Forever"))
        .bind(new.faction)
        .fetch_one(&mut **tx)
        .await?
    };
    Ok(sqlx::query_as::<_,GuildSource>("insert into bnet_guilds(guild_id,region,game_version,provider_id,slug,realm_slug,name,observed_at) values($1,'eu',$2,$3,$4,$5,$6,'-infinity') on conflict(region,game_version,provider_id) do update set guild_id=excluded.guild_id,slug=excluded.slug,realm_slug=excluded.realm_slug,name=excluded.name returning *")
        .bind(guild_id).bind(game_version).bind(provider_id).bind(new.slug).bind(new.realm_slug).bind(new.name).fetch_one(&mut **tx).await?)
}

pub async fn create(
    state: web::Data<AppState>,
    req: HttpRequest,
    payload: web::Json<ImportRequest>,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    auth::validate_csrf_async(&state, &req, context.session_id).await?;
    let observed_after: DateTime<Utc> = sqlx::query_scalar("select clock_timestamp()")
        .fetch_one(&state.db_pool)
        .await?;
    let d=sqlx::query_as::<_,ImportDiscovery>("select d.connection_id,d.character_id,d.game_version,d.provider_guild_id,d.guild_slug,d.guild_name,d.realm_slug,bi.provider_id from bnet_discoveries d join bnet_connections bc on bc.id=d.connection_id join bnet_owned_characters oc on oc.connection_id=bc.id and oc.character_id=d.character_id and oc.active join bnet_character_identities bi on bi.character_id=d.character_id join characters c on c.id=d.character_id and c.user_id=bc.user_id and c.deleted_at is null where d.id=$1 and bc.user_id=$2")
        .bind(payload.discovery_id).bind(context.user_id).fetch_optional(&state.db_pool).await?.ok_or_else(||ApiError::not_found("battlenet.discovery_not_found","Refresh guild suggestions and try again."))?;
    let spaced=sqlx::query("update bnet_connections set last_guild_import_at=clock_timestamp() where id=$1 and (last_guild_import_at is null or last_guild_import_at<clock_timestamp()-make_interval(secs=>$2))")
        .bind(d.connection_id).bind(IMPORT_SPACING_SECONDS).execute(&state.db_pool).await?;
    if spaced.rows_affected() != 1 {
        return Err(ApiError::new(
            actix_web::http::StatusCode::TOO_MANY_REQUESTS,
            "battlenet.rate_limited",
            "A guild import was just requested; wait before trying again.",
        ));
    }
    super::worker::ensure_credentials(&state, d.connection_id).await?;
    let connection = sqlx::query_as::<_, Connection>("select * from bnet_connections where id=$1")
        .bind(d.connection_id)
        .fetch_one(&state.db_pool)
        .await?;
    if connection.reconnect_required || connection.token_expires_at <= Utc::now() {
        return Err(ApiError::conflict(
            "battlenet.reconnect_required",
            "Reconnect Battle.net before importing a guild.",
        ));
    }
    let game = game(&d.game_version)?;
    let client = BattleNetClient::new(&state.http_client, &state.config.battlenet);
    let user_token = crypto::decrypt_token(
        &state.config.security.discord_token_encryption_key,
        &connection.encrypted_access_token,
    )?;
    let account = client
        .account_characters(&user_token, game)
        .await
        .map_err(imports::user_upstream_error)?;
    let owned = imports::parse_account(&account, game)?
        .into_iter()
        .find(|c| c.provider_id == d.provider_id)
        .ok_or_else(|| {
            ApiError::forbidden(
                "battlenet.ownership_required",
                "Battle.net must confirm that you own a guild character.",
            )
        })?;
    let token = client
        .access_token("eu")
        .await
        .map_err(battlenet_bad_gateway)?;
    let guild = client
        .guild(&token, game, d.realm_slug.as_deref(), &d.guild_slug)
        .await
        .map_err(battlenet_bad_gateway)?;
    if guild.get("id").and_then(Value::as_i64) != Some(d.provider_guild_id) {
        return Err(imports::malformed());
    }
    let raw = client
        .guild_roster(&token, game, d.realm_slug.as_deref(), &d.guild_slug)
        .await
        .map_err(battlenet_bad_gateway)?;
    let members = parse_roster(&raw, game, d.provider_guild_id)?;
    if !can_import(&members, d.provider_id) {
        return Err(ApiError::forbidden(
            "battlenet.guild_rank_required",
            "Only the two highest in-game guild ranks can import this guild.",
        ));
    }
    let faction = guild
        .pointer("/faction/type")
        .and_then(Value::as_str)
        .map(str::to_lowercase)
        .filter(|s| matches!(s.as_str(), "alliance" | "horde"))
        .ok_or_else(imports::malformed)?;
    let mut tx = state.db_pool.begin().await?;
    let current=sqlx::query_scalar::<_,bool>("select generation=$2 and not reconnect_required and token_expires_at>now() from bnet_connections where id=$1 for update").bind(connection.id).bind(connection.generation).fetch_one(&mut *tx).await?;
    if !current {
        return Err(ApiError::conflict(
            "battlenet.stale_connection",
            "Battle.net connection changed; retry importing.",
        ));
    }
    let source = resolve_source(
        &mut tx,
        &d.game_version,
        d.provider_guild_id,
        NewGuild {
            name: guild
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&d.guild_name),
            faction: &faction,
            slug: &d.guild_slug,
            realm_slug: d.realm_slug.as_deref(),
            importer: context.user_id,
        },
    )
    .await?;
    let result = apply_roster(&mut tx, &source, &members, observed_after).await?;
    // All roster identities are now locked in canonical order before refreshing the importer.
    let canonical = imports::upsert_character(
        &mut tx,
        game,
        &owned,
        Some(context.user_id),
        Some(source.guild_id),
    )
    .await?;
    if canonical != d.character_id {
        return Err(imports::malformed());
    }
    sqlx::query("insert into bnet_owned_characters(connection_id,character_id,connection_generation) values($1,$2,$3) on conflict(connection_id,character_id) do update set active=true,connection_generation=excluded.connection_generation,observed_at=now()")
        .bind(connection.id).bind(canonical).bind(connection.generation).execute(&mut *tx).await?;
    persistence::recompute_provider_memberships(&mut tx, &[source.guild_id]).await?;
    let (state_name, error_code) = if result.failed_count == 0 {
        ("succeeded", None)
    } else {
        ("partial", Some("battlenet.partial_import"))
    };
    // Due at once: the worker reads talents, which would keep this request waiting too long.
    sqlx::query("insert into bnet_sync_targets(bnet_guild_id,game_version,state,next_run_at,last_success_at,last_finished_at,imported_count,failed_count,error_code) values($1,$2,$4,now(),case when $4='succeeded' then now() end,now(),$3,$5,$6) on conflict(bnet_guild_id,game_version) do nothing")
        .bind(source.id).bind(&d.game_version).bind(result.imported_count).bind(state_name).bind(result.failed_count).bind(error_code).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut response = HttpResponse::Ok();
    if let Some(cookie) = refreshed {
        response.cookie(cookie);
    }
    Ok(response.json(
        json!({"guild_id":source.guild_id,"imported_count":result.imported_count,"failed_count":result.failed_count,"state":state_name}),
    ))
}

pub async fn sync_status(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<Uuid>,
) -> Result<HttpResponse, ApiError> {
    guild_sync(state, req, path.into_inner(), false).await
}
pub async fn sync_retry(
    state: web::Data<AppState>,
    req: HttpRequest,
    path: web::Path<Uuid>,
) -> Result<HttpResponse, ApiError> {
    guild_sync(state, req, path.into_inner(), true).await
}
async fn guild_sync(
    state: web::Data<AppState>,
    req: HttpRequest,
    guild_id: Uuid,
    retry: bool,
) -> Result<HttpResponse, ApiError> {
    let (context, refreshed) = auth::authenticate(&state, &req).await?;
    let role =
        guild_service::require_roster_access(&state.db_pool, guild_id, context.user_id).await?;
    if retry {
        auth::validate_csrf_async(&state, &req, context.session_id).await?;
        if !role.can_manage_roster() {
            return Err(ApiError::forbidden(
                "guild.manage_required",
                "Guild management permission is required.",
            ));
        }
        sqlx::query("update bnet_sync_targets t set next_run_at=now(),state=case when t.state='running' then 'running' else 'queued' end from bnet_guilds bg where bg.id=t.bnet_guild_id and bg.guild_id=$1 and (t.last_started_at is null or t.last_started_at<now()-make_interval(secs=>$2))")
            .bind(guild_id).bind(persistence::MANUAL_REFRESH_SPACING_SECONDS).execute(&state.db_pool).await?;
    }
    let targets=sqlx::query_as::<_,SyncTarget>("select t.* from bnet_sync_targets t join bnet_guilds bg on bg.id=t.bnet_guild_id where bg.guild_id=$1 order by t.game_version")
        .bind(guild_id).fetch_all(&state.db_pool).await?;
    let mut response = if retry {
        HttpResponse::Accepted()
    } else {
        HttpResponse::Ok()
    };
    if let Some(cookie) = refreshed {
        response.cookie(cookie);
    }
    Ok(response.json(json!({"imports":targets})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_roster_preserves_every_rank_and_realmless_character() {
        let raw = json!({"guild":{"id":7},"members":[{"rank":0,"character":{"id":1,"name":"First","surname":"Last"}},{"rank":9,"character":{"id":2,"name":"Low","surname":"Level","level":1}}]});
        let roster = parse_roster(&raw, ImportGame::Forever, 7).unwrap();
        assert_eq!(roster.len(), 2);
        assert_eq!(roster[1].rank, 9);
        assert_eq!(roster[0].character.slug, "first-last");
        assert_eq!(
            roster[0].character.level, None,
            "a missing level keeps the stored one"
        );
        assert_eq!(roster[1].character.level, Some(1));
    }
    #[test]
    fn only_the_confirmed_character_at_rank_zero_or_one_can_import() {
        for (rank, allowed) in [(0, true), (1, true), (2, false), (9, false)] {
            let raw = json!({"guild":{"id":7},"members":[
                {"rank":rank,"character":{"id":1,"name":"Mine","surname":"A"}},
                {"rank":0,"character":{"id":2,"name":"Leader","surname":"B"}}]});
            let roster = parse_roster(&raw, ImportGame::Forever, 7).unwrap();
            assert_eq!(can_import(&roster, 1), allowed, "rank {rank}");
            assert!(!can_import(&roster, 3), "not on the roster");
        }
    }
    #[test]
    fn duplicate_negative_and_paginated_rosters_never_clear_evidence() {
        let member = json!({"rank":0,"character":{"id":1,"name":"A","surname":"B"}});
        assert!(
            parse_roster(
                &json!({"guild":{"id":7},"members":[member.clone(),member]}),
                ImportGame::Forever,
                7
            )
            .is_err()
        );
        assert!(parse_roster(&json!({"guild":{"id":7},"members":[{"rank":-1,"character":{"id":1,"name":"A","surname":"B"}}]}),ImportGame::Forever,7).is_err());
        assert!(
            parse_roster(
                &json!({"guild":{"id":7},"members":[],"page_count":2}),
                ImportGame::Forever,
                7
            )
            .is_err()
        );
        assert_eq!(persistence::role_for_source_rank(0), Some("admin"));
        assert_eq!(persistence::role_for_source_rank(1), Some("admin"));
        assert_eq!(persistence::role_for_source_rank(2), Some("raider"));
    }

    #[test]
    fn wrong_guild_missing_members_rank_or_duplicate_identity_are_rejected() {
        assert!(
            parse_roster(
                &json!({"guild":{"id":8},"members":[]}),
                ImportGame::Forever,
                7
            )
            .is_err()
        );
        assert!(parse_roster(&json!({"guild":{"id":7}}), ImportGame::Forever, 7).is_err());
        assert!(parse_roster(&json!({"guild":{"id":7},"members":[{"character":{"id":1,"name":"A","surname":"B"}}]}),ImportGame::Forever,7).is_err());
    }
}

#[cfg(test)]
mod roster_import_tests {
    use super::*;
    use sqlx::PgPool;

    async fn pool() -> PgPool {
        let pool = PgPool::connect(
            &std::env::var("BNET_TEST_DATABASE_URL").expect("isolated database URL"),
        )
        .await
        .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        pool
    }
    fn unique_id() -> i64 {
        i64::from(Uuid::new_v4().as_fields().0) + 1
    }
    fn member(rank: i32) -> RosterMember {
        let id = unique_id();
        RosterMember {
            character: ImportedCharacter {
                provider_id: id,
                name: format!("Test {id}"),
                slug: format!("test-{id}"),
                surname: Some(id.to_string()),
                realm: None,
                class: "mage".into(),
                race: "Human".into(),
                level: Some(60),
            },
            rank,
            rank_name: None,
        }
    }
    async fn resolve(tx: &mut Transaction<'_, Postgres>, provider_id: i64) -> GuildSource {
        resolve_source(
            tx,
            "forever",
            provider_id,
            NewGuild {
                name: "Roster test",
                faction: "horde",
                slug: "roster-test",
                realm_slug: None,
                importer: Uuid::nil(),
            },
        )
        .await
        .unwrap()
    }
    async fn apply(
        tx: &mut Transaction<'_, Postgres>,
        source: &GuildSource,
        members: &[RosterMember],
    ) -> ImportResult {
        let observed: DateTime<Utc> = sqlx::query_scalar("select clock_timestamp()")
            .fetch_one(&mut **tx)
            .await
            .unwrap();
        apply_roster(tx, source, members, observed).await.unwrap()
    }
    async fn user_with_connection(tx: &mut Transaction<'_, Postgres>) -> (Uuid, Uuid) {
        let user: Uuid = sqlx::query_scalar("insert into users default values returning id")
            .fetch_one(&mut **tx)
            .await
            .unwrap();
        let connection: Uuid = sqlx::query_scalar("insert into bnet_connections(user_id,provider_subject,encrypted_access_token,token_expires_at) values($1,$2,'unused',now()+interval '1 day') returning id")
            .bind(user).bind(Uuid::new_v4().to_string()).fetch_one(&mut **tx).await.unwrap();
        (user, connection)
    }
    async fn own(
        tx: &mut Transaction<'_, Postgres>,
        user: Uuid,
        connection: Uuid,
        m: &RosterMember,
    ) -> Uuid {
        let id = imports::upsert_character(tx, ImportGame::Forever, &m.character, Some(user), None)
            .await
            .unwrap();
        sqlx::query("insert into bnet_owned_characters(connection_id,character_id,connection_generation) select id,$2,generation from bnet_connections where id=$1")
            .bind(connection).bind(id).execute(&mut **tx).await.unwrap();
        id
    }
    async fn role(tx: &mut Transaction<'_, Postgres>, guild: Uuid, user: Uuid) -> Option<String> {
        sqlx::query_scalar("select role from guild_memberships where guild_id=$1 and user_id=$2 and deleted_at is null")
            .bind(guild).bind(user).fetch_optional(&mut **tx).await.unwrap()
    }
    async fn placement(
        tx: &mut Transaction<'_, Postgres>,
        m: &RosterMember,
    ) -> (Uuid, Option<Uuid>, Option<Uuid>) {
        sqlx::query_as("select c.id,c.user_id,c.guild_id from characters c join bnet_character_identities bi on bi.character_id=c.id where bi.game_version='forever' and bi.provider_id=$1")
            .bind(m.character.provider_id).fetch_one(&mut **tx).await.unwrap()
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn account_and_guild_imports_converge_and_departures_keep_characters() {
        let pool = pool().await;
        let mut tx = pool.begin().await.unwrap();
        let (user, connection) = user_with_connection(&mut tx).await;
        let (leader, unowned) = (member(1), member(9));
        let owned = own(&mut tx, user, connection, &leader).await;
        let first = resolve(&mut tx, unique_id()).await;
        let result = apply(&mut tx, &first, &[leader.clone(), unowned.clone()]).await;
        assert_eq!((result.imported_count, result.failed_count), (2, 0));
        assert_eq!(
            placement(&mut tx, &leader).await,
            (owned, Some(user), Some(first.guild_id))
        );
        assert_eq!(placement(&mut tx, &unowned).await.1, None);
        assert_eq!(
            role(&mut tx, first.guild_id, user).await.as_deref(),
            Some("admin")
        );

        // Demotion follows the roster, and a repeated import changes nothing else.
        let demoted = RosterMember {
            rank: 5,
            ..leader.clone()
        };
        apply(&mut tx, &first, &[demoted.clone(), unowned.clone()]).await;
        assert_eq!(
            role(&mut tx, first.guild_id, user).await.as_deref(),
            Some("raider")
        );

        // A transfer moves both the character and the derived access to the other guild.
        let second = resolve(&mut tx, unique_id()).await;
        apply(&mut tx, &second, &[demoted]).await;
        assert_eq!(
            placement(&mut tx, &leader).await,
            (owned, Some(user), Some(second.guild_id))
        );
        assert_eq!(role(&mut tx, first.guild_id, user).await, None);
        assert_eq!(
            role(&mut tx, second.guild_id, user).await.as_deref(),
            Some("raider")
        );

        // Leaving every guild keeps the character and its owner.
        apply(&mut tx, &second, &[]).await;
        assert_eq!(placement(&mut tx, &leader).await, (owned, Some(user), None));
        assert_eq!(role(&mut tx, second.guild_id, user).await, None);
        tx.rollback().await.unwrap();
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn one_conflicting_record_is_partial_and_does_not_block_the_roster() {
        let pool = pool().await;
        let mut tx = pool.begin().await.unwrap();
        let source = resolve(&mut tx, unique_id()).await;
        let (ambiguous, fine) = (member(3), member(4));
        let other: Uuid = sqlx::query_scalar("insert into guilds(name,realm,region,faction) values('Legacy','test','eu','horde') returning id")
            .fetch_one(&mut *tx).await.unwrap();
        for guild in [source.guild_id, other] {
            sqlx::query("insert into characters(guild_id,game_version,name,region,class,race,spec,role,rank) values($1,'forever',$2,'eu','mage','Human','Frost','ranged','main')")
                .bind(guild).bind(&ambiguous.character.name).execute(&mut *tx).await.unwrap();
        }
        let result = apply(&mut tx, &source, &[ambiguous.clone(), fine.clone()]).await;
        assert_eq!((result.imported_count, result.failed_count), (1, 1));
        assert_eq!(placement(&mut tx, &fine).await.2, Some(source.guild_id));
        let untouched: i64 = sqlx::query_scalar("select count(*) from characters c where c.name=$1 and c.deleted_at is null and not exists(select 1 from bnet_character_identities bi where bi.character_id=c.id)")
            .bind(&ambiguous.character.name).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(untouched, 2, "ambiguous records are never merged");
        tx.rollback().await.unwrap();
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn mapped_ranks_follow_the_roster_and_overrides_win() {
        let pool = pool().await;
        let mut tx = pool.begin().await.unwrap();
        let (first, second) = (
            resolve(&mut tx, unique_id()).await,
            resolve(&mut tx, unique_id()).await,
        );
        for (guild, guild_rank, rank) in [
            (first.guild_id, 1, "main"),
            (first.guild_id, 4, "alt"),
            (second.guild_id, 4, "main"),
        ] {
            sqlx::query("insert into guild_rank_mappings(guild_id,game_version,guild_rank,character_rank) values($1,'forever',$2,$3)")
                .bind(guild).bind(guild_rank).bind(rank).execute(&mut *tx).await.unwrap();
        }
        // The other game's mapping for the same site guild must not apply.
        sqlx::query("insert into guild_rank_mappings(guild_id,game_version,guild_rank,character_rank) values($1,'classicann',7,'main')")
            .bind(first.guild_id).execute(&mut *tx).await.unwrap();
        let ranks = async |tx: &mut Transaction<'_, Postgres>, members: &[&RosterMember]| {
            let mut out = Vec::new();
            for m in members {
                let id = placement(tx, m).await.0;
                out.push(
                    sqlx::query_scalar::<_, String>("select rank from characters where id=$1")
                        .bind(id)
                        .fetch_one(&mut **tx)
                        .await
                        .unwrap(),
                );
            }
            out
        };
        let (officer, officer_alt, social, unmapped) = (member(1), member(1), member(4), member(7));
        let all = [&officer, &officer_alt, &social, &unmapped];
        let roster: Vec<RosterMember> = all.iter().map(|m| (*m).clone()).collect();
        apply(&mut tx, &first, &roster).await;
        assert_eq!(ranks(&mut tx, &all).await, ["main", "main", "alt", "alt"]);

        let overridden = placement(&mut tx, &officer_alt).await.0;
        sqlx::query("update characters set rank_override='alt', rank='alt' where id=$1")
            .bind(overridden)
            .execute(&mut *tx)
            .await
            .unwrap();
        apply(&mut tx, &first, &roster).await;
        assert_eq!(ranks(&mut tx, &all).await, ["main", "alt", "alt", "alt"]);

        // A demotion, a departure and a transfer all follow without touching the override.
        let demoted = RosterMember {
            rank: 4,
            ..officer.clone()
        };
        apply(&mut tx, &first, &[demoted, officer_alt.clone()]).await;
        assert_eq!(ranks(&mut tx, &all).await, ["alt", "alt", "alt", "alt"]);
        apply(&mut tx, &second, &[social.clone(), officer_alt.clone()]).await;
        assert_eq!(ranks(&mut tx, &all).await, ["alt", "alt", "main", "alt"]);
        apply(&mut tx, &second, &[]).await;
        assert_eq!(ranks(&mut tx, &all).await, ["alt", "alt", "alt", "alt"]);
        tx.rollback().await.unwrap();
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn swapped_and_reused_names_import_completely() {
        let pool = pool().await;
        let mut tx = pool.begin().await.unwrap();
        let source = resolve(&mut tx, unique_id()).await;
        let (a, b, leaver) = (member(3), member(4), member(5));
        apply(&mut tx, &source, &[a.clone(), b.clone(), leaver.clone()]).await;
        let before = [
            placement(&mut tx, &a).await.0,
            placement(&mut tx, &b).await.0,
        ];
        let renamed = |m: &RosterMember, name: &str| {
            let mut m = m.clone();
            m.character.name = name.to_owned();
            m
        };
        let newcomer = renamed(&member(6), &leaver.character.name);
        // Both orders: whichever member is applied first takes a name the other still holds.
        for (first, second) in [(&a, &b), (&b, &a)] {
            let result = apply(
                &mut tx,
                &source,
                &[
                    newcomer.clone(),
                    renamed(first, &second.character.name),
                    renamed(second, &first.character.name),
                ],
            )
            .await;
            assert_eq!((result.imported_count, result.failed_count), (3, 0));
            apply(&mut tx, &source, &[a.clone(), b.clone(), leaver.clone()]).await;
        }
        assert_eq!(
            before,
            [
                placement(&mut tx, &a).await.0,
                placement(&mut tx, &b).await.0
            ]
        );
        assert_ne!(
            placement(&mut tx, &newcomer).await.0,
            placement(&mut tx, &leaver).await.0,
            "a reused name is a different character"
        );
        tx.rollback().await.unwrap();
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn a_name_held_outside_the_roster_is_partial_and_keeps_the_transaction_usable() {
        let pool = pool().await;
        let mut tx = pool.begin().await.unwrap();
        let source = resolve(&mut tx, unique_id()).await;
        let (holder, taker, fine) = (member(3), member(4), member(5));
        // Identified through an account import and placed in the guild, but never on this roster.
        imports::upsert_character(
            &mut tx,
            ImportGame::Forever,
            &holder.character,
            None,
            Some(source.guild_id),
        )
        .await
        .unwrap();
        let (user, connection) = user_with_connection(&mut tx).await;
        own(&mut tx, user, connection, &taker).await;
        let mut taker = taker;
        apply(&mut tx, &source, std::slice::from_ref(&taker)).await;
        taker.character.name = holder.character.name.clone();
        let result = apply(&mut tx, &source, &[taker, fine.clone()]).await;
        assert_eq!((result.imported_count, result.failed_count), (1, 1));
        assert_eq!(
            role(&mut tx, source.guild_id, user).await.as_deref(),
            Some("raider"),
            "a skipped member keeps access"
        );
        assert_eq!(placement(&mut tx, &fine).await.2, Some(source.guild_id));
        tx.rollback().await.unwrap();
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn a_shared_former_member_does_not_make_either_roster_stale() {
        let pool = pool().await;
        let mut tx = pool.begin().await.unwrap();
        let (first, second) = (
            resolve(&mut tx, unique_id()).await,
            resolve(&mut tx, unique_id()).await,
        );
        let mover = member(3);
        apply(&mut tx, &first, std::slice::from_ref(&mover)).await;
        apply(&mut tx, &second, std::slice::from_ref(&mover)).await;
        let observed: DateTime<Utc> = sqlx::query_scalar("select clock_timestamp()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // Both fetched at the same moment; applying one must not invalidate the other.
        apply_roster(&mut tx, &second, std::slice::from_ref(&mover), observed)
            .await
            .unwrap();
        apply_roster(&mut tx, &first, &[], observed).await.unwrap();
        // A stale roster that still lists the mover is rejected.
        assert_eq!(
            apply_roster(&mut tx, &first, &[mover], observed)
                .await
                .unwrap_err()
                .code,
            "battlenet.stale_roster"
        );
        tx.rollback().await.unwrap();
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn deleted_site_guild_can_be_imported_again_and_stale_rosters_are_fenced() {
        let pool = pool().await;
        let mut tx = pool.begin().await.unwrap();
        let provider_id = unique_id();
        let first = resolve(&mut tx, provider_id).await;
        assert_eq!(resolve(&mut tx, provider_id).await.guild_id, first.guild_id);
        let m = member(2);
        apply(&mut tx, &first, std::slice::from_ref(&m)).await;
        let character = placement(&mut tx, &m).await.0;
        sqlx::query("update guilds set deleted_at=now() where id=$1")
            .bind(first.guild_id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let again = resolve(&mut tx, provider_id).await;
        assert_eq!(again.id, first.id);
        assert_ne!(again.guild_id, first.guild_id);
        // A worker that read the association before it moved must not write to the deleted guild.
        let now: DateTime<Utc> = sqlx::query_scalar("select clock_timestamp()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(
            apply_roster(&mut tx, &first, std::slice::from_ref(&m), now)
                .await
                .unwrap_err()
                .code,
            "battlenet.stale_roster"
        );
        apply(&mut tx, &again, std::slice::from_ref(&m)).await;
        assert_eq!(
            placement(&mut tx, &m).await,
            (character, None, Some(again.guild_id))
        );
        // A response observed before the latest applied roster is rejected, not applied.
        assert_eq!(
            apply_roster(&mut tx, &again, &[], now)
                .await
                .unwrap_err()
                .code,
            "battlenet.stale_roster"
        );
        tx.rollback().await.unwrap();
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn only_a_manual_admins_matching_site_guild_is_attached() {
        let pool = pool().await;
        let mut tx = pool.begin().await.unwrap();
        let (user, _) = user_with_connection(&mut tx).await;
        let name = format!("Attach {}", unique_id());
        let site_guild = async |tx: &mut Transaction<'_, Postgres>, realm: &str, role: &str| {
            let id: Uuid = sqlx::query_scalar("insert into guilds(name,realm,region,faction) values($1,$2,'eu','horde') returning id")
                .bind(format!(" {} ", name.to_uppercase())).bind(realm).fetch_one(&mut **tx).await.unwrap();
            sqlx::query("insert into guild_memberships(guild_id,user_id,role) values($1,$2,$3)")
                .bind(id)
                .bind(user)
                .bind(role)
                .execute(&mut **tx)
                .await
                .unwrap();
            id
        };
        let attach = async |tx: &mut Transaction<'_, Postgres>,
                            version: &str,
                            faction: &str,
                            realm: Option<&str>| {
            attachable_guild(
                tx,
                version,
                &NewGuild {
                    name: &name,
                    faction,
                    slug: "attach",
                    realm_slug: realm,
                    importer: user,
                },
            )
            .await
        };
        let ann = "classicann";
        let officer_guild = site_guild(&mut tx, "Dragon's Call", "officer").await;
        let realm = Some("dragons-call");
        assert_eq!(attach(&mut tx, ann, "horde", realm).await.unwrap(), None);
        // An admin role that only Battle.net granted is not enough either.
        sqlx::query("update guild_memberships set provider_role='admin' where guild_id=$1")
            .bind(officer_guild)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(attach(&mut tx, ann, "horde", realm).await.unwrap(), None);

        let own = site_guild(&mut tx, "Dragon's Call", "admin").await;
        assert_eq!(
            attach(&mut tx, ann, "horde", realm).await.unwrap(),
            Some(own)
        );
        assert_eq!(attach(&mut tx, ann, "alliance", realm).await.unwrap(), None);
        assert_eq!(
            attach(&mut tx, ann, "horde", Some("other")).await.unwrap(),
            None
        );
        // Same name in the other game is not enough; existing use for that game is.
        assert_eq!(
            attach(&mut tx, "forever", "horde", None).await.unwrap(),
            None
        );
        let legacy = member(2);
        let legacy_id: Uuid = sqlx::query_scalar("insert into characters(guild_id,game_version,name,region,class,race,spec,role,rank) values($1,'forever',$2,'eu','mage','Human','Frost','ranged','main') returning id")
            .bind(own).bind(&legacy.character.name).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(
            attach(&mut tx, "forever", "horde", None).await.unwrap(),
            Some(own)
        );

        // Importing keeps the legacy character, and so its composition slots, where it was.
        let source = resolve_source(
            &mut tx,
            "forever",
            unique_id(),
            NewGuild {
                name: &name,
                faction: "horde",
                slug: "attach",
                realm_slug: None,
                importer: user,
            },
        )
        .await
        .unwrap();
        assert_eq!(source.guild_id, own);
        apply(&mut tx, &source, std::slice::from_ref(&legacy)).await;
        assert_eq!(
            placement(&mut tx, &legacy).await,
            (legacy_id, None, Some(own))
        );
        assert_eq!(
            role(&mut tx, own, user).await.as_deref(),
            Some("admin"),
            "the manual role is untouched"
        );
        // Already linked for this game, and two matches are never guessed between.
        assert_eq!(
            attach(&mut tx, "forever", "horde", None).await.unwrap(),
            None
        );
        site_guild(&mut tx, "dragons call", "admin").await;
        assert_eq!(
            attach(&mut tx, ann, "horde", realm).await.unwrap_err().code,
            "battlenet.ambiguous_guild"
        );
        tx.rollback().await.unwrap();
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn simultaneous_imports_create_one_association() {
        let pool = pool().await;
        let provider_id = unique_id();
        let import = || {
            let pool = pool.clone();
            actix_web::rt::spawn(async move {
                let mut tx = pool.begin().await.unwrap();
                let source = resolve(&mut tx, provider_id).await;
                tx.commit().await.unwrap();
                source.guild_id
            })
        };
        let (a, b) = (import(), import());
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        assert_eq!(a, b);
        for sql in [
            "delete from bnet_guilds where guild_id=$1",
            "delete from guilds where id=$1",
        ] {
            sqlx::query(sql).bind(a).execute(&pool).await.unwrap();
        }
    }

    /// `BNET_LIVE_GUILDS` is `game:realm:slug` entries separated by commas; realm is empty for Forever.
    #[actix_web::test]
    #[ignore = "requires BNET_LIVE_GUILDS, real credentials and isolated PostgreSQL"]
    async fn live_public_rosters_import_completely() {
        let config = crate::config::Config::from_env().expect("complete environment");
        let pool = pool().await;
        let http = reqwest::Client::new();
        let client = BattleNetClient::new(&http, &config.battlenet);
        let token = client.access_token("eu").await.unwrap();
        for entry in std::env::var("BNET_LIVE_GUILDS").unwrap().split(',') {
            let parts: Vec<&str> = entry.split(':').collect();
            let live_game = game(parts[0]).unwrap();
            let realm = Some(parts[1]).filter(|r| !r.is_empty());
            let guild = client
                .guild(&token, live_game, realm, parts[2])
                .await
                .unwrap();
            let id = guild["id"].as_i64().unwrap();
            assert!(
                guild
                    .pointer("/faction/type")
                    .and_then(Value::as_str)
                    .is_some(),
                "guild import requires a faction"
            );
            let raw = client
                .guild_roster(&token, live_game, realm, parts[2])
                .await
                .unwrap();
            let members = parse_roster(&raw, live_game, id).unwrap();
            assert_eq!(members.len(), raw["members"].as_array().unwrap().len());
            assert!(
                members
                    .iter()
                    .all(|m| m.character.class != "unknown" && m.character.race != "unknown")
            );
            let mut tx = pool.begin().await.unwrap();
            let source = resolve_source(
                &mut tx,
                parts[0],
                id,
                NewGuild {
                    name: "Live",
                    faction: "horde",
                    slug: parts[2],
                    realm_slug: realm,
                    importer: Uuid::nil(),
                },
            )
            .await
            .unwrap();
            for _ in 0..2 {
                let result = apply(&mut tx, &source, &members).await;
                assert_eq!(result.imported_count as usize, members.len());
                assert_eq!(result.failed_count, 0);
            }
            let stored: i64 =
                sqlx::query_scalar("select count(*) from characters where guild_id=$1")
                    .bind(source.guild_id)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(stored as usize, members.len());
            println!(
                "{} roster imported twice: {} members",
                parts[0],
                members.len()
            );
            tx.rollback().await.unwrap();
        }
    }
}
