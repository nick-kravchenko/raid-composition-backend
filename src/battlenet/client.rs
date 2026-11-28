use std::{
    error::Error,
    fmt,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::Value;

use crate::{config::BattleNetConfig, config::percent_encode_url_component};

#[derive(Debug)]
pub enum BattleNetError {
    HttpStatus { status: StatusCode },
    Http(reqwest::Error),
    InvalidResponse(serde_json::Error),
    Unsupported(&'static str),
    RateLimited { retry_after_seconds: u64 },
}

impl fmt::Display for BattleNetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited {
                retry_after_seconds,
            } => write!(
                formatter,
                "Battle.net rate limited; retry after {retry_after_seconds} seconds"
            ),
            Self::HttpStatus { status } => {
                write!(formatter, "Battle.net HTTP {status}")
            }
            Self::Unsupported(reason) => {
                write!(formatter, "Battle.net unsupported request: {reason}")
            }
            Self::Http(error) => write!(formatter, "Battle.net HTTP client error: {error}"),
            Self::InvalidResponse(error) => {
                write!(formatter, "Battle.net response was invalid: {error}")
            }
        }
    }
}

impl Error for BattleNetError {}

impl From<reqwest::Error> for BattleNetError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

impl From<serde_json::Error> for BattleNetError {
    fn from(error: serde_json::Error) -> Self {
        Self::InvalidResponse(error)
    }
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: u64,
}

struct CachedToken {
    key: (String, String),
    token: String,
    expires_at: Instant,
}

/// Application tokens live for a day. Reusing one for at most an hour keeps refreshes from spending
/// the request quota on tokens.
static APPLICATION_TOKEN: Mutex<Option<CachedToken>> = Mutex::new(None);
const APPLICATION_TOKEN_MAX_AGE: u64 = 3600;
const APPLICATION_TOKEN_MARGIN: u64 = 60;

pub struct BattleNetClient<'a> {
    http_client: &'a Client,
    config: &'a BattleNetConfig,
}

impl<'a> BattleNetClient<'a> {
    pub fn new(http_client: &'a Client, config: &'a BattleNetConfig) -> Self {
        Self {
            http_client,
            config,
        }
    }

    pub fn authorization_url(&self, state: &str) -> String {
        format!(
            "https://oauth.battle.net/authorize?client_id={}&redirect_uri={}&response_type=code&scope=openid%20wow.profile&state={}",
            percent_encode_url_component(&self.config.client_id),
            percent_encode_url_component(&self.config.redirect_url),
            percent_encode_url_component(state)
        )
    }

