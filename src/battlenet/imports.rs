//! Canonical identity and ownership imports shared with complete guild-roster imports.
use std::collections::BTreeMap;

use serde_json::Value;
use sqlx::{Acquire as _, Postgres, Transaction};
use uuid::Uuid;

use super::{
    client::{BattleNetClient, BattleNetError},
    dto::ImportGame,
    persistence::{self, Connection, SyncGuard},
    service::battlenet_bad_gateway,
};
use crate::{api::error::ApiError, auth::crypto, state::AppState};

#[derive(Debug, Clone, PartialEq)]
pub struct ImportedCharacter {
    pub provider_id: i64,
    pub name: String,
    pub slug: String,
    pub surname: Option<String>,
    pub realm: Option<String>,
    pub class: String,
    pub race: String,
    /// Absent from some provider payloads; then the stored level is kept.
    pub level: Option<i32>,
}

#[derive(Debug, Default)]
pub struct ImportResult {
    pub imported_count: i32,
    pub failed_count: i32,
}

pub fn user_upstream_error(error: BattleNetError) -> ApiError {
    if matches!(
        error,
        BattleNetError::HttpStatus {
            status: reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN,
            ..
        }
    ) {
        ApiError::conflict(
            "battlenet.reconnect_required",
            "Reconnect Battle.net to authorize character access.",
        )
    } else {
        battlenet_bad_gateway(error)
    }
}

pub fn malformed() -> ApiError {
    ApiError::bad_gateway(
        "battlenet.invalid_import_response",
        "Battle.net returned incomplete or invalid import data.",
    )
}

