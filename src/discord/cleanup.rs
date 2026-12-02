//! Retention for Discord member data: servers nobody uses and members who left are purged after
//! 30 days, so the backend never keeps a server's member list longer than it is needed.
use std::time::Duration;

use actix_web::{rt, web};
use sqlx::PgPool;

use crate::{api::error::ApiError, state::AppState};

const INTERVAL: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Purged {
    pub servers: u64,
    pub members: u64,
    pub install_states: u64,
}

pub struct Cleanup(rt::task::JoinHandle<()>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Hold this handle for the lifetime of the server.
pub fn start(state: web::Data<AppState>) -> Cleanup {
    Cleanup(rt::spawn(async move {
        loop {
            if let Err(error) = purge(&state.db_pool).await {
                eprintln!("Discord cleanup: {}", error.code);
            }
            rt::time::sleep(INTERVAL).await;
        }
    }))
}

pub async fn purge(pool: &PgPool) -> Result<Purged, ApiError> {
    let mut tx = pool.begin().await?;
    // A deleted guild no longer uses its server: release the link, so retention starts.
    let released: Vec<String> = sqlx::query_scalar(
        r#"
        delete from guild_discord_links l
        using guilds g
        where g.id = l.guild_id
          and g.deleted_at is not null
        returning l.discord_guild_id
        "#,
    )
    .fetch_all(tx.as_mut())
    .await?;
    for discord_guild_id in &released {
        super::links::mark_unlinked_if_orphaned(&mut tx, discord_guild_id).await?;
    }

    // Members cascade with their server. A linked server is never purged, even with the bot gone:
    // the link stays visible as "bot removed" until an admin unlinks.
    let servers = sqlx::query(
        r#"
        delete from discord_servers s
        where not exists (select 1 from guild_discord_links l where l.discord_guild_id = s.discord_guild_id)
          and (
              (s.unlinked_since is not null and s.unlinked_since < now() - interval '30 days')
              or (s.unlinked_since is null and not s.bot_present and s.updated_at < now() - interval '30 days')
              or (s.unlinked_since is null and s.created_at < now() - interval '30 days')
          )
        "#,
    )
    .execute(tx.as_mut())
    .await?
    .rows_affected();

    let members = sqlx::query(
        "delete from discord_server_members where left_at < now() - interval '30 days'",
    )
    .execute(tx.as_mut())
    .await?
    .rows_affected();

    // Syncs that never sent their final chunk.
    sqlx::query("delete from discord_sync_runs where started_at < now() - interval '1 day'")
        .execute(tx.as_mut())
        .await?;

    let install_states = sqlx::query(
        "delete from discord_install_states where expires_at < now() - interval '1 day'",
    )
    .execute(tx.as_mut())
    .await?
    .rows_affected();
    tx.commit().await?;

    Ok(Purged {
        servers,
        members,
        install_states,
    })
}
