//! Persistence shared by linking, imports and the scheduled worker.
//! Credential-bearing records intentionally have neither Debug nor Serialize.
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::api::error::ApiError;

#[derive(FromRow)]
pub struct Connection {
    pub id: Uuid,
    pub user_id: Uuid,
    pub battletag: Option<String>,
    pub encrypted_access_token: String,
    pub encrypted_refresh_token: Option<String>,
    pub token_expires_at: DateTime<Utc>,
    pub generation: Uuid,
    pub reconnect_required: bool,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct SyncTarget {
    pub id: Uuid,
    pub connection_id: Option<Uuid>,
    pub bnet_guild_id: Option<Uuid>,
    pub game_version: String,
    pub state: String,
    pub next_run_at: DateTime<Utc>,
    pub last_started_at: Option<DateTime<Utc>>,
    pub last_success_at: Option<DateTime<Utc>>,
    pub last_finished_at: Option<DateTime<Utc>>,
    pub error_code: Option<String>,
    pub imported_count: i32,
    pub failed_count: i32,
    pub attempts: i32,
    #[serde(skip)]
    pub lease_token: Option<Uuid>,
}

pub async fn connection_for_user(
    pool: &PgPool,
    user_id: Uuid,
) -> Result<Option<Connection>, ApiError> {
    Ok(
        sqlx::query_as::<_, Connection>("select * from bnet_connections where user_id = $1")
            .bind(user_id)
            .fetch_optional(pool)
            .await?,
    )
}

/// Minimum time between manually requested refreshes of one target.
pub const MANUAL_REFRESH_SPACING_SECONDS: f64 = 60.0;

/// Called inside the linking/import transaction so scheduling cannot be lost after a commit.
/// Manual retries are spaced; linking is not, because it changes the credentials.
pub async fn queue_account_sync(
    tx: &mut Transaction<'_, Postgres>,
    connection_id: Uuid,
    spacing_seconds: f64,
) -> Result<(), ApiError> {
    sqlx::query("insert into bnet_sync_targets (connection_id, game_version) select $1, unnest(array['classicann','forever']) on conflict (connection_id, game_version) do update set next_run_at = now(), state = case when bnet_sync_targets.state = 'running' then 'running' else 'queued' end, updated_at = now() where bnet_sync_targets.last_started_at is null or bnet_sync_targets.last_started_at <= clock_timestamp() - make_interval(secs => $2)")
        .bind(connection_id).bind(spacing_seconds).execute(&mut **tx).await?;
    Ok(())
}

/// Candidate matching is intentionally global, not guild-scoped. Callers must reject ambiguity.
/// Records with a provider identity never match by name: names are reused in game. Realms compare
/// without punctuation because legacy records hold display names and the provider sends slugs.
pub async fn legacy_character_candidates(
    tx: &mut Transaction<'_, Postgres>,
    game: &str,
    realm: Option<&str>,
    name: &str,
) -> Result<Vec<Uuid>, ApiError> {
    Ok(sqlx::query_scalar("select c.id from characters c where not exists (select 1 from bnet_character_identities bi where bi.character_id = c.id) and deleted_at is null and game_version = $1 and lower(trim(region)) = 'eu' and regexp_replace(lower(coalesce(server, '')), '[^[:alnum:]]', '', 'g') = regexp_replace(lower(coalesce($2, '')), '[^[:alnum:]]', '', 'g') and lower(trim(name)) = lower(trim($3)) order by id for update")
        .bind(game).bind(realm).bind(name).fetch_all(&mut **tx).await?)
}

pub fn unambiguous_candidate(candidates: &[Uuid]) -> Result<Option<Uuid>, ApiError> {
    match candidates {
        [] => Ok(None),
        [id] => Ok(Some(*id)),
        _ => Err(ApiError::conflict(
            "battlenet.ambiguous_character",
            "Existing character identities are ambiguous; resolve duplicates before import.",
        )),
    }
}

/// All roles here are guild-local. Source numeric rank is retained separately on roster evidence.
pub fn role_for_source_rank(rank: i32) -> Option<&'static str> {
    match rank {
        0 | 1 => Some("admin"),
        2.. => Some("raider"),
        _ => None,
    }
}