    pub async fn exchange_code(
        &self,
        code: &str,
    ) -> Result<super::dto::BattleNetOAuthTokens, BattleNetError> {
        let response = self
            .http_client
            .post("https://oauth.battle.net/token")
            .basic_auth(&self.config.client_id, Some(&self.config.client_secret))
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &self.config.redirect_url),
            ])
            .send()
            .await?;
        self.checked_json(response).await
    }

    pub async fn refresh_grant(
        &self,
        refresh_token: &str,
    ) -> Result<super::dto::BattleNetOAuthTokens, BattleNetError> {
        let response = self
            .http_client
            .post("https://oauth.battle.net/token")
            .basic_auth(&self.config.client_id, Some(&self.config.client_secret))
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
            ])
            .send()
            .await?;
        self.checked_json(response).await
    }

    pub async fn user_identity(
        &self,
        token: &str,
    ) -> Result<super::dto::BattleNetIdentity, BattleNetError> {
        let response = self
            .http_client
            .get("https://oauth.battle.net/userinfo")
            .bearer_auth(token)
            .send()
            .await?;
        self.checked_json(response).await
    }

    async fn checked_json<T: serde::de::DeserializeOwned>(
        &self,
        response: reqwest::Response,
    ) -> Result<T, BattleNetError> {
        if !response.status().is_success() {
            return Err(response_error(&response));
        }
        Ok(response.json().await?)
    }

    /// Missing account/roster resources are errors, never successful empty imports.
    pub async fn account_characters(
        &self,
        token: &str,
        game: super::dto::ImportGame,
    ) -> Result<Value, BattleNetError> {
        let url = format!(
            "https://eu.api.blizzard.com/profile/user/wow?namespace={}&locale=en_GB",
            profile_namespace("eu", game.as_str())
        );
        let response = self.http_client.get(url).bearer_auth(token).send().await?;
        self.checked_json(response).await
    }

    pub async fn guild_roster(
        &self,
        token: &str,
        game: super::dto::ImportGame,
        realm: Option<&str>,
        slug: &str,
    ) -> Result<Value, BattleNetError> {
        let url = build_guild_url(game, realm, slug, true)?;
        let response = self.http_client.get(url).bearer_auth(token).send().await?;
        self.checked_json(response).await
    }

    pub async fn guild(
        &self,
        token: &str,
        game: super::dto::ImportGame,
        realm: Option<&str>,
        slug: &str,
    ) -> Result<Value, BattleNetError> {
        let url = build_guild_url(game, realm, slug, false)?;
        let response = self.http_client.get(url).bearer_auth(token).send().await?;
        self.checked_json(response).await
    }

    pub async fn character_for_game(
        &self,
        token: &str,
        region: &str,
        game: &str,
        realm: &str,
        name: &str,
    ) -> Result<Option<Value>, BattleNetError> {
        self.get_json_or_none(token, &build_character_url(region, game, realm, name))
            .await
    }

    pub async fn specializations(
        &self,
        token: &str,
        game: super::dto::ImportGame,
        realm: Option<&str>,
        slug: &str,
    ) -> Result<Option<Value>, BattleNetError> {
        self.get_json_or_none(
            token,
            &build_specializations_url(game, realm.unwrap_or(""), slug),
        )
        .await
    }

    pub async fn character_media_for_game(
        &self,
        token: &str,
        region: &str,
        game: &str,
        realm: &str,
        name: &str,
    ) -> Result<Option<Value>, BattleNetError> {
        self.get_json_or_none(token, &build_character_media_url(region, game, realm, name))
            .await
    }

    pub async fn character_equipment_for_game(
        &self,
        token: &str,
        region: &str,
        game: &str,
        realm: &str,
        name: &str,
    ) -> Result<Option<Value>, BattleNetError> {
        self.get_json_or_none(
            token,
            &build_character_equipment_url(region, game, realm, name),
        )
        .await
    }

    pub async fn access_token(&self, region: &str) -> Result<String, BattleNetError> {
        let key = (
            region.trim().to_ascii_lowercase(),
            self.config.client_id.clone(),
        );
        if let Some(cached) = APPLICATION_TOKEN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|cached| cached.key == key && cached.expires_at > Instant::now())
        {
            return Ok(cached.token.clone());
        }
        let response = self
            .http_client
            .post(build_oauth_token_url(region))
            .header(
                reqwest::header::AUTHORIZATION,
                build_battlenet_basic_auth_value(
                    &self.config.client_id,
                    &self.config.client_secret,
                ),
            )
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body("grant_type=client_credentials")
            .send()
            .await?;

        if !response.status().is_success() {
            return Err(response_error(&response));
        }

        let token = response.json::<TokenResponse>().await?;
        let lifetime = token
            .expires_in
            .saturating_sub(APPLICATION_TOKEN_MARGIN)
            .min(APPLICATION_TOKEN_MAX_AGE);
        *APPLICATION_TOKEN
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(CachedToken {
            key,
            token: token.access_token.clone(),
            expires_at: Instant::now() + Duration::from_secs(lifetime),
        });
        Ok(token.access_token)
    }

    async fn get_json_or_none(
        &self,
        token: &str,
        url: &str,
    ) -> Result<Option<Value>, BattleNetError> {
        let response = self.http_client.get(url).bearer_auth(token).send().await?;

        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }

        if !response.status().is_success() {
            return Err(response_error(&response));
        }

        Ok(Some(response.json::<Value>().await?))
    }
}

pub fn build_oauth_token_url(region: &str) -> String {
    format!(
        "https://{}.battle.net/oauth/token",
        region.trim().to_ascii_lowercase()
    )
}

pub fn build_battlenet_basic_auth_value(client_id: &str, client_secret: &str) -> String {
    let credentials = general_purpose::STANDARD.encode(format!("{client_id}:{client_secret}"));
    format!("Basic {credentials}")
}

pub fn profile_namespace(region: &str, game_version: &str) -> String {
    let region = region.trim().to_ascii_lowercase();
    match game_version {
        "retail" => format!("profile-{region}"),
        "classic1x" => format!("profile-classic1x-{region}"),
        "forever" => format!("profile-forever-{region}"),
        _ => format!("profile-classicann-{region}"),
    }
}

pub fn build_character_url(
    region: &str,
    game_version: &str,
    realm_slug: &str,
    character_name: &str,
) -> String {
    let region = region.trim().to_ascii_lowercase();
    let namespace = profile_namespace(&region, game_version);
    let realm = percent_encode_url_component(&realm_slug.trim().to_ascii_lowercase());
    let name = percent_encode_url_component(&character_name.trim().to_lowercase());

    let path = if game_version == "forever" {
        name
    } else {
        format!("{realm}/{name}")
    };
    format!(
        "https://{region}.api.blizzard.com/profile/wow/character/{path}?namespace={namespace}&locale=en_GB"
    )
}

pub fn build_character_media_url(
    region: &str,
    game_version: &str,
    realm_slug: &str,
    character_name: &str,
) -> String {
    let region = region.trim().to_ascii_lowercase();
    let namespace = profile_namespace(&region, game_version);
    let realm = percent_encode_url_component(&realm_slug.trim().to_ascii_lowercase());
    let name = percent_encode_url_component(&character_name.trim().to_lowercase());

    let path = if game_version == "forever" {
        name
    } else {
        format!("{realm}/{name}")
    };
    format!(
        "https://{region}.api.blizzard.com/profile/wow/character/{path}/character-media?namespace={namespace}&locale=en_US"
    )
}

