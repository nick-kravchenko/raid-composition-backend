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
mod guilds;
mod state;
mod warcraftlogs;

const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const UPSTREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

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
    println!("WCL Zone ID: {:?}", config.warcraftlogs.zone_id);
    println!("WCL Skip Gear: {}", config.warcraftlogs.skip_gear);
    println!("WCL API Delay Ms: {}", config.warcraftlogs.api_delay_ms);
    println!("Battle.net Client ID: {}", config.battlenet.client_id);
    println!(
        "Battle.net Client Secret: {}",
        mask_secret(&config.battlenet.client_secret)
    );
    println!("Battle.net Game Version: {}", config.battlenet.game_version);
    println!("Run DB Seeds: {}", config.seeds.run_db_seeds);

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

    if config.seeds.run_db_seeds {
        println!("Running database seeds...");
        db::run_seeds(&db_pool).await.map_err(|error| {
            eprintln!("Failed to run database seeds: {error}");
            std::io::Error::other(format!("Failed to run database seeds: {error}"))
        })?;
        println!("Database seeds completed.");
    } else {
        println!("Database seeds skipped.");
    }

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

    HttpServer::new(move || {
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
            .wrap(Logger::default())
            .wrap(cors)
            .service(routes::api_v1())
    })
    .bind(("0.0.0.0", app_port))?
    .run()
    .await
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
    async fn deploy_smoke_roster_binding_and_compositions_work_end_to_end() {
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
        let character = |version: &str, name: &str, server: Value, player: Value| {
            json!({
                "game_version": version, "name": name, "region": "eu", "server": server,
                "class": "warrior", "race": "Orc", "spec": "Fury", "role": "melee", "rank": "main",
                "player_name": player,
            })
        };
        let characters_uri = format!("/api/v1/guilds/{guild_id}/characters");

        // An admin adds characters nobody owns yet, in both game versions.
        let (status, unbound_main) = send(
            &admin,
            "POST",
            characters_uri.clone(),
            Some(character(
                "classicann",
                "Unboundmain",
                json!("smoke"),
                json!("Lazykit"),
            )),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{unbound_main}");
        assert!(unbound_main["character"]["user_id"].is_null());
        assert_eq!(unbound_main["character"]["player_name"], "Lazykit");
        let main_id = unbound_main["character"]["id"]
            .as_str()
            .expect("id")
            .to_string();

        let (status, unbound_alt) = send(
            &admin,
            "POST",
            characters_uri.clone(),
            Some(character(
                "classicann",
                "Unboundalt",
                json!("smoke"),
                json!("lazykit "),
            )),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let alt_id = unbound_alt["character"]["id"]
            .as_str()
            .expect("id")
            .to_string();

        // The same name may exist in both versions, and Forever needs no server.
        let (status, forever) = send(
            &admin,
            "POST",
            characters_uri.clone(),
            Some(character(
                "forever",
                "Unboundmain",
                Value::Null,
                Value::Null,
            )),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{forever}");
        let forever_id = forever["character"]["id"].as_str().expect("id").to_string();

        let (status, _) = send(
            &admin,
            "POST",
            characters_uri.clone(),
            Some(character(
                "classicann",
                "unboundMAIN",
                json!("smoke"),
                Value::Null,
            )),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "duplicates are rejected per version"
        );
        let (status, _) = send(
            &admin,
            "POST",
            characters_uri.clone(),
            Some(character(
                "classicann",
                "Noserver",
                Value::Null,
                Value::Null,
            )),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "TBC characters need a server"
        );

        // Raiders add only their own; outsiders and applicants nothing.
        let (status, own) = send(
            &raider,
            "POST",
            characters_uri.clone(),
            Some(character(
                "classicann",
                "Raidermain",
                json!("smoke"),
                json!("Ignored"),
            )),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(own["character"]["user_id"], raider.id.to_string());
        assert!(own["character"]["player_name"].is_null());
        let raider_character = own["character"]["id"].as_str().expect("id").to_string();

        let mut for_someone_else = character("classicann", "Sneaky", json!("smoke"), Value::Null);
        for_someone_else["user_id"] = json!(admin.id);
        let (status, _) = send(
            &raider,
            "POST",
            characters_uri.clone(),
            Some(for_someone_else),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for (user, expected) in [
            (&applicant, StatusCode::FORBIDDEN),
            (&outsider, StatusCode::NOT_FOUND),
        ] {
            let (status, _) = send(
                user,
                "POST",
                characters_uri.clone(),
                Some(character("classicann", "Nope", json!("smoke"), Value::Null)),
            )
            .await;
            assert_eq!(status, expected);
        }

        // Raiders cannot touch characters they do not own, the admin can.
        let main_uri = format!("/api/v1/characters/{main_id}");
        let (status, _) = send(&raider, "DELETE", main_uri.clone(), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let mut edited = character(
            "classicann",
            "Unboundmain",
            json!("smoke"),
            json!("Lazykit"),
        );
        edited["spec"] = json!("Arms");
        let (status, body) = send(&admin, "PUT", main_uri.clone(), Some(edited)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["character"]["spec"], "Arms");

        // Binding: only leaders, only guild members; the unbound label goes away.
        let owner_uri = format!("{main_uri}/owner");
        let bind = |user_id: Uuid| Some(json!({ "user_id": user_id }));
        let (status, _) = send(&raider, "PUT", owner_uri.clone(), bind(raider.id)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send(&admin, "PUT", owner_uri.clone(), bind(outsider.id)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, bound) = send(&admin, "PUT", owner_uri.clone(), bind(applicant.id)).await;
        assert_eq!(status, StatusCode::OK, "{bound}");
        assert_eq!(bound["character"]["user_id"], applicant.id.to_string());
        assert!(bound["character"]["player_name"].is_null());
        let (status, _) = send(&applicant, "GET", main_uri.clone(), None).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the new owner can see their character"
        );

        // Rejecting an applicant keeps the character on the roster, unbound again.
        let reject_uri = format!("/api/v1/guilds/{guild_id}/members/{}", applicant.id);
        let (status, _) = send(&raider, "DELETE", reject_uri.clone(), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = send(&admin, "DELETE", reject_uri.clone(), None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, after_reject) = send(&admin, "GET", main_uri.clone(), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(after_reject["character"]["user_id"].is_null());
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

        // Restore the label so the one-player-per-raid rule below applies to the pair.
        let (status, _) = send(
            &admin,
            "PUT",
            owner_uri.clone(),
            Some(json!({ "user_id": null, "player_name": "Lazykit" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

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

        let save = |first: &str, second: Value, revision: i64, raid_size: usize| {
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
        for (revision, size) in (2..).zip([20, 25, 40]) {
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
    use sqlx::postgres::PgPoolOptions;

    use crate::{
        config::Config,
        warcraftlogs::{
            client::{WarcraftLogsClient, build_basic_auth_value, extract_graphql_data},
            dto::{Actor, CharacterRankingsResponse, ZoneRankingsSummary},
            normalize::normalize_zone_rankings,
            queries::GET_CHARACTER_RANKINGS,
            service::{build_snapshot, find_player_actor_id},
        },
    };

    const WCL_TEST_CHARACTER_NAME: &str = "Kravá";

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
    fn warcraftlogs_character_rankings_decodes_class_id_field() {
        let response = extract_graphql_data::<CharacterRankingsResponse>(json!({
            "data": {
                "characterData": {
                    "character": {
                        "id": 1001,
                        "name": "Kravá",
                        "classID": 8,
                        "server": {
                            "name": "Firemaw",
                            "slug": "firemaw",
                            "region": {
                                "name": "EU",
                                "slug": "EU"
                            }
                        },
                        "zoneRankings": null
                    }
                }
            }
        }))
        .expect("classID should decode");

        assert_eq!(response.character_data.character.unwrap().class_id, 8);
    }

    #[test]
    fn warcraftlogs_zone_rankings_are_normalized_and_sorted() {
        let raw = json!({
            "bestPerformanceAverage": 88.4,
            "medianPerformanceAverage": 72.2,
            "totalKills": 9,
            "rankings": [
                {
                    "encounter": { "id": 3, "name": "Third Boss" },
                    "rankPercent": 91.1,
                    "medianPercent": 73.0,
                    "totalKills": 2,
                    "fastestKill": 123000,
                    "bestAmount": 456.7,
                    "spec": "Fire",
                    "allStars": {
                        "points": 100.5,
                        "rank": "hidden",
                        "rankPercent": 95.0,
                        "total": 1000
                    }
                },
                {
                    "encounter": { "id": 1, "name": "First Boss" },
                    "rankPercent": null,
                    "medianPercent": null,
                    "totalKills": 7,
                    "fastestKill": 89000,
                    "bestAmount": 222.0,
                    "spec": "Fire",
                    "allStars": null
                }
            ]
        });

        let normalized = normalize_zone_rankings(Some(&raw));

        assert_eq!(normalized.best_performance_average, Some(88.4));
        assert_eq!(normalized.median_performance_average, Some(72.2));
        assert_eq!(normalized.total_kills, 9);
        assert_eq!(normalized.rankings[0].encounter_id, 1);
        assert_eq!(normalized.rankings[1].encounter_id, 3);
        assert_eq!(
            normalized.rankings[1].all_stars.as_ref().unwrap().rank,
            None
        );
    }

    #[test]
    fn warcraftlogs_actor_matching_uses_player_type_and_case_insensitive_name() {
        let actors = vec![
            Actor {
                id: 10,
                name: WCL_TEST_CHARACTER_NAME.to_string(),
                r#type: "Pet".to_string(),
            },
            Actor {
                id: 20,
                name: "KRAVÁ".to_string(),
                r#type: "Player".to_string(),
            },
        ];

        assert_eq!(
            find_player_actor_id(&actors, &WCL_TEST_CHARACTER_NAME.to_lowercase()),
            Some(20)
        );
    }

    #[test]
    fn warcraftlogs_snapshot_is_partial_when_gear_fetch_fails() {
        let snapshot = build_snapshot(
            uuid::Uuid::nil(),
            Some(1001),
            json!({ "rankings": [] }),
            ZoneRankingsSummary {
                rankings: Vec::new(),
                best_performance_average: Some(80.0),
                median_performance_average: Some(70.0),
                total_kills: 4,
            },
            None,
            Some("no recent report".to_string()),
            json!({ "character": "raw" }),
        );

        assert_eq!(snapshot.character_id, uuid::Uuid::nil());
        assert_eq!(snapshot.warcraftlogs_character_id, Some(1001));
        assert_eq!(snapshot.best_performance_average, Some(80.0));
        assert_eq!(snapshot.median_performance_average, Some(70.0));
        assert_eq!(snapshot.total_kills, 4);
        assert!(snapshot.partial);
        assert_eq!(snapshot.error.as_deref(), Some("no recent report"));
        assert_eq!(snapshot.gear, None);
    }

    #[actix_web::test]
    #[ignore = "requires real WCL credentials, database access, and external Warcraft Logs API access"]
    async fn warcraftlogs_live_rankings_fetches_krava_from_db_character_data() {
        dotenvy::dotenv().ok();

        let config = Config::from_env().expect("backend .env should include WCL credentials");
        let db_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&config.database.url())
            .await
            .expect("database should be reachable");
        let (server_slug, server_region) = sqlx::query_as::<_, (String, String)>(
            r#"
            select server, region
            from characters
            where lower(name) = lower($1)
              and deleted_at is null
            order by created_at desc
            limit 1
            "#,
        )
        .bind(WCL_TEST_CHARACTER_NAME)
        .fetch_optional(&db_pool)
        .await
        .expect("character lookup should query")
        .expect("Kravá should exist in characters table");
        let http_client = reqwest::Client::builder()
            .user_agent("raid-composition-backend-test/0.1")
            .build()
            .expect("http client");
        let client = WarcraftLogsClient::new(&http_client, &config.warcraftlogs);
        let token = client.access_token().await.expect("WCL token");

        let response = client
            .query::<serde_json::Value>(
                &token,
                GET_CHARACTER_RANKINGS,
                json!({
                    "name": WCL_TEST_CHARACTER_NAME,
                    "serverSlug": server_slug,
                    "serverRegion": server_region,
                    "zoneID": config.warcraftlogs.zone_id,
                }),
            )
            .await
            .expect("WCL rankings response");

        assert_eq!(
            response["characterData"]["character"]["name"].as_str(),
            Some(WCL_TEST_CHARACTER_NAME)
        );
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

        let snapshot = build_snapshot(uuid::Uuid::nil(), summary);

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
            .character(&token, &region, &realm_slug, BNET_TEST_CHARACTER_NAME)
            .await
            .expect("Battle.net profile response")
            .expect("Battle.net profile should exist");

        assert_eq!(profile["name"].as_str(), Some(BNET_TEST_CHARACTER_NAME));
    }
}
