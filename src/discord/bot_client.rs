//! Backend → bot calls. Best effort: the bot also syncs on its own, so failures are only logged.
use std::time::Duration;

use crate::state::AppState;

const TIMEOUT: Duration = Duration::from_secs(3);

/// Errors are logged here; callers decide whether the user needs to know.
pub async fn request_resync(state: &AppState, discord_guild_id: &str) -> Result<(), ()> {
    let url = format!(
        "{}/internal/v1/servers/{}/resync",
        state.config.internal.discord_bot_url.trim_end_matches('/'),
        discord_guild_id
    );
    let token = String::from_utf8_lossy(&state.config.internal.api_token);
    match state
        .http_client
        .post(url)
        .bearer_auth(token)
        .timeout(TIMEOUT)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => Ok(()),
        Ok(response) => {
            eprintln!("discord bot resync returned {}", response.status());
            Err(())
        }
        Err(error) => {
            eprintln!("discord bot resync request failed: {error}");
            Err(())
        }
    }
}