/// Apply provider-derived membership without rewriting an independent manual grant.
/// Call only after a complete authoritative roster/account result, in its reconciliation transaction.
pub async fn set_provider_role(
    tx: &mut Transaction<'_, Postgres>,
    guild_id: Uuid,
    user_id: Uuid,
    provider_role: Option<&str>,
) -> Result<(), ApiError> {
    if !matches!(provider_role, None | Some("admin" | "raider")) {
        return Err(ApiError::bad_request(
            "battlenet.invalid_provider_role",
            "Invalid provider guild role.",
        ));
    }
    sqlx::query("update guild_memberships set provider_role = $3, role = bnet_effective_guild_role(manual_role, $3), deleted_at = case when manual_role is null and $3::text is null then now() else null end, updated_at = now() where guild_id = $1 and user_id = $2 and deleted_at is null")
        .bind(guild_id).bind(user_id).bind(provider_role).execute(&mut **tx).await?;
    if let Some(role) = provider_role {
        sqlx::query("insert into guild_memberships (guild_id,user_id,role,manual_role,provider_role) values ($1,$2,$3,null,$3) on conflict (guild_id,user_id) where deleted_at is null do update set provider_role = excluded.provider_role, role = bnet_effective_guild_role(guild_memberships.manual_role, excluded.provider_role), updated_at = now()")
            .bind(guild_id).bind(user_id).bind(role).execute(&mut **tx).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_combat_role_is_explicit() {
        let role: crate::characters::dto::CharacterRole = "unknown".parse().unwrap();
        assert_eq!(serde_json::to_value(role).unwrap(), "unknown");
    }
    #[test]
    fn ambiguity_never_selects_an_arbitrary_character() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        assert_eq!(unambiguous_candidate(&[]).unwrap(), None);
        assert_eq!(unambiguous_candidate(&[a]).unwrap(), Some(a));
        assert_eq!(
            unambiguous_candidate(&[a, b]).unwrap_err().code,
            "battlenet.ambiguous_character"
        );
    }
    #[test]
    fn source_rank_is_guild_local_and_negative_values_are_invalid() {
        assert_eq!(role_for_source_rank(0), Some("admin"));
        assert_eq!(role_for_source_rank(1), Some("admin"));
        assert_eq!(role_for_source_rank(2), Some("raider"));
        assert_eq!(role_for_source_rank(-1), None);
    }
    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL database via BNET_TEST_DATABASE_URL"]
    async fn migrations_and_membership_provenance_preserve_manual_grants() {
        let url = std::env::var("BNET_TEST_DATABASE_URL").expect("isolated test database URL");
        let pool = PgPool::connect(&url).await.unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let user: Uuid = sqlx::query_scalar("insert into users default values returning id")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let guild: Uuid = sqlx::query_scalar("insert into guilds(name,realm,region,faction) values ('Test','test','eu','alliance') returning id").fetch_one(&mut *tx).await.unwrap();
        sqlx::query("insert into guild_memberships(guild_id,user_id,role) values($1,$2,'officer')")
            .bind(guild)
            .bind(user)
            .execute(&mut *tx)
            .await
            .unwrap();
        set_provider_role(&mut tx, guild, user, Some("admin"))
            .await
            .unwrap();
        set_provider_role(&mut tx, guild, user, None).await.unwrap();
        let role: String = sqlx::query_scalar("select role from guild_memberships where guild_id=$1 and user_id=$2 and deleted_at is null").bind(guild).bind(user).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(role, "officer");
        let name = Uuid::new_v4().to_string();
        let legacy: Uuid = sqlx::query_scalar("insert into characters(guild_id,game_version,name,region,server,class,race,spec,role,rank) values($1,'classicann',$2,'eu','Dragon''s Call','mage','Human','Frost','ranged','main') returning id")
            .bind(guild).bind(&name).fetch_one(&mut *tx).await.unwrap();
        for (realm, expected) in [("dragons-call", vec![legacy]), ("other", vec![])] {
            assert_eq!(
                legacy_character_candidates(&mut tx, "classicann", Some(realm), &name)
                    .await
                    .unwrap(),
                expected
            );
        }
        tx.rollback().await.unwrap();
    }
}