pub fn build_character_equipment_url(
    region: &str,
    game_version: &str,
    realm_slug: &str,
    character_name: &str,
) -> String {
    let profile = build_character_url(region, game_version, realm_slug, character_name);
    let (path, query) = profile.split_once('?').unwrap_or((&profile, ""));
    format!("{path}/equipment?{query}")
}

pub fn build_specializations_url(
    game: super::dto::ImportGame,
    realm_slug: &str,
    character_name: &str,
) -> String {
    let url = build_character_url("eu", game.as_str(), realm_slug, character_name);
    url.replacen("?namespace=", "/specializations?namespace=", 1)
}

/// EU-only integration routes. Forever uses guild slugs without a realm segment.
pub fn build_guild_url(
    game: super::dto::ImportGame,
    realm: Option<&str>,
    slug: &str,
    roster: bool,
) -> Result<String, BattleNetError> {
    let slug = percent_encode_url_component(&slug.trim().to_lowercase());
    if slug.is_empty() {
        return Err(BattleNetError::Unsupported("guild slug is required"));
    }
    let path = match game {
        super::dto::ImportGame::Forever => slug,
        super::dto::ImportGame::ClassicAnn => {
            let realm =
                realm
                    .filter(|r| !r.trim().is_empty())
                    .ok_or(BattleNetError::Unsupported(
                        "Anniversary guild requires realm",
                    ))?;
            format!(
                "{}/{}",
                percent_encode_url_component(&realm.trim().to_lowercase()),
                slug
            )
        }
    };
    let suffix = if roster { "/roster" } else { "" };
    Ok(format!(
        "https://eu.api.blizzard.com/data/wow/guild/{path}{suffix}?namespace={}&locale=en_GB",
        profile_namespace("eu", game.as_str())
    ))
}

#[cfg(test)]
mod integration_contract_tests {
    use super::*;
    use crate::battlenet::dto::ImportGame;
    #[test]
    fn forever_routes_are_realmless_and_do_not_use_classic_namespace() {
        assert_eq!(
            build_character_url("eu", "forever", "", "Judgement-Judy"),
            "https://eu.api.blizzard.com/profile/wow/character/judgement-judy?namespace=profile-forever-eu&locale=en_GB"
        );
        assert_eq!(
            build_guild_url(ImportGame::Forever, None, "My Guild", true).unwrap(),
            "https://eu.api.blizzard.com/data/wow/guild/my%20guild/roster?namespace=profile-forever-eu&locale=en_GB"
        );
        assert_eq!(
            build_specializations_url(ImportGame::Forever, "", "Judgement-Judy"),
            "https://eu.api.blizzard.com/profile/wow/character/judgement-judy/specializations?namespace=profile-forever-eu&locale=en_GB"
        );
        assert_eq!(
            build_specializations_url(ImportGame::ClassicAnn, "spineshatter", "Kravá"),
            "https://eu.api.blizzard.com/profile/wow/character/spineshatter/krav%C3%A1/specializations?namespace=profile-classicann-eu&locale=en_GB"
        );
        assert!(build_guild_url(ImportGame::ClassicAnn, None, "guild", true).is_err());
        assert!(build_guild_url(ImportGame::Forever, None, "", true).is_err());
    }
}

fn response_error(response: &reqwest::Response) -> BattleNetError {
    if response.status() == StatusCode::UNAUTHORIZED {
        // The rejected token may be the cached one; the next request gets a new one.
        *APPLICATION_TOKEN
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }
    if response.status() == StatusCode::TOO_MANY_REQUESTS {
        let retry_after_seconds = retry_after(
            response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            chrono::Utc::now(),
        );
        BattleNetError::RateLimited {
            retry_after_seconds,
        }
    } else {
        BattleNetError::HttpStatus {
            status: response.status(),
        }
    }
}

fn retry_after(value: Option<&str>, now: chrono::DateTime<chrono::Utc>) -> u64 {
    value
        .and_then(|s| {
            s.trim().parse::<u64>().ok().or_else(|| {
                chrono::DateTime::parse_from_rfc2822(s)
                    .ok()
                    .map(|date| date.signed_duration_since(now).num_seconds().max(1) as u64)
            })
        })
        .unwrap_or(60)
        .clamp(1, 31_536_000)
}

#[cfg(test)]
mod rate_limit_tests {
    use super::*;
    #[test]
    fn retry_after_accepts_seconds_and_http_date_and_rejects_invalid_values() {
        let now = chrono::DateTime::parse_from_rfc2822("Wed, 25 Nov 2026 12:00:00 +0000")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(retry_after(Some("120"), now), 120);
        assert_eq!(retry_after(Some("Wed, 25 Nov 2026 12:03:00 GMT"), now), 180);
        assert_eq!(retry_after(Some("invalid"), now), 60);
        assert_eq!(retry_after(None, now), 60);
    }
}
