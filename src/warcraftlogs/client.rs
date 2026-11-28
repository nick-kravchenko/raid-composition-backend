use std::{
    error::Error,
    fmt,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{config::WarcraftLogsConfig, warcraftlogs::raids::Site};

#[derive(Debug)]
pub enum WarcraftLogsError {
    HttpStatus { status: StatusCode, body: String },
    Http(reqwest::Error),
    Graphql(String),
    MissingData,
    InvalidResponse(serde_json::Error),
}

impl fmt::Display for WarcraftLogsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HttpStatus { status, body } => {
                write!(formatter, "WCL HTTP {status}: {body}")
            }
            Self::Http(error) => write!(formatter, "WCL HTTP client error: {error}"),
            Self::Graphql(message) => write!(formatter, "WCL GraphQL error: {message}"),
            Self::MissingData => write!(formatter, "WCL response contained no data"),
            Self::InvalidResponse(error) => write!(formatter, "WCL response was invalid: {error}"),
        }
    }
}

impl Error for WarcraftLogsError {}

impl From<reqwest::Error> for WarcraftLogsError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

impl From<serde_json::Error> for WarcraftLogsError {
    fn from(error: serde_json::Error) -> Self {
        Self::InvalidResponse(error)
    }
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GraphqlError {
    message: String,
}

#[derive(Debug, Deserialize)]
struct GraphqlResponse<T> {
    data: Option<T>,
    errors: Option<Vec<GraphqlError>>,
}

struct CachedToken {
    token: String,
    expires_at: Instant,
}

/// Client tokens last about a year; one is fetched once and reused until shortly before it ends,
/// so refreshes spend no calls on tokens.
static ACCESS_TOKEN: Mutex<Option<CachedToken>> = Mutex::new(None);
const TOKEN_MARGIN_SECONDS: u64 = 3600;
const TOKEN_DEFAULT_LIFETIME_SECONDS: u64 = 24 * 3600;

pub struct WarcraftLogsClient<'a> {
    http_client: &'a Client,
    config: &'a WarcraftLogsConfig,
}

impl<'a> WarcraftLogsClient<'a> {
    pub fn new(http_client: &'a Client, config: &'a WarcraftLogsConfig) -> Self {
        Self {
            http_client,
            config,
        }
    }

    /// The cached token, if one is still good; `access_token` fetches one otherwise.
    pub fn cached_token() -> Option<String> {
        let cached = ACCESS_TOKEN.lock().unwrap_or_else(PoisonError::into_inner);
        cached
            .as_ref()
            .filter(|token| token.expires_at > Instant::now())
            .map(|token| token.token.clone())
    }

    pub async fn access_token(&self) -> Result<String, WarcraftLogsError> {
        if let Some(token) = Self::cached_token() {
            return Ok(token);
        }
        let response = self
            .http_client
            .post(&self.config.oauth_token_url)
            .header(
                reqwest::header::AUTHORIZATION,
                build_basic_auth_value(&self.config.client_id, &self.config.client_secret),
            )
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body("grant_type=client_credentials")
            .send()
            .await?;

        if !response.status().is_success() {
            return Err(WarcraftLogsError::HttpStatus {
                status: response.status(),
                body: response.text().await.unwrap_or_default(),
            });
        }

        let token = response.json::<TokenResponse>().await?;
        let lifetime = token
            .expires_in
            .unwrap_or(TOKEN_DEFAULT_LIFETIME_SECONDS)
            .saturating_sub(TOKEN_MARGIN_SECONDS)
            .max(60);
        *ACCESS_TOKEN.lock().unwrap_or_else(PoisonError::into_inner) = Some(CachedToken {
            token: token.access_token.clone(),
            expires_at: Instant::now() + Duration::from_secs(lifetime),
        });
        Ok(token.access_token)
    }

    pub async fn query_site<T>(
        &self,
        site: Site,
        token: &str,
        query: &str,
        variables: Value,
    ) -> Result<T, WarcraftLogsError>
    where
        T: DeserializeOwned,
    {
        let endpoint = match site {
            Site::Fresh => &self.config.endpoint,
            Site::Main => &self.config.forever_endpoint,
        };
        let response = self
            .http_client
            .post(endpoint)
            .bearer_auth(token)
            .json(&json!({
                "query": query,
                "variables": variables,
            }))
            .send()
            .await?;

        if !response.status().is_success() {
            return Err(WarcraftLogsError::HttpStatus {
                status: response.status(),
                body: response.text().await.unwrap_or_default(),
            });
        }

        extract_graphql_data(response.json::<Value>().await?)
    }
}

pub fn build_basic_auth_value(client_id: &str, client_secret: &str) -> String {
    let credentials = general_purpose::STANDARD.encode(format!("{client_id}:{client_secret}"));
    format!("Basic {credentials}")
}

pub fn extract_graphql_data<T>(json: Value) -> Result<T, WarcraftLogsError>
where
    T: DeserializeOwned,
{
    let response = serde_json::from_value::<GraphqlResponse<T>>(json)?;

    if let Some(errors) = response.errors.filter(|errors| !errors.is_empty()) {
        return Err(WarcraftLogsError::Graphql(
            errors
                .into_iter()
                .map(|error| error.message)
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }

    response.data.ok_or(WarcraftLogsError::MissingData)
}