/// A worker's lease must guard data writes, not merely its final job-status update.
#[derive(Clone, Copy)]
pub struct SyncGuard {
    pub target_id: Uuid,
    pub lease_token: Uuid,
}

impl SyncGuard {
    pub async fn check(&self, tx: &mut Transaction<'_, Postgres>) -> Result<(), ApiError> {
        let valid = sqlx::query_scalar::<_, Uuid>("select id from bnet_sync_targets where id=$1 and lease_token=$2 and state='running' and lease_expires_at>clock_timestamp() for update")
            .bind(self.target_id).bind(self.lease_token).fetch_optional(&mut **tx).await?;
        if valid.is_none() {
            return Err(ApiError::conflict(
                "battlenet.lease_lost",
                "Synchronization lease expired; a current worker will retry.",
            ));
        }
        Ok(())
    }
}

/// Reconcile only the guilds covered by a complete authoritative change. Ownership evidence outlives
/// its credentials so that access survives renewal, but without current credentials it can no longer
/// be rechecked: it may then lower or remove provider access, never grant or raise it.
pub async fn recompute_provider_memberships(
    tx: &mut Transaction<'_, Postgres>,
    guild_ids: &[Uuid],
) -> Result<(), ApiError> {
    let mut ordered = guild_ids.to_vec();
    ordered.sort();
    ordered.dedup();
    for guild_id in &ordered {
        let rows = sqlx::query_as::<_, (Uuid, i32, bool)>(
            "select bc.user_id, min(rm.guild_rank), bool_or(not bc.reconnect_required and bc.token_expires_at > clock_timestamp()) from bnet_roster_members rm join bnet_guilds bg on bg.id=rm.bnet_guild_id join bnet_owned_characters oc on oc.character_id=rm.character_id and oc.active join bnet_connections bc on bc.id=oc.connection_id join characters c on c.id=rm.character_id and c.user_id=bc.user_id and c.deleted_at is null join guilds g on g.id=bg.guild_id and g.deleted_at is null where bg.guild_id=$1 and rm.active group by bc.user_id"
        ).bind(guild_id).fetch_all(&mut **tx).await?;
        let old_users = sqlx::query_as::<_, (Uuid, String)>("select user_id, provider_role from guild_memberships where guild_id=$1 and provider_role is not null and deleted_at is null for update")
            .bind(guild_id).fetch_all(&mut **tx).await?;
        for (user_id, _) in &old_users {
            if !rows.iter().any(|(id, _, _)| id == user_id) {
                set_provider_role(tx, *guild_id, *user_id, None).await?;
            }
        }
        for (user_id, rank, verified) in rows {
            let current = old_users
                .iter()
                .find(|(id, _)| *id == user_id)
                .map(|(_, role)| role.as_str());
            let role = match role_for_source_rank(rank) {
                role if verified => role,
                Some("admin") => current,
                role => current.and(role),
            };
            set_provider_role(tx, *guild_id, user_id, role).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod membership_sync_tests {
    use super::*;

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn highest_verified_rank_tracks_demotion_departure_and_preserves_manual_grants() {
        let pool = PgPool::connect(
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
        let connection:Uuid=sqlx::query_scalar("insert into bnet_connections(user_id,provider_subject,encrypted_access_token,token_expires_at) values($1,$2,'not-used',now()+interval '1 day') returning id").bind(user).bind(Uuid::new_v4().to_string()).fetch_one(&mut *tx).await.unwrap();
        let guild:Uuid=sqlx::query_scalar("insert into guilds(name,realm,region,faction) values('Rank test','test','eu','alliance') returning id").fetch_one(&mut *tx).await.unwrap();
        let association:Uuid=sqlx::query_scalar("insert into bnet_guilds(guild_id,region,game_version,provider_id,slug,name) values($1,'eu','forever',123,'rank-test','Rank test') returning id").bind(guild).fetch_one(&mut *tx).await.unwrap();
        for (name, rank) in [("Test One", 1), ("Test Two", 4)] {
            let character:Uuid=sqlx::query_scalar("insert into characters(user_id,guild_id,game_version,name,region,server,class,race,spec,role,rank) values($1,$2,'forever',$3,'eu',null,'mage','human','unknown','unknown','main') returning id").bind(user).bind(guild).bind(name).fetch_one(&mut *tx).await.unwrap();
            sqlx::query("insert into bnet_owned_characters(connection_id,character_id,connection_generation) select $1,$2,generation from bnet_connections where id=$1").bind(connection).bind(character).execute(&mut *tx).await.unwrap();
            sqlx::query("insert into bnet_roster_members(bnet_guild_id,character_id,guild_rank) values($1,$2,$3)").bind(association).bind(character).bind(rank).execute(&mut *tx).await.unwrap();
        }
        recompute_provider_memberships(&mut tx, &[guild])
            .await
            .unwrap();
        let role:String=sqlx::query_scalar("select role from guild_memberships where guild_id=$1 and user_id=$2 and deleted_at is null").bind(guild).bind(user).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(role, "admin");
        sqlx::query("update bnet_roster_members set guild_rank=4 where bnet_guild_id=$1")
            .bind(association)
            .execute(&mut *tx)
            .await
            .unwrap();
        recompute_provider_memberships(&mut tx, &[guild])
            .await
            .unwrap();
        let role:String=sqlx::query_scalar("select role from guild_memberships where guild_id=$1 and user_id=$2 and deleted_at is null").bind(guild).bind(user).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(role, "raider");
        // Expired credentials cannot raise access, however the in-game rank changes.
        sqlx::query(
            "update bnet_connections set token_expires_at=now()-interval '1 day' where id=$1",
        )
        .bind(connection)
        .execute(&mut *tx)
        .await
        .unwrap();
        for (rank, expected) in [(0, "raider"), (7, "raider")] {
            sqlx::query("update bnet_roster_members set guild_rank=$2 where bnet_guild_id=$1")
                .bind(association)
                .bind(rank)
                .execute(&mut *tx)
                .await
                .unwrap();
            recompute_provider_memberships(&mut tx, &[guild])
                .await
                .unwrap();
            let role: String = sqlx::query_scalar("select role from guild_memberships where guild_id=$1 and user_id=$2 and deleted_at is null").bind(guild).bind(user).fetch_one(&mut *tx).await.unwrap();
            assert_eq!(role, expected);
        }
        // They still lower it, and restored credentials raise it again.
        for (expired, rank, expected) in [(false, 0, "admin"), (true, 3, "raider")] {
            sqlx::query("update bnet_connections set token_expires_at=case when $2 then now()-interval '1 day' else now()+interval '1 day' end where id=$1")
                .bind(connection)
                .bind(expired)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("update bnet_roster_members set guild_rank=$2 where bnet_guild_id=$1")
                .bind(association)
                .bind(rank)
                .execute(&mut *tx)
                .await
                .unwrap();
            recompute_provider_memberships(&mut tx, &[guild])
                .await
                .unwrap();
            let role: String = sqlx::query_scalar("select role from guild_memberships where guild_id=$1 and user_id=$2 and deleted_at is null").bind(guild).bind(user).fetch_one(&mut *tx).await.unwrap();
            assert_eq!(role, expected);
        }
        sqlx::query(
            "update guild_memberships set manual_role='officer' where guild_id=$1 and user_id=$2",
        )
        .bind(guild)
        .bind(user)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("update bnet_owned_characters set active=false where connection_id=$1")
            .bind(connection)
            .execute(&mut *tx)
            .await
            .unwrap();
        recompute_provider_memberships(&mut tx, &[guild])
            .await
            .unwrap();
        let role:(String,Option<String>)=sqlx::query_as("select role,provider_role from guild_memberships where guild_id=$1 and user_id=$2 and deleted_at is null").bind(guild).bind(user).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(role, ("officer".into(), None));
        tx.rollback().await.unwrap();
    }
}
