use std::time::Duration;

use actix_cors::Cors;
use actix_web::middleware::Logger;
use actix_web::{App, HttpServer, http::header, web};
use dotenvy::dotenv;

use crate::api::error::json_error_handler;
use crate::api::routes;
use crate::auth::geoip::GeoIp;
use crate::config::Config;
use crate::state::AppState;

mod api;
mod auth;
mod battlenet;
mod characters;
mod compositions;
mod config;
mod db;
mod discord;
mod guilds;
mod state;
mod warcraftlogs;

const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const UPSTREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// A full member page from the bot: up to 1000 members of a few hundred bytes each.
const INTERNAL_JSON_LIMIT: usize = 2 * 1024 * 1024;

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    dotenv().ok();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let config = Config::from_env()
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;

    println!("Configuration loaded.");
    println!("App Port: {}", config.app.port);
    println!("Frontend Base URL: {}", config.frontend.base_url);
    println!("Database Host: {}", config.database.host);
    println!("Database Port: {}", config.database.port);
    println!("Database User: {}", mask_secret(&config.database.user));
    println!(
        "Database Password: {}",
        mask_secret(&config.database.password)
    );
    println!("Database Name: {}", config.database.name);
    println!("Redis Host: {}", config.redis.host);
    println!("Redis Port: {}", config.redis.port);
    println!("Redis Password: {}", mask_secret(&config.redis.password));
    println!("Discord Client ID: {}", config.discord.client_id);
    println!(
        "Discord Client Secret: {}",
        mask_secret(&config.discord.client_secret)
    );
    println!("Discord Redirect URL: {}", config.discord.redirect_url);
    println!("Cookie Domain: {}", config.cookie.domain);
    println!(
        "GeoIP Database Path: {}",
        config.geoip.database_path.display()
    );
    println!("WCL Client ID: {}", config.warcraftlogs.client_id);
    println!(
        "WCL Client Secret: {}",
        mask_secret(&config.warcraftlogs.client_secret)
    );
    println!(
        "WCL OAuth Token URL: {}",
        config.warcraftlogs.oauth_token_url
    );
    println!("WCL Endpoint: {}", config.warcraftlogs.endpoint);
    println!(
        "WCL Forever Endpoint: {}",
        config.warcraftlogs.forever_endpoint
    );
    println!("WCL API Delay Ms: {}", config.warcraftlogs.api_delay_ms);
    println!("Battle.net Client ID: {}", config.battlenet.client_id);
    println!(
        "Battle.net Client Secret: {}",
        mask_secret(&config.battlenet.client_secret)
    );

    let app_port: u16 = config.app.port;
    println!("Starting server on port: {}", app_port);

    println!("Connecting to the database...");
    let db_pool = db::connect(&config.database).await.map_err(|error| {
        std::io::Error::other(format!("Failed to connect to database: {error}"))
    })?;
    println!("db_pool.size: {}", db_pool.size());
    println!("Database connection established.");

    println!("Running database migrations...");
    db::run_migrations(&db_pool).await.map_err(|error| {
        eprintln!("Failed to run database migrations: {error}");
        std::io::Error::other(format!("Failed to run database migrations: {error}"))
    })?;
    println!("Database migrations completed.");

    println!("Creating Redis client...");
    let redis_client = redis::Client::open(config.redis.url()).map_err(|error| {
        std::io::Error::other(format!("Failed to create Redis client: {error}"))
    })?;
    println!("Redis client created.");

    let http_client = reqwest::Client::builder()
        .user_agent("raid-composition-backend/0.1")
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
        .timeout(UPSTREAM_REQUEST_TIMEOUT)
        .build()
        .map_err(|error| std::io::Error::other(format!("Failed to create HTTP client: {error}")))?;
    let geoip = GeoIp::open(&config.geoip.database_path);

    let state = web::Data::new(AppState {
        config,
        db_pool,
        redis_client,
        http_client,
        geoip,
    });

    let _battlenet_workers = battlenet::worker::start(state.clone());
    let _discord_cleanup = discord::cleanup::start(state.clone());

    let public_state = state.clone();
    let public = HttpServer::new(move || {
        let state = &public_state;
        let cors = Cors::default()
            .allowed_origin(&state.config.frontend.base_url)
            .allowed_methods(vec!["GET", "POST", "PATCH", "DELETE", "OPTIONS"])
            .allowed_headers(vec![
                header::CONTENT_TYPE,
                header::HeaderName::from_static("x-csrf-token"),
            ])
            .supports_credentials()
            .max_age(3600);

        App::new()
            .app_data(state.clone())
            .app_data(web::JsonConfig::default().error_handler(json_error_handler))
            // No Referer: on OAuth callback pages it carries the authorization code and state.
            .wrap(Logger::new(r#"%a "%r" %s %b "%{User-Agent}i" %T"#))
            .wrap(cors)
            .service(routes::api_v1())
    })
    .bind(("0.0.0.0", app_port))?
    .run();

    // Bot-facing API on its own port, which no ingress or edge proxy routes to.
    let internal_port = state.config.internal.port;
    println!("Starting internal server on port: {internal_port}");
    let internal = HttpServer::new(move || {
        App::new()
            .app_data(state.clone())
            .app_data(
                web::JsonConfig::default()
                    .limit(INTERNAL_JSON_LIMIT)
                    .error_handler(json_error_handler),
            )
            .wrap(Logger::new(r#"%a "%r" %s %b %T"#))
            .service(discord::internal::scope())
    })
    .workers(2)
    .bind(("0.0.0.0", internal_port))?
    .run();

    tokio::try_join!(public, internal).map(|_| ())
}

fn mask_secret(_value: &str) -> &'static str {
    "***"
}

/// Boot-path checks against real Postgres and Redis, using the same configuration as production.
/// Run in CI with `cargo test deploy_smoke -- --ignored`; they read the environment only, so they
/// never pick up a developer's .env.
#[cfg(test)]
mod deploy_smoke_tests {
    use actix_web::{App, cookie::Cookie, http::StatusCode, test, web};
    use uuid::Uuid;

    use crate::{
        api::routes,
        auth::{
            crypto::{self, HashDomain},
            geoip::GeoIp,
        },
        config::Config,
        db,
        state::AppState,
    };

    async fn migrated_state() -> web::Data<AppState> {
        let config = Config::from_env().expect("deploy smoke environment should be complete");
        let db_pool = db::connect(&config.database)
            .await
            .expect("database should be reachable");
        db::run_migrations(&db_pool)
            .await
            .expect("migrations should apply");
        let redis_client = redis::Client::open(config.redis.url()).expect("redis url");
        let geoip = GeoIp::open(&config.geoip.database_path);

        web::Data::new(AppState {
            config,
            db_pool,
            redis_client,
            http_client: reqwest::Client::new(),
            geoip,
        })
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_migrations_create_the_schema_and_are_repeatable() {
        let state = migrated_state().await;

        db::run_migrations(&state.db_pool)
            .await
            .expect("re-running migrations should be a no-op");

        for table in [
            "users",
            "user_sessions",
            "guilds",
            "guild_memberships",
            "characters",
        ] {
            let exists: bool = sqlx::query_scalar("select to_regclass($1) is not null")
                .bind(format!("public.{table}"))
                .fetch_one(&state.db_pool)
                .await
                .expect("schema lookup should query");
            assert!(exists, "table {table} should exist");
        }
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_health_endpoints_reach_dependencies() {
        let state = migrated_state().await;
        let app = test::init_service(App::new().app_data(state).service(routes::api_v1())).await;

        for uri in [
            "/api/v1/health",
            "/api/v1/health/postgres",
            "/api/v1/health/redis",
        ] {
            let response =
                test::call_service(&app, test::TestRequest::get().uri(uri).to_request()).await;
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
        }
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_login_start_writes_against_the_real_schema() {
        let state = migrated_state().await;
        let app = test::init_service(App::new().app_data(state).service(routes::api_v1())).await;

        let response = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/api/v1/auth/discord/url")
                .to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = test::read_body_json(response).await;
        assert!(
            body["url"]
                .as_str()
                .is_some_and(|url| url.starts_with("https://discord.com/oauth2/authorize"))
        );
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_protected_route_rejects_anonymous_requests() {
        let state = migrated_state().await;
        let app = test::init_service(App::new().app_data(state).service(routes::api_v1())).await;

        let response = test::call_service(
            &app,
            test::TestRequest::get().uri("/api/v1/guilds").to_request(),
        )
        .await;

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_oauth_callback_requires_the_browser_that_started_login() {
        let state = migrated_state().await;
        let secret = state.config.security.session_hmac_secret.clone();
        let db_pool = state.db_pool.clone();
        let app = test::init_service(App::new().app_data(state).service(routes::api_v1())).await;

        let response = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/api/v1/auth/discord/url")
                .to_request(),
        )
        .await;
        let cookie = response
            .response()
            .cookies()
            .find(|cookie| cookie.name() == "oauth_state")
            .expect("login start should set the OAuth state cookie")
            .into_owned();
        assert_eq!(cookie.http_only(), Some(true));
        assert_eq!(
            cookie.max_age(),
            Some(actix_web::cookie::time::Duration::minutes(10))
        );
        let body: serde_json::Value = test::read_body_json(response).await;
        let url = url::Url::parse(body["url"].as_str().expect("url")).expect("valid url");
        let oauth_state = url
            .query_pairs()
            .find(|(name, _)| name == "state")
            .expect("authorization url should carry state")
            .1
            .into_owned();
        assert_eq!(cookie.value(), oauth_state);

        for browser_cookie in [None, Some(Cookie::new("oauth_state", "another-browser"))] {
            let mut request = test::TestRequest::post()
                .uri("/api/v1/auth/discord/callback")
                .set_json(serde_json::json!({ "code": "code", "state": oauth_state }));
            if let Some(browser_cookie) = browser_cookie {
                request = request.cookie(browser_cookie);
            }
            let response = test::call_service(&app, request.to_request()).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let body: serde_json::Value = test::read_body_json(response).await;
            assert_eq!(body["error"]["code"], "auth.invalid_oauth_state");
        }

        let state_hash = crypto::token_hash(&secret, HashDomain::OAuthState, &oauth_state);
        let consumed: bool = sqlx::query_scalar(
            "select consumed_at is not null from oauth_states where state_hash = $1",
        )
        .bind(state_hash)
        .fetch_one(&db_pool)
        .await
        .expect("oauth state should exist");
        assert!(
            !consumed,
            "a rejected callback should not burn the real browser's login attempt"
        );
    }

    struct TestUser {
        id: Uuid,
        cookie: Cookie<'static>,
        csrf: String,
    }

    async fn insert_user_with_session(state: &AppState) -> TestUser {
        let user_id = Uuid::new_v4();
        let token = Uuid::new_v4().to_string();
        let csrf = Uuid::new_v4().to_string();
        let secret = &state.config.security.session_hmac_secret;

        sqlx::query("insert into users (id) values ($1)")
            .bind(user_id)
            .execute(&state.db_pool)
            .await
            .expect("user should insert");
        sqlx::query("insert into discord_identities (user_id, discord_user_id) values ($1, $2)")
            .bind(user_id)
            .bind(Uuid::new_v4().to_string())
            .execute(&state.db_pool)
            .await
            .expect("discord identity should insert");
        sqlx::query(
            r#"
            insert into user_sessions (user_id, token_hash, csrf_token_hash, expires_at)
            values ($1, $2, $3, now() + interval '1 day')
            "#,
        )
        .bind(user_id)
        .bind(crypto::token_hash(secret, HashDomain::Session, &token))
        .bind(crypto::token_hash(secret, HashDomain::Csrf, &csrf))
        .execute(&state.db_pool)
        .await
        .expect("session should insert");

        TestUser {
            id: user_id,
            cookie: Cookie::new(state.config.cookie.session_name.clone(), token),
            csrf,
        }
    }

    async fn insert_membership(state: &AppState, guild_id: Uuid, user_id: Uuid, role: &str) {
        sqlx::query("insert into guild_memberships (guild_id, user_id, role) values ($1, $2, $3)")
            .bind(guild_id)
            .bind(user_id)
            .bind(role)
            .execute(&state.db_pool)
            .await
            .expect("membership should insert");
    }

    /// Inserts a character with both snapshots, so responses can be checked for the raw payloads.
    async fn insert_character(state: &AppState, guild_id: Uuid, user_id: Uuid) -> Uuid {
        let character_id: Uuid = sqlx::query_scalar(
            r#"
            insert into characters (guild_id, user_id, name, region, server, class, race, spec, role, rank)
            values ($1, $2, $3, 'eu', 'smoke', 'warrior', 'Human', 'Fury', 'melee', 'main')
            returning id
            "#,
        )
        .bind(guild_id)
        .bind(user_id)
        .bind(Uuid::new_v4().to_string())
        .fetch_one(&state.db_pool)
        .await
        .expect("character should insert");

        for snapshot_table in [
            "character_battlenet_snapshots",
            "character_warcraftlogs_snapshots",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                r#"insert into {snapshot_table} (character_id, raw) values ($1, '{{"secret": 1}}')"#
            )))
            .bind(character_id)
            .execute(&state.db_pool)
            .await
            .expect("snapshot should insert");
        }

        character_id
    }

    /// A roster character as an import or a legacy record leaves it, optionally owned or labelled.
    async fn insert_roster_character(
        state: &AppState,
        guild_id: Uuid,
        version: &str,
        user_id: Option<Uuid>,
        player_name: Option<&str>,
    ) -> Uuid {
        sqlx::query_scalar(
            r#"
            insert into characters (
                guild_id, game_version, user_id, player_name,
                name, region, server, class, race, spec, role, rank
            )
            values ($1, $2, $3, $4, $5, 'eu', case when $2 = 'classicann' then 'smoke' end,
                'warrior', 'Orc', 'Fury', 'melee', 'main')
            returning id
            "#,
        )
        .bind(guild_id)
        .bind(version)
        .bind(user_id)
        .bind(player_name)
        .bind(Uuid::new_v4().to_string())
        .fetch_one(&state.db_pool)
        .await
        .expect("roster character should insert")
    }

    async fn insert_identity(state: &AppState, character_id: Uuid) {
        sqlx::query(
            r#"
            insert into bnet_character_identities (character_id, region, game_version, provider_id, slug)
            select id, 'eu', game_version, $2, 'smoke' from characters where id = $1
            "#,
        )
        .bind(character_id)
        .bind(i64::from(Uuid::new_v4().as_fields().0) + 1)
        .execute(&state.db_pool)
        .await
        .expect("identity should insert");
    }

    async fn insert_connection(state: &AppState, user_id: Uuid) -> Uuid {
        sqlx::query_scalar(
            r#"
            insert into bnet_connections (
                user_id, provider_subject, encrypted_access_token, token_expires_at
            )
            values ($1, $2, 'unused', now() + interval '1 day')
            returning id
            "#,
        )
        .bind(user_id)
        .bind(Uuid::new_v4().to_string())
        .fetch_one(&state.db_pool)
        .await
        .expect("connection should insert")
    }

    async fn insert_owned(state: &AppState, connection_id: Uuid, character_id: Uuid) {
        sqlx::query(
            r#"
            insert into bnet_owned_characters (connection_id, character_id, connection_generation)
            select id, $2, generation from bnet_connections where id = $1
            "#,
        )
        .bind(connection_id)
        .bind(character_id)
        .execute(&state.db_pool)
        .await
        .expect("ownership should insert");
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_manual_population_is_retired() {
        use serde_json::json;

        let state = migrated_state().await;
        let admin = insert_user_with_session(&state).await;
        let guild_id: Uuid = sqlx::query_scalar(
            "insert into guilds (name, realm, region, faction) values ('Smoke', 'smoke', 'eu', 'horde') returning id",
        )
        .fetch_one(&state.db_pool)
        .await
        .expect("guild should insert");
        insert_membership(&state, guild_id, admin.id, "admin").await;
        let character = insert_roster_character(&state, guild_id, "forever", None, None).await;

        let app =
            test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;
        for (method, uri) in [
            ("POST", "/api/v1/guilds".to_string()),
            ("POST", format!("/api/v1/guilds/{guild_id}/characters")),
            (
                "GET",
                format!("/api/v1/guilds/{guild_id}/characters/lookup?name=a&server=b&region=eu"),
            ),
            ("PUT", format!("/api/v1/characters/{character}/owner")),
        ] {
            let request = test::TestRequest::default()
                .method(method.parse().expect("method"))
                .uri(&uri)
                .cookie(admin.cookie.clone())
                .insert_header(("X-CSRF-Token", admin.csrf.clone()))
                .set_json(json!({
                    "name": "Manual", "realm": "smoke", "region": "eu", "faction": "horde",
                    "user_id": admin.id,
                }))
                .to_request();
            assert_eq!(
                test::call_service(&app, request).await.status(),
                StatusCode::NOT_FOUND,
                "{method} {uri}"
            );
        }
        let owner: Option<Uuid> =
            sqlx::query_scalar("select user_id from characters where id = $1")
                .bind(character)
                .fetch_one(&state.db_pool)
                .await
                .expect("character should exist");
        assert_eq!(owner, None);
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_battlenet_link_state_is_single_use_and_session_bound() {
        use serde_json::{Value, json};

        let state = migrated_state().await;
        let user = insert_user_with_session(&state).await;
        let other = insert_user_with_session(&state).await;
        let app =
            test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;

        let anonymous = test::TestRequest::post()
            .uri("/api/v1/auth/battlenet/url")
            .to_request();
        assert_eq!(
            test::call_service(&app, anonymous).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let without_csrf = test::TestRequest::post()
            .uri("/api/v1/auth/battlenet/url")
            .cookie(user.cookie.clone())
            .to_request();
        assert_eq!(
            test::call_service(&app, without_csrf).await.status(),
            StatusCode::FORBIDDEN
        );

        let initiate = async || {
            let response = test::call_service(
                &app,
                test::TestRequest::post()
                    .uri("/api/v1/auth/battlenet/url")
                    .cookie(user.cookie.clone())
                    .insert_header(("X-CSRF-Token", user.csrf.clone()))
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            response
                .response()
                .cookies()
                .find(|cookie| cookie.name() == "bnet_oauth_state")
                .expect("state cookie")
                .value()
                .to_string()
        };
        // Cancellation consumes the state, so every case below stops before any provider request.
        let cancel = async |as_user: &TestUser, cookie: &str, value: &str| {
            let response = test::call_service(
                &app,
                test::TestRequest::post()
                    .uri("/api/v1/auth/battlenet/callback")
                    .cookie(as_user.cookie.clone())
                    .cookie(Cookie::new("bnet_oauth_state", cookie.to_string()))
                    .insert_header(("X-CSRF-Token", as_user.csrf.clone()))
                    .set_json(json!({ "state": value, "error": "access_denied" }))
                    .to_request(),
            )
            .await;
            let body: Value = test::read_body_json(response).await;
            body["error"]["code"].as_str().expect("code").to_string()
        };

        let first = initiate().await;
        assert_eq!(
            cancel(&other, &first, &first).await,
            "battlenet.invalid_oauth_state",
            "another session cannot consume the state"
        );
        assert_eq!(
            cancel(&user, "another-browser", &first).await,
            "battlenet.invalid_oauth_state"
        );
        assert_eq!(
            cancel(&user, &first, &first).await,
            "battlenet.authorization_cancelled"
        );
        assert_eq!(
            cancel(&user, &first, &first).await,
            "battlenet.invalid_oauth_state",
            "replay is rejected"
        );

        let expired = initiate().await;
        sqlx::query("update bnet_oauth_states set expires_at = now() - interval '1 second' where user_id = $1")
            .bind(user.id)
            .execute(&state.db_pool)
            .await
            .expect("state should expire");
        assert_eq!(
            cancel(&user, &expired, &expired).await,
            "battlenet.invalid_oauth_state"
        );
        let linked: bool = sqlx::query_scalar(
            "select exists (select 1 from bnet_connections where user_id = any($1))",
        )
        .bind(vec![user.id, other.id])
        .fetch_one(&state.db_pool)
        .await
        .expect("connections should query");
        assert!(!linked);
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_guild_discovery_is_private_and_rank_gated() {
        use serde_json::{Value, json};

        let state = migrated_state().await;
        let user = insert_user_with_session(&state).await;
        let other = insert_user_with_session(&state).await;
        let home: Uuid = sqlx::query_scalar(
            "insert into guilds (name, realm, region, faction) values ('Home', 'smoke', 'eu', 'horde') returning id",
        )
        .fetch_one(&state.db_pool)
        .await
        .expect("guild should insert");
        let connection = insert_connection(&state, user.id).await;
        let mut suggestions = Vec::new();
        for rank in [Some(0), Some(1), Some(2), None] {
            let character =
                insert_roster_character(&state, home, "forever", Some(user.id), None).await;
            insert_identity(&state, character).await;
            insert_owned(&state, connection, character).await;
            let provider_guild = i64::from(Uuid::new_v4().as_fields().0) + 1;
            let discovery: Uuid = sqlx::query_scalar(
                r#"
                insert into bnet_discoveries (
                    connection_id, character_id, game_version, provider_guild_id,
                    guild_slug, guild_name, guild_rank
                )
                values ($1, $2, 'forever', $3, 'smoke', 'Smoke', $4)
                returning id
                "#,
            )
            .bind(connection)
            .bind(character)
            .bind(provider_guild)
            .bind(rank)
            .fetch_one(&state.db_pool)
            .await
            .expect("discovery should insert");
            suggestions.push((discovery, provider_guild, matches!(rank, Some(0 | 1))));
        }
        // The first suggestion is already imported, the second belongs to a deleted site guild.
        for (index, deleted) in [(0, false), (1, true)] {
            let guild: Uuid = sqlx::query_scalar(
                "insert into guilds (name, realm, region, faction, deleted_at) values ('Imported', 'smoke', 'eu', 'horde', case when $1 then now() end) returning id",
            )
            .bind(deleted)
            .fetch_one(&state.db_pool)
            .await
            .expect("guild should insert");
            sqlx::query("insert into bnet_guilds (guild_id, region, game_version, provider_id, slug, name) values ($1, 'eu', 'forever', $2, 'smoke', 'Smoke')")
                .bind(guild)
                .bind(suggestions[index].1)
                .execute(&state.db_pool)
                .await
                .expect("association should insert");
        }

        let app =
            test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;
        let discovery = async |as_user: &TestUser| -> Value {
            let response = test::call_service(
                &app,
                test::TestRequest::get()
                    .uri("/api/v1/guilds/discovery")
                    .cookie(as_user.cookie.clone())
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            test::read_body_json(response).await
        };
        let mine = discovery(&user).await;
        let listed = mine["suggestions"].as_array().expect("suggestions");
        assert_eq!(listed.len(), suggestions.len());
        for (index, (id, _, eligible)) in suggestions.iter().enumerate() {
            let row = listed
                .iter()
                .find(|row| row["id"] == id.to_string())
                .expect("suggestion");
            assert_eq!(row["eligible"], *eligible, "suggestion {index}");
            assert_eq!(
                row["existing_guild_id"].is_null(),
                index != 0,
                "a deleted site guild is offered for import again"
            );
        }
        assert!(!mine.to_string().contains("unused"), "credentials leaked");

        let theirs = discovery(&other).await;
        assert_eq!(theirs["connection"]["connected"], false);
        assert_eq!(theirs["suggestions"].as_array().expect("list").len(), 0);
        for id in [suggestions[0].0, Uuid::new_v4()] {
            let response = test::call_service(
                &app,
                test::TestRequest::post()
                    .uri("/api/v1/guilds/import")
                    .cookie(other.cookie.clone())
                    .insert_header(("X-CSRF-Token", other.csrf.clone()))
                    .set_json(json!({ "discovery_id": id }))
                    .to_request(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_selected_guild_follows_the_account_and_membership() {
        let state = migrated_state().await;
        let member = insert_user_with_session(&state).await;
        let (guild_id, code): (Uuid, String) = sqlx::query_as(
            "insert into guilds (name, realm, region, faction) values ('Picked', 'smoke', 'eu', 'horde') returning id, code",
        )
        .fetch_one(&state.db_pool)
        .await
        .expect("guild should insert");
        let other_guild: Uuid = sqlx::query_scalar(
            "insert into guilds (name, realm, region, faction) values ('Other', 'smoke', 'eu', 'horde') returning id",
        )
        .fetch_one(&state.db_pool)
        .await
        .expect("guild should insert");
        insert_membership(&state, guild_id, member.id, "raider").await;

        let app =
            test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;
        let select = async |guild: Uuid| {
            let request = test::TestRequest::put()
                .uri(&format!("/api/v1/guilds/{guild}/select"))
                .cookie(member.cookie.clone())
                .insert_header(("X-CSRF-Token", member.csrf.clone()))
                .to_request();
            test::call_service(&app, request).await.status()
        };
        let session = async || {
            let request = test::TestRequest::get()
                .uri("/api/v1/auth/session")
                .cookie(member.cookie.clone())
                .to_request();
            let response = test::call_service(&app, request).await;
            let body: serde_json::Value = test::read_body_json(response).await;
            body["user"]["selected_guild"].clone()
        };

        assert!(session().await.is_null(), "nothing is picked at first");
        assert_eq!(select(guild_id).await, StatusCode::NO_CONTENT);
        assert_eq!(session().await["code"], code.as_str());
        assert_eq!(
            select(other_guild).await,
            StatusCode::NOT_FOUND,
            "only a member can pick a guild"
        );
        assert_eq!(session().await["code"], code.as_str());

        sqlx::query("update guild_memberships set deleted_at = now() where guild_id = $1")
            .bind(guild_id)
            .execute(&state.db_pool)
            .await
            .expect("membership should end");
        assert!(
            session().await.is_null(),
            "a guild the user left is not shown"
        );
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_warcraft_logs_calls_stay_within_the_hourly_allowance() {
        use crate::warcraftlogs::budget;

        let shared = migrated_state().await;
        let mut config = shared.config.clone();
        config.warcraftlogs.max_calls_per_hour = 2;
        let state = AppState {
            config,
            db_pool: shared.db_pool.clone(),
            redis_client: shared.redis_client.clone(),
            http_client: reqwest::Client::new(),
            geoip: crate::auth::geoip::GeoIp::open(&shared.config.geoip.database_path),
        };
        let mut connection = state
            .redis_client
            .get_multiplexed_async_connection()
            .await
            .expect("valkey");
        let clear = async |connection: &mut redis::aio::MultiplexedConnection| {
            let keys: Vec<String> = redis::cmd("KEYS")
                .arg("wcl:*")
                .query_async(connection)
                .await
                .expect("keys");
            for key in keys {
                let _: () = redis::cmd("DEL")
                    .arg(key)
                    .query_async(connection)
                    .await
                    .expect("del");
            }
        };
        clear(&mut connection).await;

        assert!(budget::take_call(&state).await.is_ok());
        assert!(budget::take_call(&state).await.is_ok());
        let refused = budget::take_call(&state)
            .await
            .expect_err("the third call is over the allowance");
        assert_eq!(
            actix_web::ResponseError::status_code(&refused),
            StatusCode::SERVICE_UNAVAILABLE
        );

        clear(&mut connection).await;
        budget::pause(&state).await;
        assert!(
            budget::take_call(&state).await.is_err(),
            "a 429 pauses every call"
        );
        clear(&mut connection).await;
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_guild_admins_link_warcraft_logs() {
        let state = migrated_state().await;
        let admin = insert_user_with_session(&state).await;
        let raider = insert_user_with_session(&state).await;
        let guild_id: Uuid = sqlx::query_scalar(
            "insert into guilds (name, realm, region, faction) values ('Logged', 'smoke', 'eu', 'horde') returning id",
        )
        .fetch_one(&state.db_pool)
        .await
        .expect("guild should insert");
        insert_membership(&state, guild_id, admin.id, "admin").await;
        insert_membership(&state, guild_id, raider.id, "raider").await;

        let app =
            test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;
        let link = async |user: &TestUser, url: &str| {
            let request = test::TestRequest::patch()
                .uri(&format!("/api/v1/guilds/{guild_id}"))
                .cookie(user.cookie.clone())
                .insert_header(("X-CSRF-Token", user.csrf.clone()))
                .set_json(serde_json::json!({ "warcraftlogs_url": url }))
                .to_request();
            let response = test::call_service(&app, request).await;
            let status = response.status();
            let body: serde_json::Value = test::read_body_json(response).await;
            (status, body)
        };

        let (status, body) = link(&admin, "https://www.warcraftlogs.com/guild/id/834183").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["guild"]["warcraftlogs_guild_id"], 834183);
        let (status, body) = link(&admin, "https://www.warcraftlogs.com/guild/eu/pvp/x").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "guilds.invalid_warcraftlogs_url");
        let (status, _) = link(&raider, "").await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "only admins change the guild"
        );
        let (status, body) = link(&admin, "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["guild"]["warcraftlogs_guild_id"].is_null());
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_short_links_resolve_for_members_only() {
        let state = migrated_state().await;
        let member = insert_user_with_session(&state).await;
        let outsider = insert_user_with_session(&state).await;
        let (guild_id, code): (Uuid, String) = sqlx::query_as(
            "insert into guilds (name, realm, region, faction) values ('Short', 'smoke', 'eu', 'horde') returning id, code",
        )
        .fetch_one(&state.db_pool)
        .await
        .expect("guild should insert");
        insert_membership(&state, guild_id, member.id, "raider").await;
        let numbers: Vec<i32> = sqlx::query_scalar(
            r#"
            insert into compositions (guild_id, game_version, name, raid_size, raids, created_by_user_id)
            select $1, 'classicann', 'Raid ' || n, 25, '[]'::jsonb, $2 from generate_series(1, 2) n
            returning number
            "#,
        )
        .bind(guild_id)
        .bind(member.id)
        .fetch_all(&state.db_pool)
        .await
        .expect("compositions should insert");
        assert_eq!(numbers, [1, 2], "numbers count up within the guild");

        let app =
            test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;
        let get = async |uri: String, cookie: &Cookie<'static>| {
            let request = test::TestRequest::get()
                .uri(&uri)
                .cookie(cookie.clone())
                .to_request();
            let response = test::call_service(&app, request).await;
            let status = response.status();
            let body = test::read_body(response).await;
            (
                status,
                String::from_utf8(body.to_vec()).expect("utf-8 body"),
            )
        };

        let by_code = format!("/api/v1/guilds/by-code/{}", code.to_uppercase());
        let (status, body) = get(by_code.clone(), &member.cookie).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(&guild_id.to_string()) && body.contains(&code));
        assert_eq!(
            get(by_code, &outsider.cookie).await.0,
            StatusCode::NOT_FOUND
        );

        let by_number = format!("/api/v1/guilds/{guild_id}/compositions/by-number/2");
        let (status, body) = get(by_number.clone(), &member.cookie).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("Raid 2") && body.contains("\"number\":2"));
        assert_eq!(
            get(by_number, &outsider.cookie).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(
                format!("/api/v1/guilds/{guild_id}/compositions/by-number/9"),
                &member.cookie
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_applicants_cannot_read_the_roster() {
        let state = migrated_state().await;
        let raider = insert_user_with_session(&state).await;
        let applicant = insert_user_with_session(&state).await;
        let (raider_id, raider_cookie) = (raider.id, raider.cookie);
        let (applicant_id, applicant_cookie) = (applicant.id, applicant.cookie);
        let guild_id: Uuid = sqlx::query_scalar(
            r#"
            insert into guilds (name, realm, region, faction)
            values ('Smoke', 'smoke', 'eu', 'horde')
            returning id
            "#,
        )
        .fetch_one(&state.db_pool)
        .await
        .expect("guild should insert");
        insert_membership(&state, guild_id, raider_id, "raider").await;
        insert_membership(&state, guild_id, applicant_id, "applicant").await;
        let raider_character = insert_character(&state, guild_id, raider_id).await;
        let applicant_character = insert_character(&state, guild_id, applicant_id).await;

        let app =
            test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;
        let status_for = async |uri: String, cookie: &Cookie<'static>| {
            let request = test::TestRequest::get()
                .uri(&uri)
                .cookie(cookie.clone())
                .to_request();
            test::call_service(&app, request).await.status()
        };
        let guild = format!("/api/v1/guilds/{guild_id}");
        let members = format!("{guild}/members");
        let characters = format!("{guild}/characters");
        let raider_character_uri = format!("/api/v1/characters/{raider_character}");
        let applicant_character_uri = format!("/api/v1/characters/{applicant_character}");

        for (uri, expected) in [
            (&guild, StatusCode::OK),
            (&members, StatusCode::FORBIDDEN),
            (&characters, StatusCode::FORBIDDEN),
            (&raider_character_uri, StatusCode::NOT_FOUND),
            (&applicant_character_uri, StatusCode::OK),
        ] {
            assert_eq!(
                status_for(uri.clone(), &applicant_cookie).await,
                expected,
                "applicant GET {uri}"
            );
        }
        for uri in [
            &guild,
            &members,
            &characters,
            &raider_character_uri,
            &applicant_character_uri,
        ] {
            assert_eq!(
                status_for(uri.clone(), &raider_cookie).await,
                StatusCode::OK,
                "raider GET {uri}"
            );
        }

        let response = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(&characters)
                .cookie(raider_cookie.clone())
                .to_request(),
        )
        .await;
        let body = test::read_body(response).await;
        let body = std::str::from_utf8(&body).expect("utf-8 body");
        assert!(body.contains(&raider_character.to_string()));
        assert!(
            !body.contains("secret"),
            "raw snapshots should stay out of API responses"
        );
    }

    #[actix_web::test]
    #[ignore = "requires Postgres and Redis; runs in CI"]
    async fn deploy_smoke_roster_preferences_and_compositions_work_end_to_end() {
        use serde_json::{Value, json};

        let state = migrated_state().await;
        let admin = insert_user_with_session(&state).await;
        let raider = insert_user_with_session(&state).await;
        let applicant = insert_user_with_session(&state).await;
        let outsider = insert_user_with_session(&state).await;
        let guild_id: Uuid = sqlx::query_scalar(
            "insert into guilds (name, realm, region, faction) values ('Smoke', 'smoke', 'eu', 'horde') returning id",
        )
        .fetch_one(&state.db_pool)
        .await
        .expect("guild should insert");
        insert_membership(&state, guild_id, admin.id, "admin").await;
        insert_membership(&state, guild_id, raider.id, "raider").await;
        insert_membership(&state, guild_id, applicant.id, "applicant").await;

        let app =
            test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;
        let send = async |user: &TestUser, method: &str, uri: String, body: Option<Value>| {
            let mut request = test::TestRequest::default()
                .method(method.parse().expect("method"))
                .uri(&uri)
                .cookie(user.cookie.clone())
                .insert_header(("X-CSRF-Token", user.csrf.clone()));
            if let Some(body) = body {
                request = request.set_json(body);
            }
            let response = test::call_service(&app, request.to_request()).await;
            let status = response.status();
            let bytes = test::read_body(response).await;
            let json = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
            (status, json)
        };
        let label = Some("Lazykit");
        let main_id = insert_roster_character(&state, guild_id, "classicann", None, label).await;
        let alt_id = insert_roster_character(&state, guild_id, "classicann", None, label).await;
        let forever_id = insert_roster_character(&state, guild_id, "forever", None, None).await;
        let raider_character =
            insert_roster_character(&state, guild_id, "classicann", Some(raider.id), None).await;

        // Preferences: raiders edit only their own, leaders edit any, identity never changes.
        let main_uri = format!("/api/v1/characters/{main_id}");
        let (_, before) = send(&admin, "GET", main_uri.clone(), None).await;
        let preferences = json!({
            "name": "Someone Else", "region": "us", "server": "elsewhere", "class": "mage",
            "race": "Gnome", "spec": "Arms", "role": "melee", "rank": "alt",
            "player_name": "Lazykit", "user_id": raider.id,
        });
        for user in [&raider, &applicant, &outsider] {
            let (status, _) = send(user, "PUT", main_uri.clone(), Some(preferences.clone())).await;
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
        let (status, body) = send(&admin, "PUT", main_uri.clone(), Some(preferences.clone())).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["character"]["spec"], "Arms");
        assert_eq!(body["character"]["rank"], "alt");
        for field in ["name", "region", "server", "class", "race", "user_id"] {
            assert_eq!(
                body["character"][field], before["character"][field],
                "{field}"
            );
        }
        let own_uri = format!("/api/v1/characters/{raider_character}");
        let (status, _) = send(
            &raider,
            "PUT",
            own_uri.clone(),
            Some(json!({ "spec": "", "role": "unknown", "rank": "main" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "unset preferences can be saved");

        // Spec and role follow talents unless chosen by hand; clearing the choice follows them again.
        sqlx::query("insert into character_talents (character_id, spec, role, trees) values ($1, 'Protection', 'tank', '[]')")
            .bind(main_id)
            .execute(&state.db_pool)
            .await
            .expect("talents should insert");
        for (spec, role, expected_spec, expected_role, manual) in [
            ("", "unknown", "Protection", "tank", false),
            ("Arms", "melee", "Arms", "melee", true),
            ("", "tank", "", "tank", true),
        ] {
            let (status, body) = send(
                &admin,
                "PUT",
                main_uri.clone(),
                Some(json!({
                    "spec": spec, "role": role, "rank": "alt", "player_name": "Lazykit",
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["character"]["spec"], expected_spec);
            assert_eq!(body["character"]["role"], expected_role);
            assert_eq!(body["character"]["spec_manual"], manual);
            assert_eq!(body["character"]["talent_spec"], "Protection");
        }

        // Rank mapping: leaders only, overrides win, "auto" follows the mapping again.
        let mapped = insert_roster_character(&state, guild_id, "forever", None, None).await;
        insert_identity(&state, mapped).await;
        let mappings_uri = format!("/api/v1/guilds/{guild_id}/rank-mappings");
        let save = |rank: &str| {
            Some(json!({
                "game_version": "forever",
                "mappings": [{ "guild_rank": 2, "character_rank": rank }],
            }))
        };
        let (status, body) = send(&admin, "PUT", mappings_uri.clone(), save("main")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let source: Uuid = sqlx::query_scalar("insert into bnet_guilds (guild_id, region, game_version, provider_id, slug, name) values ($1, 'eu', 'forever', $2, 'smoke', 'Smoke') returning id")
            .bind(guild_id)
            .bind(i64::from(Uuid::new_v4().as_fields().0) + 1)
            .fetch_one(&state.db_pool)
            .await
            .expect("association should insert");
        sqlx::query("insert into bnet_roster_members (bnet_guild_id, character_id, guild_rank) values ($1, $2, 2)")
            .bind(source)
            .bind(mapped)
            .execute(&state.db_pool)
            .await
            .expect("roster evidence should insert");
        for (user, expected) in [
            (&raider, StatusCode::FORBIDDEN),
            (&applicant, StatusCode::FORBIDDEN),
            (&outsider, StatusCode::NOT_FOUND),
        ] {
            let (status, _) = send(user, "GET", mappings_uri.clone(), None).await;
            assert_eq!(status, expected);
            let (status, _) = send(user, "PUT", mappings_uri.clone(), save("main")).await;
            assert_eq!(status, expected);
        }
        let duplicate = json!({
            "game_version": "forever",
            "mappings": [
                { "guild_rank": 2, "character_rank": "main" },
                { "guild_rank": 2, "character_rank": "alt" },
            ],
        });
        let (status, _) = send(&admin, "PUT", mappings_uri.clone(), Some(duplicate)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, ranks) = send(&admin, "PUT", mappings_uri.clone(), save("main")).await;
        assert_eq!(status, StatusCode::OK, "{ranks}");
        assert_eq!(ranks["ranks"][0]["guild_rank"], 2);
        assert_eq!(ranks["ranks"][0]["character_rank"], "main");
        assert_eq!(ranks["ranks"][0]["character_count"], 1);
        let mapped_uri = format!("/api/v1/characters/{mapped}");
        for (choice, rank, rank_override) in [
            ("auto", "main", Value::Null),
            ("alt", "alt", json!("alt")),
            ("auto", "main", Value::Null),
        ] {
            let (status, body) = send(
                &admin,
                "PUT",
                mapped_uri.clone(),
                Some(json!({ "spec": "", "role": "unknown", "rank": choice })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["character"]["rank"], rank, "{choice}");
            assert_eq!(body["character"]["rank_override"], rank_override);
            assert_eq!(body["character"]["automatic_rank"], "main");
        }
        let (status, _) = send(&admin, "PUT", mappings_uri.clone(), save("alt")).await;
        assert_eq!(status, StatusCode::OK);
        let (_, body) = send(&admin, "GET", mapped_uri.clone(), None).await;
        assert_eq!(body["character"]["rank"], "alt", "saving re-ranks at once");
        let named = json!({
            "game_version": "forever",
            "mappings": [
                { "guild_rank": 2, "character_rank": null, "name": " Officer " },
                { "guild_rank": 3, "character_rank": null, "name": " " },
            ],
        });
        let (status, ranks) = send(&admin, "PUT", mappings_uri.clone(), Some(named)).await;
        assert_eq!(status, StatusCode::OK, "{ranks}");
        assert_eq!(ranks["ranks"].as_array().expect("ranks").len(), 1);
        assert_eq!(ranks["ranks"][0]["guild_rank_name"], "Officer");
        assert!(ranks["ranks"][0]["character_rank"].is_null());
        let (_, body) = send(&admin, "GET", mapped_uri, None).await;
        assert_eq!(body["character"]["guild_rank_name"], "Officer");
        assert_eq!(
            body["character"]["rank"], "alt",
            "a name alone maps nothing"
        );

        let (_, seen) = send(&admin, "GET", format!("/api/v1/guilds/{guild_id}"), None).await;
        assert_eq!(
            seen["guild"]["game_versions"],
            json!(["classicann", "forever"])
        );
        let single: Uuid = sqlx::query_scalar(
            "insert into guilds (name, realm, region, faction) values ('Single', 'smoke', 'eu', 'horde') returning id",
        )
        .fetch_one(&state.db_pool)
        .await
        .expect("guild should insert");
        insert_membership(&state, single, admin.id, "admin").await;
        let single_uri = format!("/api/v1/guilds/{single}");
        let (_, seen) = send(&admin, "GET", single_uri.clone(), None).await;
        assert_eq!(seen["guild"]["game_versions"], json!([]));
        insert_roster_character(&state, single, "forever", None, None).await;
        let (_, seen) = send(
            &admin,
            "PATCH",
            single_uri,
            Some(json!({ "name": "Single game" })),
        )
        .await;
        assert_eq!(seen["guild"]["game_versions"], json!(["forever"]));

        // Deleting: unmanaged records only, and never by someone who cannot manage them.
        let spare = insert_roster_character(&state, guild_id, "classicann", None, None).await;
        let spare_uri = format!("/api/v1/characters/{spare}");
        let (status, _) = send(&raider, "DELETE", spare_uri.clone(), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send(&admin, "DELETE", spare_uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        insert_identity(&state, forever_id).await;
        let (status, body) = send(
            &admin,
            "DELETE",
            format!("/api/v1/characters/{forever_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "character.provider_managed");

        // Releasing: leaders only, and only bindings Battle.net does not confirm.
        let bound =
            insert_roster_character(&state, guild_id, "classicann", Some(raider.id), None).await;
        insert_identity(&state, bound).await;
        let bound_uri = format!("/api/v1/characters/{bound}");
        let owner_uri = format!("{bound_uri}/owner");
        for (user, expected) in [
            (&raider, StatusCode::FORBIDDEN),
            (&applicant, StatusCode::NOT_FOUND),
            (&outsider, StatusCode::NOT_FOUND),
        ] {
            let (status, _) = send(user, "DELETE", owner_uri.clone(), None).await;
            assert_eq!(status, expected);
        }
        let (_, seen) = send(&raider, "GET", bound_uri.clone(), None).await;
        assert_eq!(seen["character"]["can_release_owner"], false);
        let raider_connection = insert_connection(&state, raider.id).await;
        insert_owned(&state, raider_connection, bound).await;
        let (_, seen) = send(&admin, "GET", bound_uri.clone(), None).await;
        assert_eq!(seen["character"]["can_release_owner"], false);
        let (status, body) = send(&admin, "DELETE", owner_uri.clone(), None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "character.ownership_verified");
        // Once it can no longer be rechecked, admins may release it; officers may not.
        sqlx::query("update bnet_connections set reconnect_required = true where id = $1")
            .bind(raider_connection)
            .execute(&state.db_pool)
            .await
            .expect("connection should expire");
        let officer = insert_user_with_session(&state).await;
        insert_membership(&state, guild_id, officer.id, "officer").await;
        for (user, allowed) in [(&officer, false), (&admin, true)] {
            let (_, seen) = send(user, "GET", bound_uri.clone(), None).await;
            assert_eq!(seen["character"]["can_release_owner"], allowed);
        }
        let (status, body) = send(&officer, "DELETE", owner_uri.clone(), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"]["code"], "character.admin_required");
        let (status, released) = send(&admin, "DELETE", owner_uri, None).await;
        assert_eq!(status, StatusCode::OK, "{released}");
        assert!(released["character"]["user_id"].is_null());
        assert_eq!(released["character"]["can_release_owner"], false);
        let still_active: bool = sqlx::query_scalar(
            "select exists (select 1 from bnet_owned_characters where character_id = $1 and active)",
        )
        .bind(bound)
        .fetch_one(&state.db_pool)
        .await
        .expect("ownership should query");
        assert!(
            !still_active,
            "the next verified owner must be able to bind it"
        );
        // A binding no one ever verified can be released by an officer.
        let manual_binding =
            insert_roster_character(&state, guild_id, "classicann", Some(raider.id), None).await;
        let (status, _) = send(
            &officer,
            "DELETE",
            format!("/api/v1/characters/{manual_binding}/owner"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Rejecting an applicant releases manual bindings but keeps verified ownership.
        let manual =
            insert_roster_character(&state, guild_id, "classicann", Some(applicant.id), None).await;
        let verified =
            insert_roster_character(&state, guild_id, "classicann", Some(applicant.id), None).await;
        insert_identity(&state, verified).await;
        let connection = insert_connection(&state, applicant.id).await;
        insert_owned(&state, connection, verified).await;
        let reject_uri = format!("/api/v1/guilds/{guild_id}/members/{}", applicant.id);
        let (status, _) = send(&raider, "DELETE", reject_uri.clone(), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = send(&admin, "DELETE", reject_uri.clone(), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        for (character, owner) in [(manual, None), (verified, Some(applicant.id))] {
            let stored: Option<Uuid> =
                sqlx::query_scalar("select user_id from characters where id = $1")
                    .bind(character)
                    .fetch_one(&state.db_pool)
                    .await
                    .expect("character should exist");
            assert_eq!(stored, owner);
        }
        let (status, _) = send(
            &admin,
            "DELETE",
            format!("/api/v1/guilds/{guild_id}/members/{}", raider.id),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "only applicants can be rejected"
        );

        // Compositions: leaders edit, raiders read.
        let compositions_uri = format!("/api/v1/guilds/{guild_id}/compositions");
        let (status, _) = send(
            &raider,
            "POST",
            compositions_uri.clone(),
            Some(json!({ "game_version": "classicann", "name": "No", "raid_size": 10 })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = send(
            &admin,
            "POST",
            compositions_uri.clone(),
            Some(json!({ "game_version": "classicann", "name": "No", "raid_size": 15 })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, created) = send(
            &admin,
            "POST",
            compositions_uri.clone(),
            Some(json!({ "game_version": "classicann", "name": "Kara", "raid_size": 10 })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        assert_eq!(
            created["composition"]["raids"][0]["slots"]
                .as_array()
                .expect("slots")
                .len(),
            10
        );
        let composition_uri = format!(
            "{compositions_uri}/{}",
            created["composition"]["id"].as_str().expect("id")
        );

        let save = |first: &Uuid, second: Value, revision: i64, raid_size: usize| {
            let mut slots = vec![Value::Null; raid_size];
            slots[0] = json!(first);
            slots[1] = second;
            Some(json!({
                "name": "Kara Tuesday",
                "raid_size": raid_size,
                "revision": revision,
                "raids": [{ "title": "Team A", "slots": slots, "bench": [] }],
            }))
        };

        // A character from the other game version never fits.
        let (status, body) = send(
            &admin,
            "PUT",
            composition_uri.clone(),
            save(&forever_id, Value::Null, 1, 10),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["code"], "composition.invalid_raids");

        // Main and alt share a player label, so only one may be in the raid.
        let (status, _) = send(
            &admin,
            "PUT",
            composition_uri.clone(),
            save(&main_id, json!(alt_id), 1, 10),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = send(
            &raider,
            "PUT",
            composition_uri.clone(),
            save(&main_id, json!(raider_character), 1, 10),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, saved) = send(
            &admin,
            "PUT",
            composition_uri.clone(),
            save(&main_id, json!(raider_character), 1, 10),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        assert_eq!(saved["composition"]["revision"], 2);
        assert_eq!(saved["composition"]["name"], "Kara Tuesday");

        // A flexed spec is saved with the raids; a save without `flex` keeps it.
        let (status, flexed) = send(&admin, "PUT", composition_uri.clone(), {
            let mut body = save(&main_id, json!(raider_character), 2, 10).unwrap();
            body["flex"] = json!({
                main_id.to_string(): { "spec": "Feral", "role": "tank" },
                alt_id.to_string(): { "spec": "Holy", "role": "heal" },
            });
            Some(body)
        })
        .await;
        assert_eq!(status, StatusCode::OK, "{flexed}");
        assert_eq!(
            flexed["composition"]["flex"],
            json!({ main_id.to_string(): { "spec": "Feral", "role": "tank" } }),
            "only placed characters keep a flex"
        );
        let (status, kept) = send(
            &admin,
            "PUT",
            composition_uri.clone(),
            save(&main_id, json!(raider_character), 3, 10),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{kept}");
        assert_eq!(
            kept["composition"]["flex"][main_id.to_string()]["role"],
            "tank"
        );
        let (status, bad) = send(&admin, "PUT", composition_uri.clone(), {
            let mut body = save(&main_id, json!(raider_character), 4, 10).unwrap();
            body["flex"] = json!({ main_id.to_string(): { "spec": "Feral", "role": "bear" } });
            Some(body)
        })
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");

        // A second editor holding the old revision is told to reload, not silently overwritten.
        let (status, stale) = send(
            &admin,
            "PUT",
            composition_uri.clone(),
            save(&alt_id, Value::Null, 1, 10),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(stale["error"]["code"], "composition.revision_conflict");

        // Every supported size saves, and raiders read the result; outsiders and applicants do not.
        for (revision, size) in (4..).zip([20, 25, 40]) {
            let (status, body) = send(
                &admin,
                "PUT",
                composition_uri.clone(),
                save(&main_id, json!(raider_character), revision, size),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        let (status, read) = send(&raider, "GET", composition_uri.clone(), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(read["composition"]["raid_size"], 40);
        let (status, _) = send(&outsider, "GET", composition_uri.clone(), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, listed) = send(
            &raider,
            "GET",
            format!("{compositions_uri}?game_version=forever"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed["compositions"].as_array().expect("list").len(), 0);

        let (status, _) = send(&admin, "DELETE", composition_uri.clone(), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = send(&raider, "GET", composition_uri.clone(), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

#[cfg(test)]
mod warcraftlogs_tests {
    use serde_json::json;

    use crate::{
        config::Config,
        warcraftlogs::{
            client::{WarcraftLogsClient, build_basic_auth_value, extract_graphql_data},
            normalize::normalize_raid_logs,
            queries::{Metric, character_rankings_query},
            raids::raids_for,
        },
    };

    #[test]
    fn warcraftlogs_basic_auth_header_uses_client_credentials() {
        assert_eq!(
            build_basic_auth_value("client", "secret"),
            "Basic Y2xpZW50OnNlY3JldA=="
        );
    }

    #[test]
    fn warcraftlogs_graphql_errors_are_rejected() {
        let error = extract_graphql_data::<serde_json::Value>(json!({
            "errors": [{ "message": "rate limited" }]
        }))
        .expect_err("graphql errors should fail");

        assert!(error.to_string().contains("rate limited"));
    }

    #[test]
    fn warcraftlogs_rankings_query_asks_each_raid_run_by_metric() {
        let (_, raids) = raids_for("classicann").unwrap();
        let query = character_rankings_query(raids, Metric::Dps);
        assert!(query.contains("bt_bosses: encounterRankings(encounterID: 50704, metric: dps)"));
        assert!(
            query.contains("bt_bosses_trash: encounterRankings(encounterID: 50704, metric: wdps)")
        );
        assert!(
            query.contains(
                "hyjal_bosses_trash: encounterRankings(encounterID: 50705, metric: wdps)"
            )
        );

        let (_, raids) = raids_for("forever").unwrap();
        let query = character_rankings_query(raids, Metric::Hps);
        assert_eq!(
            query.matches("encounterRankings").count(),
            1,
            "only Onyxia is ranked yet"
        );
        assert!(
            query.contains("onyxia_healing: encounterRankings(encounterID: 251084, metric: hps)")
        );
    }

    #[actix_web::test]
    #[ignore = "requires real WCL credentials and external Warcraft Logs API access"]
    async fn warcraftlogs_live_rankings_cover_full_black_temple_and_hyjal_runs() {
        dotenvy::dotenv().ok();

        let config = Config::from_env().expect("backend .env should include WCL credentials");
        let http_client = reqwest::Client::builder()
            .user_agent("raid-composition-backend-test/0.1")
            .build()
            .expect("http client");
        let client = WarcraftLogsClient::new(&http_client, &config.warcraftlogs);
        let token = client.access_token().await.expect("WCL token");
        let (site, raids) = raids_for("classicann").unwrap();

        let response = client
            .query_site::<serde_json::Value>(
                site,
                &token,
                &character_rankings_query(raids, Metric::Dps),
                json!({ "name": "Kravá", "serverSlug": "spineshatter", "serverRegion": "eu" }),
            )
            .await
            .expect("WCL rankings response");
        let logs = normalize_raid_logs(&response["characterData"]["character"], raids, Metric::Dps);

        assert!(logs.total_kills > 0);
        assert!(logs.best_performance_average.is_some());
    }
}

#[cfg(test)]
mod battlenet_tests {
    use serde_json::json;
    use sqlx::postgres::PgPoolOptions;

    use crate::{
        battlenet::{
            client::{
                BattleNetClient, build_battlenet_basic_auth_value, build_character_media_url,
                build_character_url, build_oauth_token_url, profile_namespace,
            },
            dto::BattleNetCharacterSummary,
            normalize::normalize_character,
            service::{build_error_snapshot, build_snapshot},
        },
        config::Config,
    };

    const BNET_TEST_CHARACTER_NAME: &str = "Kravá";

    #[test]
    fn battlenet_oauth_and_profile_urls_match_baker_behavior() {
        assert_eq!(
            build_oauth_token_url("eu"),
            "https://eu.battle.net/oauth/token"
        );
        assert_eq!(
            build_battlenet_basic_auth_value("client", "secret"),
            "Basic Y2xpZW50OnNlY3JldA=="
        );
        assert_eq!(profile_namespace("eu", "retail"), "profile-eu");
        assert_eq!(profile_namespace("eu", "classic1x"), "profile-classic1x-eu");
        assert_eq!(profile_namespace("eu", "classic"), "profile-classicann-eu");
        assert_eq!(profile_namespace("us", "classic"), "profile-classicann-us");
        assert_eq!(
            build_character_url("eu", "classic", "Gehennas", BNET_TEST_CHARACTER_NAME),
            "https://eu.api.blizzard.com/profile/wow/character/gehennas/krav%C3%A1?namespace=profile-classicann-eu&locale=en_GB"
        );
        assert_eq!(
            build_character_media_url("eu", "classic", "Gehennas", BNET_TEST_CHARACTER_NAME),
            "https://eu.api.blizzard.com/profile/wow/character/gehennas/krav%C3%A1/character-media?namespace=profile-classicann-eu&locale=en_US"
        );
    }

    #[test]
    fn battlenet_client_uses_call_site_region_for_oauth_profile_and_media() {
        assert_eq!(
            build_oauth_token_url("us"),
            "https://us.battle.net/oauth/token"
        );
        assert_eq!(
            build_character_url("us", "classic", "Atiesh", BNET_TEST_CHARACTER_NAME),
            "https://us.api.blizzard.com/profile/wow/character/atiesh/krav%C3%A1?namespace=profile-classicann-us&locale=en_GB"
        );
        assert_eq!(
            build_character_media_url("us", "classic", "Atiesh", BNET_TEST_CHARACTER_NAME),
            "https://us.api.blizzard.com/profile/wow/character/atiesh/krav%C3%A1/character-media?namespace=profile-classicann-us&locale=en_US"
        );
    }

    #[test]
    fn battlenet_character_profile_and_media_are_normalized() {
        let profile = json!({
            "id": 12345,
            "name": BNET_TEST_CHARACTER_NAME,
            "gender": { "type": "FEMALE", "name": "Female" },
            "faction": { "type": "HORDE", "name": "Horde" },
            "race": { "id": 10, "name": "Blood Elf" },
            "character_class": { "id": 8, "name": "Mage" },
            "active_spec": { "id": 63, "name": "Fire" },
            "realm": { "id": 1, "name": "Gehennas", "slug": "gehennas" },
            "level": 80,
            "average_item_level": 226,
            "equipped_item_level": 224
        });
        let media = json!({
            "assets": [
                { "key": "avatar", "value": "https://example.test/avatar.jpg" },
                { "key": "main-raw", "value": "https://example.test/main.png" }
            ]
        });

        let normalized = normalize_character(&profile, Some(&media), "gehennas", "eu");

        assert_eq!(normalized.character_name, BNET_TEST_CHARACTER_NAME);
        assert_eq!(normalized.realm_slug, "gehennas");
        assert_eq!(normalized.region, "eu");
        assert_eq!(normalized.battlenet_character_id, Some(12345));
        assert_eq!(normalized.race_name.as_deref(), Some("Blood Elf"));
        assert_eq!(normalized.class_name.as_deref(), Some("Mage"));
        assert_eq!(normalized.gender.as_deref(), Some("female"));
        assert_eq!(normalized.faction.as_deref(), Some("horde"));
        assert_eq!(normalized.level, Some(80));
        assert_eq!(normalized.average_item_level, Some(226));
        assert_eq!(normalized.equipped_item_level, Some(224));
        assert_eq!(
            normalized.avatar_url.as_deref(),
            Some("https://example.test/avatar.jpg")
        );
        assert_eq!(
            normalized.main_raw_url.as_deref(),
            Some("https://example.test/main.png")
        );
    }

    #[test]
    fn battlenet_snapshot_uses_normalized_profile_values() {
        let summary = BattleNetCharacterSummary {
            character_name: "Kravá".to_string(),
            realm_slug: "gehennas".to_string(),
            region: "eu".to_string(),
            battlenet_character_id: Some(12345),
            race_id: Some(10),
            race_name: Some("Blood Elf".to_string()),
            class_id: Some(8),
            class_name: Some("Mage".to_string()),
            gender: Some("female".to_string()),
            faction: Some("horde".to_string()),
            level: Some(80),
            active_spec_id: Some(63),
            active_spec_name: Some("Fire".to_string()),
            average_item_level: Some(226),
            equipped_item_level: Some(224),
            avatar_url: Some("https://example.test/avatar.jpg".to_string()),
            main_raw_url: None,
            raw: json!({ "profile": { "id": 12345 }, "media": null }),
        };

        let snapshot = build_snapshot(uuid::Uuid::nil(), summary, None);

        assert_eq!(snapshot.character_id, uuid::Uuid::nil());
        assert_eq!(snapshot.battlenet_character_id, Some(12345));
        assert_eq!(snapshot.race_name.as_deref(), Some("Blood Elf"));
        assert_eq!(snapshot.class_name.as_deref(), Some("Mage"));
        assert_eq!(snapshot.gender.as_deref(), Some("female"));
        assert_eq!(snapshot.faction.as_deref(), Some("horde"));
        assert_eq!(snapshot.error, None);
    }

    #[test]
    fn battlenet_error_snapshot_records_character_not_found() {
        let snapshot = build_error_snapshot(
            uuid::Uuid::nil(),
            BNET_TEST_CHARACTER_NAME,
            "gehennas",
            "eu",
            "Character not found on gehennas-eu",
        );

        assert_eq!(snapshot.character_id, uuid::Uuid::nil());
        assert_eq!(snapshot.battlenet_character_id, None);
        assert_eq!(
            snapshot.error.as_deref(),
            Some("Character not found on gehennas-eu")
        );
        assert_eq!(
            snapshot.raw["characterName"].as_str(),
            Some(BNET_TEST_CHARACTER_NAME)
        );
        assert_eq!(snapshot.raw["realmSlug"].as_str(), Some("gehennas"));
        assert_eq!(snapshot.raw["region"].as_str(), Some("eu"));
    }

    #[actix_web::test]
    #[ignore = "requires real Battle.net credentials and external Blizzard API access"]
    async fn battlenet_live_profile_fetches_krava_from_db_character_data() {
        dotenvy::dotenv().ok();

        let config =
            Config::from_env().expect("backend .env should include Battle.net credentials");
        let db_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&config.database.url())
            .await
            .expect("database should be reachable");
        let (realm_slug, region) = sqlx::query_as::<_, (String, String)>(
            r#"
            select server, region
            from characters
            where lower(name) = lower($1)
              and deleted_at is null
            order by created_at desc
            limit 1
            "#,
        )
        .bind(BNET_TEST_CHARACTER_NAME)
        .fetch_optional(&db_pool)
        .await
        .expect("character lookup should query")
        .expect("Kravá should exist in characters table");

        let http_client = reqwest::Client::builder()
            .user_agent("raid-composition-backend-test/0.1")
            .build()
            .expect("http client");
        let client = BattleNetClient::new(&http_client, &config.battlenet);
        let token = client
            .access_token(&region)
            .await
            .expect("Battle.net token");
        let profile = client
            .character_for_game(
                &token,
                &region,
                "classicann",
                &realm_slug,
                BNET_TEST_CHARACTER_NAME,
            )
            .await
            .expect("Battle.net profile response")
            .expect("Battle.net profile should exist");

        assert_eq!(profile["name"].as_str(), Some(BNET_TEST_CHARACTER_NAME));
    }
}