fn nonblank(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Roster entries identify class and race by ID only; account and profile payloads add a name.
fn named_or_indexed(value: Option<&Value>, name_for: fn(i64) -> Option<&'static str>) -> String {
    nonblank(value.and_then(|v| v.get("name")))
        .or_else(|| {
            value
                .and_then(|v| v.get("id"))
                .and_then(Value::as_i64)
                .and_then(name_for)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unknown".into())
}

/// `playable-class/index`, identical in both games' static namespaces.
fn class_name(id: i64) -> Option<&'static str> {
    Some(match id {
        1 => "Warrior",
        2 => "Paladin",
        3 => "Hunter",
        4 => "Rogue",
        5 => "Priest",
        7 => "Shaman",
        8 => "Mage",
        9 => "Warlock",
        11 => "Druid",
        _ => return None,
    })
}

/// `playable-race/index`; 10 and 11 exist only in Anniversary, 95 and 96 only in Forever.
fn race_name(id: i64) -> Option<&'static str> {
    Some(match id {
        1 => "Human",
        2 => "Orc",
        3 => "Dwarf",
        4 => "Night Elf",
        5 => "Undead",
        6 => "Tauren",
        7 => "Gnome",
        8 => "Troll",
        10 => "Blood Elf",
        11 => "Draenei",
        95 => "High Order Skyborne",
        96 => "Windshaper Skyborne",
        _ => return None,
    })
}

/// Conflicts with one existing record. They are reported as a partial result so that one unresolved
/// record cannot block every other character.
pub fn is_character_conflict(error: &ApiError) -> bool {
    matches!(
        error.code,
        "battlenet.ambiguous_character"
            | "battlenet.character_owner_conflict"
            | "battlenet.deleted_character"
            | "battlenet.character_identity_conflict"
            | "battlenet.character_name_conflict"
    )
}

/// A missing character array is not proof that an account has no characters.
pub fn parse_account(value: &Value, game: ImportGame) -> Result<Vec<ImportedCharacter>, ApiError> {
    reject_pagination(value)?;
    let accounts = value
        .get("wow_accounts")
        .and_then(Value::as_array)
        .ok_or_else(malformed)?;
    let mut characters = BTreeMap::new();
    for account in accounts {
        reject_pagination(account)?;
        for raw in account
            .get("characters")
            .and_then(Value::as_array)
            .ok_or_else(malformed)?
        {
            let character = parse_character(raw, game)?;
            if let Some(existing) = characters.insert(character.provider_id, character.clone())
                && existing != character
            {
                return Err(malformed());
            }
        }
    }
    Ok(characters.into_values().collect())
}

fn reject_pagination(value: &Value) -> Result<(), ApiError> {
    // No untrusted upstream URL is followed. Unsupported pagination must never clear evidence.
    if value
        .get("_links")
        .and_then(|v| v.get("next"))
        .is_some_and(|v| !v.is_null())
        || value.get("next").is_some_and(|v| !v.is_null())
        || value
            .get("pageCount")
            .and_then(Value::as_i64)
            .is_some_and(|n| n > 1)
        || value
            .get("page_count")
            .and_then(Value::as_i64)
            .is_some_and(|n| n > 1)
    {
        return Err(ApiError::bad_gateway(
            "battlenet.pagination_unsupported",
            "Battle.net returned paginated data which cannot yet be imported completely.",
        ));
    }
    Ok(())
}

pub fn parse_character(raw: &Value, game: ImportGame) -> Result<ImportedCharacter, ApiError> {
    let provider_id = raw
        .get("id")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
        .ok_or_else(malformed)?;
    let first = nonblank(raw.get("name")).ok_or_else(malformed)?;
    let surname = nonblank(raw.get("surname"));
    let (name, slug, realm) = match game {
        ImportGame::ClassicAnn => {
            let realm =
                nonblank(raw.get("realm").and_then(|v| v.get("slug"))).ok_or_else(malformed)?;
            (
                first.clone(),
                first.to_lowercase(),
                Some(realm.to_lowercase()),
            )
        }
        ImportGame::Forever => {
            let surname = surname.as_deref().ok_or_else(malformed)?;
            let slug = nonblank(raw.get("slug"))
                .unwrap_or_else(|| format!("{}-{}", first.to_lowercase(), surname.to_lowercase()));
            (format!("{first} {surname}"), slug.to_lowercase(), None)
        }
    };
    Ok(ImportedCharacter {
        provider_id,
        name,
        slug,
        surname,
        realm,
        level: raw
            .get("level")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .filter(|v| *v >= 0),
        class: named_or_indexed(
            raw.get("playable_class")
                .or_else(|| raw.get("character_class")),
            class_name,
        )
        .to_lowercase(),
        race: named_or_indexed(
            raw.get("playable_race").or_else(|| raw.get("race")),
            race_name,
        ),
    })
}

fn name_conflict(error: sqlx::Error) -> ApiError {
    if error
        .as_database_error()
        .is_some_and(|e| e.constraint() == Some("idx_characters_active_identity"))
    {
        return ApiError::conflict(
            "battlenet.character_name_conflict",
            "Another character on this roster still has this name.",
        );
    }
    error.into()
}

/// `None` when this character conflicts with an existing record. The savepoint undoes its writes
/// only, so the rest of the import can continue.
pub async fn try_upsert_character(
    tx: &mut Transaction<'_, Postgres>,
    game: ImportGame,
    character: &ImportedCharacter,
    owner: Option<Uuid>,
    guild_id: Option<Uuid>,
) -> Result<Option<Uuid>, ApiError> {
    let mut savepoint = tx.begin().await?;
    match upsert_character(&mut savepoint, game, character, owner, guild_id).await {
        Ok(id) => {
            savepoint.commit().await?;
            Ok(Some(id))
        }
        Err(error) if is_character_conflict(&error) => {
            savepoint.rollback().await?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Caller holds its generation/lease fence. Advisory identity locks serialize account and guild paths.
pub async fn upsert_character(
    tx: &mut Transaction<'_, Postgres>,
    game: ImportGame,
    character: &ImportedCharacter,
    owner: Option<Uuid>,
    guild_id: Option<Uuid>,
) -> Result<Uuid, ApiError> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "bnet:eu:{}:{}",
            game.as_str(),
            character.provider_id
        ))
        .execute(&mut **tx)
        .await?;
    let canonical = sqlx::query_scalar::<_,Uuid>("select character_id from bnet_character_identities where region='eu' and game_version=$1 and provider_id=$2 for update")
        .bind(game.as_str()).bind(character.provider_id).fetch_optional(&mut **tx).await?;
    let id = if let Some(id) = canonical {
        id
    } else {
        let candidates = persistence::legacy_character_candidates(
            tx,
            game.as_str(),
            character.realm.as_deref(),
            &character.name,
        )
        .await?;
        if let Some(id) = persistence::unambiguous_candidate(&candidates)? {
            id
        } else {
            sqlx::query_scalar("insert into characters(name,region,server,class,race,spec,role,rank,game_version,user_id,guild_id,level) values($1,'eu',$2,$3,$4,'','unknown','alt',$5,$6,$7,$8) returning id")
                .bind(&character.name).bind(&character.realm).bind(&character.class).bind(&character.race).bind(game.as_str()).bind(owner).bind(guild_id).bind(character.level).fetch_one(&mut **tx).await.map_err(name_conflict)?
        }
    };
    let row = sqlx::query_as::<_, (Option<Uuid>, Option<chrono::DateTime<chrono::Utc>>)>(
        "select user_id,deleted_at from characters where id=$1 for update",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if row.1.is_some() {
        return Err(ApiError::conflict(
            "battlenet.deleted_character",
            "A deleted character already has this provider identity.",
        ));
    }
    let verified_elsewhere = match owner {
        Some(owner) => sqlx::query_scalar::<_, bool>("select exists(select 1 from bnet_owned_characters oc join bnet_connections bc on bc.id=oc.connection_id where oc.character_id=$1 and oc.active and bc.user_id<>$2)")
            .bind(id).bind(owner).fetch_one(&mut **tx).await?,
        None => false,
    };
    if verified_elsewhere || (owner.is_some() && row.0.is_some() && owner != row.0) {
        return Err(ApiError::conflict(
            "battlenet.character_owner_conflict",
            "This character is already bound to another user.",
        ));
    }
    let existing_id = sqlx::query_scalar::<_, i64>(
        "select provider_id from bnet_character_identities where character_id=$1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    if existing_id.is_some_and(|value| value != character.provider_id) {
        return Err(ApiError::conflict(
            "battlenet.character_identity_conflict",
            "Existing character is associated with a different provider identity.",
        ));
    }
    sqlx::query("insert into bnet_character_identities(character_id,region,game_version,provider_id,slug,surname,realm_slug) values($1,'eu',$2,$3,$4,$5,$6) on conflict(character_id) do update set slug=excluded.slug,surname=excluded.surname,realm_slug=excluded.realm_slug,observed_at=now()")
        .bind(id).bind(game.as_str()).bind(character.provider_id).bind(&character.slug).bind(&character.surname).bind(&character.realm).execute(&mut **tx).await?;
    // Keep manually selected metadata/preferences on existing characters. Provider names remain canonical.
    sqlx::query("update characters set name=$2,server=$3,user_id=coalesce(user_id,$4),guild_id=coalesce($5,guild_id),class=case when class='unknown' then $6 else class end,race=case when race='unknown' then $7 else race end,level=coalesce($8,level) where id=$1")
        .bind(id).bind(&character.name).bind(&character.realm).bind(owner).bind(guild_id).bind(&character.class).bind(&character.race).bind(character.level).execute(&mut **tx).await.map_err(name_conflict)?;
    Ok(id)
}

/// A complete account result no longer lists these characters, so their owner is unknown again and
/// the next verified owner can bind them. Characters listed but skipped as conflicts are kept.
async fn release_lost_characters(
    tx: &mut Transaction<'_, Postgres>,
    connection_id: Uuid,
    user_id: Uuid,
    game: ImportGame,
    confirmed: &[i64],
) -> Result<(), ApiError> {
    sqlx::query("update bnet_owned_characters o set active=false,observed_at=now() from bnet_character_identities bi where o.character_id=bi.character_id and o.connection_id=$1 and bi.game_version=$2 and o.active and not (bi.provider_id=any($3))")
        .bind(connection_id).bind(game.as_str()).bind(confirmed).execute(&mut **tx).await?;
    sqlx::query("update characters c set user_id=null from bnet_owned_characters o, bnet_character_identities bi where o.character_id=c.id and bi.character_id=c.id and o.connection_id=$1 and not o.active and c.user_id=$2 and bi.game_version=$3 and not (bi.provider_id=any($4))")
        .bind(connection_id).bind(user_id).bind(game.as_str()).bind(confirmed).execute(&mut **tx).await?;
    Ok(())
}

pub async fn import_account(
    state: &AppState,
    connection_id: Uuid,
    game: ImportGame,
    guard: Option<&SyncGuard>,
) -> Result<ImportResult, ApiError> {
    let connection = sqlx::query_as::<_, Connection>("select * from bnet_connections where id=$1")
        .bind(connection_id)
        .fetch_one(&state.db_pool)
        .await?;
    if connection.reconnect_required || connection.token_expires_at <= chrono::Utc::now() {
        return Err(ApiError::conflict(
            "battlenet.reconnect_required",
            "Reconnect Battle.net to refresh your characters.",
        ));
    }
    let token = crypto::decrypt_token(
        &state.config.security.discord_token_encryption_key,
        &connection.encrypted_access_token,
    )?;
    let client = BattleNetClient::new(&state.http_client, &state.config.battlenet);
    let payload = client
        .account_characters(&token, game)
        .await
        .map_err(user_upstream_error)?;
    let characters = parse_account(&payload, game)?;
    let mut profiles = Vec::with_capacity(characters.len());
    let mut failed_count = 0;
    for character in &characters {
        match client
            .character_for_game(
                &token,
                "eu",
                game.as_str(),
                character.realm.as_deref().unwrap_or(""),
                &character.slug,
            )
            .await
        {
            Ok(Some(profile))
                if profile.get("id").and_then(Value::as_i64) == Some(character.provider_id) =>
            {
                profiles.push(Some(profile))
            }
            Ok(None) => {
                profiles.push(None);
                failed_count += 1;
            }
            Ok(Some(_)) => {
                profiles.push(None);
                failed_count += 1;
            }
            Err(
                error @ BattleNetError::HttpStatus {
                    status: reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN,
                    ..
                },
            ) => return Err(user_upstream_error(error)),
            Err(error @ BattleNetError::RateLimited { .. }) => {
                return Err(battlenet_bad_gateway(error));
            }
            Err(_) => {
                profiles.push(None);
                failed_count += 1;
            }
        }
    }
    // One complete roster request per discovered guild establishes eligibility without trusting
    // profile metadata or browser-submitted ranks. Failed lookups keep eligibility unknown.
    let mut rosters = BTreeMap::new();
    for (character, profile) in characters.iter().zip(&profiles) {
        let Some(guild) = profile
            .as_ref()
            .and_then(|p| p.get("guild"))
            .filter(|v| !v.is_null())
        else {
            continue;
        };
        let Some(guild_id) = guild.get("id").and_then(Value::as_i64).filter(|id| *id > 0) else {
            continue;
        };
        if rosters.contains_key(&guild_id) {
            continue;
        }
        let Some(name) = nonblank(guild.get("name")) else {
            continue;
        };
        let slug =
            nonblank(guild.get("slug")).unwrap_or_else(|| name.to_lowercase().replace(' ', "-"));
        let realm = nonblank(guild.pointer("/realm/slug")).or_else(|| character.realm.clone());
        let roster = match client
            .guild_roster(&token, game, realm.as_deref(), &slug)
            .await
        {
            Ok(raw) => super::guild_imports::parse_roster(&raw, game, guild_id).ok(),
            Err(
                error @ BattleNetError::HttpStatus {
                    status: reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN,
                    ..
                },
            ) => return Err(user_upstream_error(error)),
            Err(error @ BattleNetError::RateLimited { .. }) => {
                return Err(battlenet_bad_gateway(error));
            }
            Err(_) => None,
        };
        if roster.is_none() {
            failed_count += 1;
        }
        rosters.insert(guild_id, roster);
    }
    let mut tx = state.db_pool.begin().await?;
    let result = apply_account(
        &mut tx,
        &connection,
        game,
        guard,
        FetchedAccount {
            characters,
            profiles,
            rosters,
            failed_count,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(result)
}

/// A complete character list; profiles and rosters are `None` where they could not be read.
struct FetchedAccount {
    characters: Vec<ImportedCharacter>,
    profiles: Vec<Option<Value>>,
    rosters: BTreeMap<i64, Option<Vec<super::guild_imports::RosterMember>>>,
    failed_count: i32,
}

async fn apply_account(
    tx: &mut Transaction<'_, Postgres>,
    connection: &Connection,
    game: ImportGame,
    guard: Option<&SyncGuard>,
    fetched: FetchedAccount,
) -> Result<ImportResult, ApiError> {
    let connection_id = connection.id;
    let FetchedAccount {
        characters,
        profiles,
        rosters,
        mut failed_count,
    } = fetched;
    let valid = sqlx::query_scalar::<_,bool>("select generation=$2 and not reconnect_required and token_expires_at>now() from bnet_connections where id=$1 for update")
        .bind(connection_id).bind(connection.generation).fetch_one(&mut **tx).await?;
    if !valid {
        return Err(ApiError::conflict(
            "battlenet.stale_connection",
            "Battle.net connection changed during import; retry.",
        ));
    }
    if let Some(guard) = guard {
        guard.check(tx).await?;
    }
    let mut imported = Vec::with_capacity(characters.len());
    for (character, profile) in characters.iter().zip(profiles.iter()) {
        let Some(id) =
            try_upsert_character(tx, game, character, Some(connection.user_id), None).await?
        else {
            failed_count += 1;
            continue;
        };
        imported.push(id);
        sqlx::query("insert into bnet_owned_characters(connection_id,character_id,connection_generation) values($1,$2,$3) on conflict(connection_id,character_id) do update set connection_generation=excluded.connection_generation,active=true,observed_at=now()")
            .bind(connection_id).bind(id).bind(connection.generation).execute(&mut **tx).await?;
        if let Some(profile) = profile {
            if let Some(guild) = profile.get("guild").filter(|v| !v.is_null())
                && (guild
                    .get("id")
                    .and_then(Value::as_i64)
                    .filter(|n| *n > 0)
                    .is_none()
                    || nonblank(guild.get("name")).is_none())
            {
                failed_count += 1;
                continue; // Preserve the last valid discovery when upstream guild metadata is malformed.
            }
            sqlx::query("delete from bnet_discoveries where connection_id=$1 and character_id=$2 and game_version=$3")
                .bind(connection_id).bind(id).bind(game.as_str()).execute(&mut **tx).await?;
            if let Some(guild) = profile.get("guild").filter(|v| !v.is_null()) {
                if let (Some(guild_id), Some(name)) = (
                    guild.get("id").and_then(Value::as_i64).filter(|n| *n > 0),
                    nonblank(guild.get("name")),
                ) {
                    let slug = nonblank(guild.get("slug"))
                        .unwrap_or_else(|| name.to_lowercase().replace(' ', "-"));
                    let realm = nonblank(guild.get("realm").and_then(|v| v.get("slug")))
                        .or_else(|| character.realm.clone());
                    sqlx::query("insert into bnet_discoveries(connection_id,character_id,game_version,provider_guild_id,guild_slug,guild_name,realm_slug,faction,guild_rank) values($1,$2,$3,$4,$5,$6,$7,$8,$9)")
                        .bind(connection_id).bind(id).bind(game.as_str()).bind(guild_id).bind(slug).bind(name).bind(realm).bind(nonblank(profile.get("faction").and_then(|v|v.get("type"))).map(|s|s.to_lowercase())).bind(rosters.get(&guild_id).and_then(|r|r.as_ref()).and_then(|r|r.iter().find(|m|m.character.provider_id==character.provider_id)).map(|m|m.rank)).execute(&mut **tx).await?;
                } else {
                    failed_count += 1;
                }
            }
        }
    }
    let confirmed: Vec<i64> = characters.iter().map(|c| c.provider_id).collect();
    release_lost_characters(tx, connection_id, connection.user_id, game, &confirmed).await?;
    sqlx::query("delete from bnet_discoveries d where d.connection_id=$1 and d.game_version=$2 and not (d.character_id=any($3))")
        .bind(connection_id).bind(game.as_str()).bind(&imported).execute(&mut **tx).await?;
    let guilds = sqlx::query_scalar::<_,Uuid>("select guild_id from guild_memberships where user_id=$1 and provider_role is not null and deleted_at is null union select bg.guild_id from bnet_roster_members rm join bnet_guilds bg on bg.id=rm.bnet_guild_id join characters c on c.id=rm.character_id where c.user_id=$1 and rm.active")
        .bind(connection.user_id).fetch_all(&mut **tx).await?;
    persistence::recompute_provider_memberships(tx, &guilds).await?;
    Ok(ImportResult {
        imported_count: imported.len() as i32,
        failed_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn guild_first_binding_preserves_identity_and_rejects_conflicting_owner() {
        let pool = sqlx::PgPool::connect(
            &std::env::var("BNET_TEST_DATABASE_URL").expect("isolated database URL"),
        )
        .await
        .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let user: Uuid = sqlx::query_scalar("insert into users default values returning id")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let other: Uuid = sqlx::query_scalar("insert into users default values returning id")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let c = ImportedCharacter {
            provider_id: 8_999_999_999,
            name: format!("Test {}", Uuid::new_v4()),
            slug: Uuid::new_v4().to_string(),
            surname: Some("Test".into()),
            realm: None,
            class: "mage".into(),
            race: "human".into(),
            level: Some(60),
        };
        let guild_first = upsert_character(&mut tx, ImportGame::Forever, &c, None, None)
            .await
            .unwrap();
        sqlx::query("update characters set spec='Frost',role='ranged',rank='main' where id=$1")
            .bind(guild_first)
            .execute(&mut *tx)
            .await
            .unwrap();
        let account_second = upsert_character(&mut tx, ImportGame::Forever, &c, Some(user), None)
            .await
            .unwrap();
        assert_eq!(guild_first, account_second);
        let values: (String, String, String) =
            sqlx::query_as("select spec,role,rank from characters where id=$1")
                .bind(guild_first)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(values, ("Frost".into(), "ranged".into(), "main".into()));
        // A later payload without a level keeps the stored one.
        let level_kept = upsert_character(
            &mut tx,
            ImportGame::Forever,
            &ImportedCharacter {
                level: None,
                ..c.clone()
            },
            Some(user),
            None,
        )
        .await
        .unwrap();
        let level: Option<i32> = sqlx::query_scalar("select level from characters where id=$1")
            .bind(level_kept)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(level, Some(60));
        assert_eq!(
            upsert_character(&mut tx, ImportGame::Forever, &c, Some(other), None)
                .await
                .unwrap_err()
                .code,
            "battlenet.character_owner_conflict"
        );
        tx.rollback().await.unwrap();
    }
    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn account_results_bind_discover_reconcile_and_keep_the_other_game() {
        let pool = sqlx::PgPool::connect(
            &std::env::var("BNET_TEST_DATABASE_URL").expect("isolated database URL"),
        )
        .await
        .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let user: Uuid = sqlx::query_scalar("insert into users default values returning id")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let connection = sqlx::query_as::<_, Connection>("insert into bnet_connections(user_id,provider_subject,encrypted_access_token,token_expires_at) values($1,$2,'unused',now()+interval '1 day') returning *")
            .bind(user).bind(Uuid::new_v4().to_string()).fetch_one(&mut *tx).await.unwrap();
        let forever = |id: i64| {
            parse_character(
                &json!({"id":id,"name":format!("Acc{id}"),"surname":"Test","playable_class":{"id":8},"playable_race":{"id":1}}),
                ImportGame::Forever,
            )
            .unwrap()
        };
        let anniversary = parse_character(
            &json!({"id":8_999_999_201_i64,"name":"Accann","realm":{"slug":"test"},"playable_class":{"id":8},"playable_race":{"id":1}}),
            ImportGame::ClassicAnn,
        )
        .unwrap();
        let (one, two) = (forever(8_999_999_202), forever(8_999_999_203));
        let profile = |guild: Value| Some(json!({"guild":guild,"faction":{"type":"HORDE"}}));
        let guild = json!({"id":8_999_999_301_i64,"name":"Found Guild","slug":"found-guild"});
        let roster = vec![crate::battlenet::guild_imports::RosterMember {
            character: one.clone(),
            rank: 1,
            rank_name: None,
        }];
        let fetched =
            |characters: Vec<ImportedCharacter>, profiles, rosters, failed_count| FetchedAccount {
                characters,
                profiles,
                rosters,
                failed_count,
            };
        let result = apply_account(
            &mut tx,
            &connection,
            ImportGame::ClassicAnn,
            None,
            fetched(
                vec![anniversary],
                vec![profile(Value::Null)],
                BTreeMap::new(),
                0,
            ),
        )
        .await
        .unwrap();
        assert_eq!((result.imported_count, result.failed_count), (1, 0));
        // One readable profile and one unpublished: both characters are owned, one is discovered.
        let result = apply_account(
            &mut tx,
            &connection,
            ImportGame::Forever,
            None,
            fetched(
                vec![one.clone(), two.clone()],
                vec![profile(guild.clone()), None],
                BTreeMap::from([(8_999_999_301, Some(roster))]),
                1,
            ),
        )
        .await
        .unwrap();
        assert_eq!((result.imported_count, result.failed_count), (2, 1));
        let discovered: Vec<(String, Option<i32>)> = sqlx::query_as(
            "select guild_slug,guild_rank from bnet_discoveries where connection_id=$1",
        )
        .bind(connection.id)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        assert_eq!(discovered, vec![("found-guild".to_string(), Some(1))]);
        // An unreadable profile keeps the last discovery; malformed guild metadata does too.
        for unreadable in [None, profile(json!({"id":0}))] {
            apply_account(
                &mut tx,
                &connection,
                ImportGame::Forever,
                None,
                fetched(
                    vec![one.clone(), two.clone()],
                    vec![unreadable, None],
                    BTreeMap::new(),
                    2,
                ),
            )
            .await
            .unwrap();
            let kept: i64 =
                sqlx::query_scalar("select count(*) from bnet_discoveries where connection_id=$1")
                    .bind(connection.id)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(kept, 1);
        }
        // A complete empty list for one game releases that game's characters only.
        apply_account(
            &mut tx,
            &connection,
            ImportGame::Forever,
            None,
            fetched(vec![], vec![], BTreeMap::new(), 0),
        )
        .await
        .unwrap();
        let owned: Vec<String> = sqlx::query_scalar("select c.game_version from bnet_owned_characters o join characters c on c.id=o.character_id where o.connection_id=$1 and o.active and c.user_id=$2")
            .bind(connection.id).bind(user).fetch_all(&mut *tx).await.unwrap();
        assert_eq!(owned, vec!["classicann".to_string()]);
        let retained: i64 = sqlx::query_scalar(
            "select count(*) from bnet_character_identities where provider_id=any($1)",
        )
        .bind(vec![one.provider_id, two.provider_id])
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(retained, 2, "characters themselves are kept");
        let left: i64 =
            sqlx::query_scalar("select count(*) from bnet_discoveries where connection_id=$1")
                .bind(connection.id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(left, 0);
        // Results fetched with replaced credentials are not applied.
        sqlx::query("update bnet_connections set generation=gen_random_uuid() where id=$1")
            .bind(connection.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let stale = apply_account(
            &mut tx,
            &connection,
            ImportGame::ClassicAnn,
            None,
            fetched(vec![], vec![], BTreeMap::new(), 0),
        )
        .await;
        assert_eq!(stale.unwrap_err().code, "battlenet.stale_connection");
        tx.rollback().await.unwrap();
    }
    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn lost_characters_are_released_for_their_next_verified_owner() {
        let pool = sqlx::PgPool::connect(
            &std::env::var("BNET_TEST_DATABASE_URL").expect("isolated database URL"),
        )
        .await
        .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let mut people = Vec::new();
        for _ in 0..2 {
            let user: Uuid = sqlx::query_scalar("insert into users default values returning id")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            let connection: Uuid = sqlx::query_scalar("insert into bnet_connections(user_id,provider_subject,encrypted_access_token,token_expires_at) values($1,$2,'unused',now()+interval '1 day') returning id")
                .bind(user).bind(Uuid::new_v4().to_string()).fetch_one(&mut *tx).await.unwrap();
            people.push((user, connection));
        }
        let character = |provider_id: i64| ImportedCharacter {
            provider_id,
            name: format!("Lost {provider_id}"),
            slug: format!("lost-{provider_id}"),
            surname: Some("Test".into()),
            realm: None,
            class: "mage".into(),
            race: "Human".into(),
            level: Some(60),
        };
        let game = ImportGame::Forever;
        let (sold, kept) = (character(8_999_999_101), character(8_999_999_102));
        let (seller, seller_link) = people[0];
        let (buyer, _) = people[1];
        let mut ids = Vec::new();
        for c in [&sold, &kept] {
            let id = upsert_character(&mut tx, game, c, Some(seller), None)
                .await
                .unwrap();
            sqlx::query("insert into bnet_owned_characters(connection_id,character_id,connection_generation) select id,$2,generation from bnet_connections where id=$1")
                .bind(seller_link).bind(id).execute(&mut *tx).await.unwrap();
            ids.push(id);
        }
        assert_eq!(
            try_upsert_character(&mut tx, game, &sold, Some(buyer), None)
                .await
                .unwrap(),
            None,
            "verified ownership is never taken over"
        );
        release_lost_characters(&mut tx, seller_link, seller, game, &[kept.provider_id])
            .await
            .unwrap();
        let owners: Vec<Option<Uuid>> = sqlx::query_scalar(
            "select user_id from characters where id=any($1) order by array_position($1,id)",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        assert_eq!(owners, vec![None, Some(seller)]);
        assert_eq!(
            try_upsert_character(&mut tx, game, &sold, Some(buyer), None)
                .await
                .unwrap(),
            Some(ids[0])
        );
        tx.rollback().await.unwrap();
    }
    #[test]
    fn roster_class_and_race_ids_resolve_without_names() {
        let parse = |raw| parse_character(&raw, ImportGame::Forever).unwrap();
        let roster = parse(json!({"id":1,"name":"A","surname":"B",
            "playable_class":{"key":{},"id":8},"playable_race":{"key":{},"id":95}}));
        assert_eq!(
            (roster.class.as_str(), roster.race.as_str()),
            ("mage", "High Order Skyborne")
        );
        let named = parse(json!({"id":1,"name":"A","surname":"B",
            "character_class":{"id":8,"name":"Warlock"},"race":{"id":1,"name":"Human"}}));
        assert_eq!(
            (named.class.as_str(), named.race.as_str()),
            ("warlock", "Human")
        );
        let unmapped = parse(json!({"id":1,"name":"A","surname":"B",
            "playable_class":{"id":6},"playable_race":{"id":999}}));
        assert_eq!(
            (unmapped.class.as_str(), unmapped.race.as_str()),
            ("unknown", "unknown")
        );
    }
    #[test]
    fn explicit_empty_is_complete_but_missing_arrays_are_not() {
        assert!(
            parse_account(&json!({"wow_accounts":[]}), ImportGame::ClassicAnn)
                .unwrap()
                .is_empty()
        );
        assert!(parse_account(&json!({}), ImportGame::ClassicAnn).is_err());
        assert!(parse_account(&json!({"wow_accounts":[{}]}), ImportGame::ClassicAnn).is_err());
    }
    #[test]
    fn forever_keeps_full_display_name_and_realmless_slug() {
        let c = parse_character(
            &json!({"id":1,"name":"Judgement","surname":"Judy"}),
            ImportGame::Forever,
        )
        .unwrap();
        assert_eq!(c.name, "Judgement Judy");
        assert_eq!(c.slug, "judgement-judy");
        assert_eq!(c.realm, None);
        assert_eq!(c.class, "unknown");
        assert!(parse_character(&json!({"id":1,"name":"OnlyFirst"}), ImportGame::Forever).is_err());
    }
    #[test]
    fn incomplete_or_ambiguous_account_never_reconciles_as_empty() {
        assert!(
            parse_account(
                &json!({"wow_accounts":[],"_links":{"next":{"href":"https://evil.test"}}}),
                ImportGame::Forever
            )
            .is_err()
        );
        let a = json!({"id":2,"name":"A","realm":{"slug":"test"}});
        let b = json!({"id":2,"name":"B","realm":{"slug":"test"}});
        assert!(
            parse_account(
                &json!({"wow_accounts":[{"characters":[a,b]}]}),
                ImportGame::ClassicAnn
            )
            .is_err()
        );
    }
}
