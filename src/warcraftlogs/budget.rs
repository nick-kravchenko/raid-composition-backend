//! Keeps the app inside Warcraft Logs' request quota.
//!
//! Every call to Warcraft Logs first takes one from an hourly allowance kept in Valkey, so the
//! count holds across restarts. A 429 from Warcraft Logs pauses all calls for a while. If Valkey
//! cannot be reached, calls stop instead of going out uncounted.

use chrono::{Timelike, Utc};

use crate::{api::error::ApiError, state::AppState};

const CALLS_KEY: &str = "wcl:calls";
const PAUSE_KEY: &str = "wcl:paused";
/// How long calls stop after Warcraft Logs says the quota is spent.
pub const PAUSE_SECONDS: u64 = 15 * 60;

/// Takes one call from this hour's allowance, or refuses when it is spent or calls are paused.
pub async fn take_call(state: &AppState) -> Result<(), ApiError> {
    let mut connection = state
        .redis_client
        .get_multiplexed_async_connection()
        .await
        .map_err(|error| unavailable("valkey", &error))?;
    let paused: bool = redis::cmd("EXISTS")
        .arg(PAUSE_KEY)
        .query_async(&mut connection)
        .await
        .map_err(|error| unavailable("valkey", &error))?;
    if paused {
        return Err(busy());
    }

    let now = Utc::now();
    let key = format!("{CALLS_KEY}:{}", now.format("%Y%m%d%H"));
    let (count, _): (u64, bool) = redis::pipe()
        .atomic()
        .cmd("INCR")
        .arg(&key)
        .cmd("EXPIRE")
        .arg(&key)
        .arg(2 * 3600)
        .query_async(&mut connection)
        .await
        .map_err(|error| unavailable("valkey", &error))?;
    if count > state.config.warcraftlogs.max_calls_per_hour {
        eprintln!(
            "warcraft logs: hourly allowance of {} calls spent, {} minutes until it renews",
            state.config.warcraftlogs.max_calls_per_hour,
            60 - now.minute()
        );
        return Err(busy());
    }
    Ok(())
}

/// Stops all calls for a while after Warcraft Logs reports the quota spent.
pub async fn pause(state: &AppState) {
    let result: redis::RedisResult<()> = async {
        let mut connection = state
            .redis_client
            .get_multiplexed_async_connection()
            .await?;
        redis::cmd("SET")
            .arg(PAUSE_KEY)
            .arg(1)
            .arg("EX")
            .arg(PAUSE_SECONDS)
            .query_async(&mut connection)
            .await
    }
    .await;
    match result {
        Ok(()) => eprintln!("warcraft logs: quota spent, calls paused for {PAUSE_SECONDS} seconds"),
        Err(error) => eprintln!("warcraft logs: could not pause calls: {error}"),
    }
}

pub fn busy() -> ApiError {
    ApiError::new(
        actix_web::http::StatusCode::SERVICE_UNAVAILABLE,
        "warcraftlogs.busy",
        "Warcraft Logs refreshes are paused for now. Try again later.",
    )
}

fn unavailable(what: &str, error: &dyn std::fmt::Display) -> ApiError {
    eprintln!("warcraft logs budget: {what} unavailable: {error}");
    busy()
}
