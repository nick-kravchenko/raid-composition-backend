//! Durable target scheduler. Database leases fence writes across processes and survive restarts.
use std::time::Duration;

use actix_web::{rt, web};
use chrono::{Duration as ChronoDuration, Utc};
use sqlx::{Connection as _, PgPool};
use uuid::Uuid;

use super::{
    client::{BattleNetClient, BattleNetError},
    guild_imports,
    imports::{self, ImportResult},
    persistence::{Connection, SyncGuard, SyncTarget},
    service::battlenet_bad_gateway,
};
use crate::{api::error::ApiError, auth::crypto, state::AppState};

const LEASE_SECONDS: f64 = 90.0;

pub struct Workers(Vec<rt::task::JoinHandle<()>>);
impl Drop for Workers {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

/// Hold this handle for the lifetime of the server; dropping it stops claiming work.
pub fn start(state: web::Data<AppState>) -> Workers {
    let workers = (0..state.config.battlenet.sync_concurrency)
        .map(|_| {
            let state = state.clone();
            rt::spawn(async move {
                loop {
                    match claim(&state.db_pool).await {
                        Ok(Some(target)) => {
                            if let Err(error) = execute(&state, &target).await {
                                eprintln!("Battle.net worker: {}", error.code);
                            }
                        }
                        Ok(None) => {
                            rt::time::sleep(Duration::from_secs(
                                state.config.battlenet.sync_poll_seconds,
                            ))
                            .await
                        }
                        Err(error) => {
                            eprintln!("Battle.net scheduler: {}", error.code);
                            rt::time::sleep(Duration::from_secs(
                                state.config.battlenet.sync_poll_seconds,
                            ))
                            .await;
                        }
                    }
                }
            })
        })
        .collect();
    Workers(workers)
}

pub async fn claim(pool: &PgPool) -> Result<Option<SyncTarget>, ApiError> {
    let lease = Uuid::new_v4();
    Ok(sqlx::query_as::<_,SyncTarget>("with due as (select id from bnet_sync_targets d where state<>'reconnect_required' and not exists (select 1 from bnet_guilds bg join guilds g on g.id=bg.guild_id where bg.id=d.bnet_guild_id and g.deleted_at is not null) and ((state<>'running' and next_run_at<=clock_timestamp()) or (state='running' and lease_expires_at<=clock_timestamp())) order by next_run_at,id for update skip locked limit 1) update bnet_sync_targets t set state='running',lease_token=$1,lease_expires_at=clock_timestamp()+make_interval(secs=>$2),last_started_at=clock_timestamp(),attempts=attempts+1,error_code=null,updated_at=clock_timestamp() from due where t.id=due.id returning t.*")
        .bind(lease).bind(LEASE_SECONDS).fetch_optional(pool).await?)
}

async fn execute(state: &web::Data<AppState>, target: &SyncTarget) -> Result<(), ApiError> {
    let guard = SyncGuard {
        target_id: target.id,
        lease_token: target.lease_token.ok_or_else(ApiError::internal)?,
    };
    let heartbeat_pool = state.db_pool.clone();
    let heartbeat = rt::spawn(async move {
        loop {
            rt::time::sleep(Duration::from_secs(20)).await;
            let updated=sqlx::query("update bnet_sync_targets set lease_expires_at=clock_timestamp()+make_interval(secs=>$3) where id=$1 and lease_token=$2 and state='running' and lease_expires_at>clock_timestamp()")
                .bind(guard.target_id).bind(guard.lease_token).bind(LEASE_SECONDS).execute(&heartbeat_pool).await;
            if !matches!(updated,Ok(ref row) if row.rows_affected()==1) {
                break;
            }
        }
    });
    // Heartbeat must be aborted if this worker future is cancelled during graceful shutdown.
    struct AbortOnDrop(rt::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _heartbeat = AbortOnDrop(heartbeat);
    let mut generation = if let Some(id) = target.connection_id {
        sqlx::query_scalar::<_, Uuid>("select generation from bnet_connections where id=$1")
            .bind(id)
            .fetch_optional(&state.db_pool)
            .await?
    } else {
        None
    };
    let result = if let Some(id) = target.connection_id {
        match ensure_credentials(state, id).await {
            Ok(current_generation) => {
                generation = Some(current_generation);
                match guild_imports::game(&target.game_version) {
                    Ok(game) => imports::import_account(state, id, game, Some(&guard)).await,
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    } else if let Some(id) = target.bnet_guild_id {
        guild_imports::import_guild(state, id, Some(&guard)).await
    } else {
        Err(ApiError::internal())
    };
    complete(state, target, &guard, generation, result).await
}

fn retry_seconds(attempts: i32, retry_after_seconds: Option<u64>) -> u64 {
    let backoff = 30_u64
        .saturating_mul(1_u64 << attempts.saturating_sub(1).clamp(0, 7))
        .min(3600);
    retry_after_seconds
        .unwrap_or(0)
        .max(backoff)
        .min(31_536_000)
}

async fn complete(
    state: &AppState,
    target: &SyncTarget,
    guard: &SyncGuard,
    generation: Option<Uuid>,
    result: Result<ImportResult, ApiError>,
) -> Result<(), ApiError> {
    let (status, imported, failed, error, delay) = match &result {
        Ok(result) if result.failed_count == 0 => (
            "succeeded",
            result.imported_count,
            0,
            None,
            state.config.battlenet.sync_interval_seconds,
        ),
        Ok(result) => (
            "partial",
            result.imported_count,
            result.failed_count,
            Some("battlenet.partial_import"),
            retry_seconds(target.attempts, None),
        ),
        Err(error) if error.code == "battlenet.reconnect_required" => (
            "reconnect_required",
            0,
            1,
            Some(error.code),
            state.config.battlenet.sync_interval_seconds,
        ),
        Err(error) => (
            "failed",
            0,
            1,
            Some(error.code),
            retry_seconds(
                target.attempts,
                error
                    .details
                    .get("retry_after_seconds")
                    .and_then(|v| v.as_u64()),
            ),
        ),
    };
    let mut tx = state.db_pool.begin().await?;
    // Match linking/account import lock order: connection, then sync target.
    if let Some(connection_id) = target.connection_id {
        let current = sqlx::query_scalar::<_, Uuid>(
            "select generation from bnet_connections where id=$1 for update",
        )
        .bind(connection_id)
        .fetch_optional(&mut *tx)
        .await?;
        if status == "reconnect_required" && current == generation {
            sqlx::query("update bnet_connections set reconnect_required=true,updated_at=now() where id=$1 and generation=$2")
                .bind(connection_id).bind(generation).execute(&mut *tx).await?;
        }
        // A newer reconnect must retain its queued work instead of becoming terminal from this run.
        if current != generation {
            sqlx::query("update bnet_sync_targets set state='queued',lease_token=null,lease_expires_at=null,next_run_at=clock_timestamp(),updated_at=clock_timestamp() where id=$1 and lease_token=$2")
                .bind(guard.target_id).bind(guard.lease_token).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(());
        }
    }
    let updated=sqlx::query("update bnet_sync_targets set state=$3,lease_token=null,lease_expires_at=null,last_finished_at=clock_timestamp(),last_success_at=case when $3='succeeded' then clock_timestamp() else last_success_at end,next_run_at=clock_timestamp()+make_interval(secs=>$4),imported_count=$5,failed_count=$6,error_code=$7,attempts=case when $3='succeeded' then 0 else attempts end,updated_at=clock_timestamp() where id=$1 and lease_token=$2 and state='running'")
        .bind(guard.target_id).bind(guard.lease_token).bind(status).bind(delay as f64).bind(imported).bind(failed).bind(error).execute(&mut *tx).await?;
    if updated.rows_affected() != 1 {
        tx.rollback().await?;
        return Ok(());
    }
    tx.commit().await?;
    Ok(())
}

/// Serialize rotating refresh grants without keeping a database transaction open over HTTP.
pub(crate) async fn ensure_credentials(
    state: &AppState,
    connection_id: Uuid,
) -> Result<Uuid, ApiError> {
    let connection = sqlx::query_as::<_, Connection>("select * from bnet_connections where id=$1")
        .bind(connection_id)
        .fetch_one(&state.db_pool)
        .await?;
    if !connection.reconnect_required
        && connection.token_expires_at > Utc::now() + ChronoDuration::seconds(30)
    {
        return Ok(connection.generation);
    }
    if connection.reconnect_required || connection.encrypted_refresh_token.is_none() {
        return Err(reconnect());
    }
    let mut lock = state.db_pool.acquire().await?.detach();
    let obtained: bool = sqlx::query_scalar("select pg_try_advisory_lock(hashtextextended($1,0))")
        .bind(format!("bnet-refresh:{connection_id}"))
        .fetch_one(&mut lock)
        .await?;
    if !obtained {
        lock.close().await?;
        return Err(ApiError::conflict(
            "battlenet.refresh_in_progress",
            "Credential refresh is already in progress; retry.",
        ));
    }
    // Re-read after acquiring the session lock: another target may already have rotated credentials.
    let current = sqlx::query_as::<_, Connection>("select * from bnet_connections where id=$1")
        .bind(connection_id)
        .fetch_one(&state.db_pool)
        .await?;
    let result = if !current.reconnect_required
        && current.token_expires_at > Utc::now() + ChronoDuration::seconds(30)
    {
        Ok(current.generation)
    } else if current.reconnect_required {
        Err(reconnect())
    } else {
        renew(state, &current).await
    };
    // Session advisory lock cannot accidentally leak back into the pool.
    lock.close().await?;
    result
}

async fn renew(state: &AppState, connection: &Connection) -> Result<Uuid, ApiError> {
    let key = &state.config.security.discord_token_encryption_key;
    let refresh = crypto::decrypt_token(
        key,
        connection
            .encrypted_refresh_token
            .as_deref()
            .ok_or_else(reconnect)?,
    )?;
    let client = BattleNetClient::new(&state.http_client, &state.config.battlenet);
    let tokens = client
        .refresh_grant(&refresh)
        .await
        .map_err(|error| match error {
            BattleNetError::HttpStatus {
                status:
                    reqwest::StatusCode::BAD_REQUEST
                    | reqwest::StatusCode::UNAUTHORIZED
                    | reqwest::StatusCode::FORBIDDEN,
                ..
            } => reconnect(),
            other => battlenet_bad_gateway(other),
        })?;
    if tokens.access_token.is_empty() || tokens.expires_in <= 0 || tokens.expires_in > 31_536_000 {
        return Err(reconnect());
    }
    if !tokens.scope.is_empty()
        && !tokens
            .scope
            .split_whitespace()
            .any(|scope| scope == "wow.profile")
    {
        return Err(reconnect());
    }
    let encrypted = crypto::encrypt_token(key, &tokens.access_token)?;
    let refresh = tokens
        .refresh_token
        .as_deref()
        .map(|token| crypto::encrypt_token(key, token))
        .transpose()?;
    let updated=sqlx::query_scalar::<_,Uuid>("update bnet_connections set encrypted_access_token=$3,encrypted_refresh_token=coalesce($4,encrypted_refresh_token),token_expires_at=$5,generation=gen_random_uuid(),reconnect_required=false,updated_at=now() where id=$1 and generation=$2 returning generation")
        .bind(connection.id).bind(connection.generation).bind(encrypted).bind(refresh).bind(Utc::now()+ChronoDuration::seconds(tokens.expires_in)).fetch_optional(&state.db_pool).await?;
    if updated.is_none() {
        return Err(ApiError::conflict(
            "battlenet.stale_connection",
            "Battle.net credentials changed during renewal; retry.",
        ));
    }
    updated.ok_or_else(ApiError::internal)
}
fn reconnect() -> ApiError {
    ApiError::conflict(
        "battlenet.reconnect_required",
        "Reconnect Battle.net to authorize character imports.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exponential_backoff_is_bounded_and_honors_provider_delay() {
        assert_eq!(retry_seconds(1, None), 30);
        assert_eq!(retry_seconds(2, None), 60);
        assert_eq!(retry_seconds(i32::MAX, None), 3600);
        assert_eq!(retry_seconds(1, Some(7200)), 7200);
    }
    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn leases_exclude_overlap_recover_expiry_and_fence_old_worker() {
        let pool = PgPool::connect(
            &std::env::var("BNET_TEST_DATABASE_URL").expect("isolated database URL"),
        )
        .await
        .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        // Database must be isolated: this test deliberately exercises the real due-work queue.
        let user: Uuid = sqlx::query_scalar("insert into users default values returning id")
            .fetch_one(&pool)
            .await
            .unwrap();
        let connection:Uuid=sqlx::query_scalar("insert into bnet_connections(user_id,provider_subject,encrypted_access_token,token_expires_at) values($1,$2,'test',now()+interval '1 day') returning id").bind(user).bind(Uuid::new_v4().to_string()).fetch_one(&pool).await.unwrap();
        let target:Uuid=sqlx::query_scalar("insert into bnet_sync_targets(connection_id,game_version) values($1,'forever') returning id").bind(connection).fetch_one(&pool).await.unwrap();
        let first = claim(&pool).await.unwrap().unwrap();
        assert_eq!(first.id, target);
        assert!(claim(&pool).await.unwrap().is_none());
        sqlx::query("update bnet_sync_targets set lease_expires_at=clock_timestamp()-interval '1 second' where id=$1").bind(target).execute(&pool).await.unwrap();
        let second = claim(&pool).await.unwrap().unwrap();
        assert_ne!(first.lease_token, second.lease_token);
        let old = SyncGuard {
            target_id: target,
            lease_token: first.lease_token.unwrap(),
        };
        let mut tx = pool.begin().await.unwrap();
        assert!(old.check(&mut tx).await.is_err());
        tx.rollback().await.unwrap();
        sqlx::query("delete from bnet_sync_targets where id=$1")
            .bind(target)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("delete from bnet_connections where id=$1")
            .bind(connection)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("delete from users where id=$1")
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
    }
}
