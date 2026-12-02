//! Discord integration against real Postgres. Named `deploy_smoke_*` so CI's
//! `cargo test deploy_smoke -- --ignored` runs them; locally they need the same environment.
use actix_web::{App, cookie::Cookie, http::StatusCode, test, web};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{cleanup, internal};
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
    migrated_state_with(|_| {}).await
}

async fn migrated_state_with(adjust: impl FnOnce(&mut Config)) -> web::Data<AppState> {
    let mut config = Config::from_env().expect("deploy smoke environment should be complete");
    adjust(&mut config);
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
        http_client: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .expect("http client"),
        geoip,
    })
}

/// A random decimal id, so parallel tests never share a server or member.
fn snowflake() -> String {
    let bytes = Uuid::new_v4().as_u128();
    format!(
        "{}",
        (bytes % 9_000_000_000_000_000_000) as u64 + 1_000_000_000_000_000_000
    )
}

fn bearer(state: &AppState) -> (String, String) {
    (
        "Authorization".to_string(),
        format!(
            "Bearer {}",
            String::from_utf8_lossy(&state.config.internal.api_token)
        ),
    )
}

fn member(user_id: &str, nick: Option<&str>) -> Value {
    json!({
        "user_id": user_id,
        "username": format!("user{user_id}"),
        "global_name": format!("Global {user_id}"),
        "avatar": null,
        "bot": false,
        "nick": nick,
        "guild_avatar": null,
        "joined_at": "2026-01-01T00:00:00Z",
    })
}

struct TestUser {
    id: Uuid,
    discord_id: String,
    cookie: Cookie<'static>,
    csrf: String,
}

async fn insert_user(state: &AppState, global_name: &str) -> TestUser {
    let user_id = Uuid::new_v4();
    let discord_id = snowflake();
    let token = Uuid::new_v4().to_string();
    let csrf = Uuid::new_v4().to_string();
    let secret = &state.config.security.session_hmac_secret;
    let pool = &state.db_pool;

    sqlx::query("insert into users (id) values ($1)")
        .bind(user_id)
        .execute(pool)
        .await
        .unwrap();
    let identity: Uuid = sqlx::query_scalar(
        "insert into discord_identities (user_id, discord_user_id) values ($1, $2) returning id",
    )
    .bind(user_id)
    .bind(&discord_id)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into discord_profiles (discord_identity_id, username, global_name) values ($1, $2, $3)",
    )
    .bind(identity)
    .bind(global_name.to_lowercase())
    .bind(global_name)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"
        insert into user_sessions (user_id, token_hash, csrf_token_hash, expires_at)
        values ($1, $2, $3, now() + interval '1 day')
        "#,
    )
    .bind(user_id)
    .bind(crypto::token_hash(secret, HashDomain::Session, &token))
    .bind(crypto::token_hash(secret, HashDomain::Csrf, &csrf))
    .execute(pool)
    .await
    .unwrap();

    TestUser {
        id: user_id,
        discord_id,
        cookie: Cookie::new(state.config.cookie.session_name.clone(), token),
        csrf,
    }
}

async fn insert_guild(state: &AppState) -> Uuid {
    sqlx::query_scalar(
        "insert into guilds (name, realm, region, faction) values ('Discord', 'smoke', 'eu', 'horde') returning id",
    )
    .fetch_one(&state.db_pool)
    .await
    .unwrap()
}

async fn insert_membership(state: &AppState, guild_id: Uuid, user_id: Uuid, role: &str) {
    sqlx::query("insert into guild_memberships (guild_id, user_id, role) values ($1, $2, $3)")
        .bind(guild_id)
        .bind(user_id)
        .bind(role)
        .execute(&state.db_pool)
        .await
        .unwrap();
}

async fn link(state: &AppState, guild_id: Uuid, server: &str, by: Uuid) {
    sqlx::query("insert into discord_servers (discord_guild_id, name, bot_present) values ($1, 'Server', true) on conflict do nothing")
        .bind(server)
        .execute(&state.db_pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into guild_discord_links (guild_id, discord_guild_id, linked_by_user_id) values ($1, $2, $3)",
    )
    .bind(guild_id)
    .bind(server)
    .bind(by)
    .execute(&state.db_pool)
    .await
    .unwrap();
}

async fn left_at_is_set(state: &AppState, server: &str, user: &str) -> bool {
    sqlx::query_scalar(
        "select left_at is not null from discord_server_members where discord_guild_id = $1 and discord_user_id = $2",
    )
    .bind(server)
    .bind(user)
    .fetch_one(&state.db_pool)
    .await
    .unwrap()
}

#[actix_web::test]
async fn public_api_does_not_serve_internal_routes() {
    let app = test::init_service(App::new().service(routes::api_v1())).await;
    for uri in ["/internal/healthz", "/api/v1/internal/healthz"] {
        let response =
            test::call_service(&app, test::TestRequest::get().uri(uri).to_request()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
    }
}

#[actix_web::test]
#[ignore = "requires Postgres and Redis; runs in CI"]
async fn deploy_smoke_discord_internal_api_requires_the_shared_token() {
    let state = migrated_state().await;
    let auth = bearer(&state);
    let app = test::init_service(
        App::new()
            .app_data(state.clone())
            .service(internal::scope()),
    )
    .await;
    let server = snowflake();
    let body = json!({ "name": "Guild Hall", "icon": null, "bot_present": true });

    for header in [None, Some("Bearer wrong-token"), Some("internal-token")] {
        let mut request = test::TestRequest::put()
            .uri(&format!("/internal/v1/discord/servers/{server}"))
            .set_json(&body);
        if let Some(header) = header {
            request = request.insert_header(("Authorization", header));
        }
        let response = test::call_service(&app, request.to_request()).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    let response = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&format!("/internal/v1/discord/servers/{server}"))
            .insert_header(auth.clone())
            .set_json(&body)
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let response = test::call_service(
        &app,
        test::TestRequest::put()
            .uri("/internal/v1/discord/servers/not-a-snowflake")
            .insert_header(auth)
            .set_json(&body)
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[actix_web::test]
#[ignore = "requires Postgres and Redis; runs in CI"]
async fn deploy_smoke_discord_full_sync_marks_absent_members_left_and_spares_live_joins() {
    let state = migrated_state().await;
    let auth = bearer(&state);
    let app = test::init_service(
        App::new()
            .app_data(state.clone())
            .service(internal::scope()),
    )
    .await;
    let server = snowflake();
    let (a, b, c) = (snowflake(), snowflake(), snowflake());
    let sync_uri = format!("/internal/v1/discord/servers/{server}/members/sync");

    // No guild links the server yet: member data is dropped.
    let response = test::call_service(
        &app,
        test::TestRequest::post()
            .uri(&sync_uri)
            .insert_header(auth.clone())
            .set_json(json!({ "sync_id": Uuid::new_v4(), "complete": true, "members": [member(&a, None)] }))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let stored: i64 = sqlx::query_scalar(
        "select count(*) from discord_server_members where discord_guild_id = $1",
    )
    .bind(&server)
    .fetch_one(&state.db_pool)
    .await
    .unwrap();
    assert_eq!(stored, 0);

    let owner = insert_user(&state, "Owner").await;
    let guild_id = insert_guild(&state).await;
    link(&state, guild_id, &server, owner.id).await;

    // First full sync sees A and B, in two chunks.
    let first = Uuid::new_v4();
    for (members, complete) in [
        (vec![member(&a, None)], false),
        (vec![member(&b, None)], true),
    ] {
        let response = test::call_service(
            &app,
            test::TestRequest::post()
                .uri(&sync_uri)
                .insert_header(auth.clone())
                .set_json(json!({ "sync_id": first, "complete": complete, "members": members }))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }
    assert!(!left_at_is_set(&state, &server, &a).await);
    assert!(!left_at_is_set(&state, &server, &b).await);

    // Second sync: A's first chunk, then C joins live mid-sync, then the final empty chunk.
    let second = Uuid::new_v4();
    let response = test::call_service(
        &app,
        test::TestRequest::post()
            .uri(&sync_uri)
            .insert_header(auth.clone())
            .set_json(json!({ "sync_id": second, "complete": false, "members": [member(&a, Some("Roomba"))] }))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    actix_web::rt::time::sleep(std::time::Duration::from_millis(20)).await;
    let response = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&format!(
                "/internal/v1/discord/servers/{server}/members/{c}"
            ))
            .insert_header(auth.clone())
            .set_json(member(&c, None))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let response = test::call_service(
        &app,
        test::TestRequest::post()
            .uri(&sync_uri)
            .insert_header(auth.clone())
            .set_json(json!({ "sync_id": second, "complete": true, "members": [] }))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    assert!(!left_at_is_set(&state, &server, &a).await);
    assert!(left_at_is_set(&state, &server, &b).await, "B was not seen");
    assert!(!left_at_is_set(&state, &server, &c).await, "C joined live");
    let nick: Option<String> = sqlx::query_scalar(
        "select nick from discord_server_members where discord_guild_id = $1 and discord_user_id = $2",
    )
    .bind(&server)
    .bind(&a)
    .fetch_one(&state.db_pool)
    .await
    .unwrap();
    assert_eq!(nick.as_deref(), Some("Roomba"));
    let synced: bool = sqlx::query_scalar(
        "select last_full_sync_at is not null from discord_servers where discord_guild_id = $1",
    )
    .bind(&server)
    .fetch_one(&state.db_pool)
    .await
    .unwrap();
    assert!(synced);

    // B rejoins; then C leaves.
    let response = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&format!(
                "/internal/v1/discord/servers/{server}/members/{b}"
            ))
            .insert_header(auth.clone())
            .set_json(member(&b, None))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!left_at_is_set(&state, &server, &b).await);
    let response = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&format!(
                "/internal/v1/discord/servers/{server}/members/{c}"
            ))
            .insert_header(auth.clone())
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(left_at_is_set(&state, &server, &c).await);

    // The path and body must name the same member.
    let response = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&format!(
                "/internal/v1/discord/servers/{server}/members/{a}"
            ))
            .insert_header(auth)
            .set_json(member(&b, None))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[actix_web::test]
#[ignore = "requires Postgres and Redis; runs in CI"]
async fn deploy_smoke_discord_server_nick_replaces_the_global_name_in_the_linked_guild() {
    let state = migrated_state().await;
    let owner = insert_user(&state, "Cheezy").await;
    let guild_id = insert_guild(&state).await;
    insert_membership(&state, guild_id, owner.id, "admin").await;
    sqlx::query(
        r#"
        insert into characters (guild_id, user_id, name, region, server, class, race, spec, role, rank)
        values ($1, $2, 'Livo Pravo', 'eu', 'smoke', 'warrior', 'Human', 'Fury', 'melee', 'main')
        "#,
    )
    .bind(guild_id)
    .bind(owner.id)
    .execute(&state.db_pool)
    .await
    .unwrap();
    let app =
        test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;

    let names = |body: Value| {
        (
            body["characters"][0]["owner"]["display_name"].clone(),
            body["characters"][0]["owner"]["server_nick"].clone(),
        )
    };
    let get_characters = || {
        test::TestRequest::get()
            .uri(&format!("/api/v1/guilds/{guild_id}/characters"))
            .cookie(owner.cookie.clone())
            .to_request()
    };

    // Not linked: the login profile's global name.
    let body: Value = test::call_and_read_body_json(&app, get_characters()).await;
    assert_eq!(names(body), (json!("Cheezy"), Value::Null));

    // Linked and a member with a nickname: the server nickname.
    let server = snowflake();
    link(&state, guild_id, &server, owner.id).await;
    sqlx::query(
        "insert into discord_server_members (discord_guild_id, discord_user_id, global_name, nick) values ($1, $2, 'Cheezy', 'Roomba')",
    )
    .bind(&server)
    .bind(&owner.discord_id)
    .execute(&state.db_pool)
    .await
    .unwrap();
    let body: Value = test::call_and_read_body_json(&app, get_characters()).await;
    assert_eq!(names(body), (json!("Roomba"), json!("Roomba")));

    let body: Value = test::call_and_read_body_json(
        &app,
        test::TestRequest::get()
            .uri(&format!("/api/v1/guilds/{guild_id}/members"))
            .cookie(owner.cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(body["members"][0]["discord"]["display_name"], "Roomba");
    assert_eq!(body["members"][0]["discord"]["server_nick"], "Roomba");
    assert_eq!(body["members"][0]["discord"]["global_name"], "Cheezy");

    // Left the server: back to the global name.
    sqlx::query("update discord_server_members set left_at = now() where discord_guild_id = $1")
        .bind(&server)
        .execute(&state.db_pool)
        .await
        .unwrap();
    let body: Value = test::call_and_read_body_json(&app, get_characters()).await;
    assert_eq!(names(body), (json!("Cheezy"), Value::Null));
}

#[actix_web::test]
#[ignore = "requires Postgres and Redis; runs in CI"]
async fn deploy_smoke_discord_link_management_is_admin_only_and_state_bound() {
    let state = migrated_state().await;
    let admin = insert_user(&state, "Admin").await;
    let raider = insert_user(&state, "Raider").await;
    let guild_id = insert_guild(&state).await;
    insert_membership(&state, guild_id, admin.id, "admin").await;
    insert_membership(&state, guild_id, raider.id, "raider").await;
    let app =
        test::init_service(App::new().app_data(state.clone()).service(routes::api_v1())).await;
    let post = |uri: String, user: &TestUser| {
        test::TestRequest::post()
            .uri(&uri)
            .cookie(user.cookie.clone())
            .insert_header(("X-CSRF-Token", user.csrf.clone()))
    };

    // Raiders may read the status but not start an install.
    let response = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!("/api/v1/guilds/{guild_id}/discord"))
            .cookie(raider.cookie.clone())
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = test::read_body_json(response).await;
    assert_eq!(body, json!({ "linked": false, "server": null }));
    let response = test::call_service(
        &app,
        post(
            format!("/api/v1/guilds/{guild_id}/discord/install-url"),
            &raider,
        )
        .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // Admin starts an install: a bot-scope URL and a browser-binding cookie carrying the state.
    let response = test::call_service(
        &app,
        post(
            format!("/api/v1/guilds/{guild_id}/discord/install-url"),
            &admin,
        )
        .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response
        .response()
        .cookies()
        .find(|cookie| cookie.name() == "discord_install_state")
        .expect("install should set the state cookie")
        .into_owned();
    let body: Value = test::read_body_json(response).await;
    let url = url::Url::parse(body["url"].as_str().unwrap()).unwrap();
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(query["scope"], "bot applications.commands");
    assert_eq!(query["state"], cookie.value());
    let install_state = cookie.value().to_string();

    // Another browser, or another user, cannot complete it, and does not burn the state.
    let response = test::call_service(
        &app,
        post("/api/v1/discord/install/callback".to_string(), &admin)
            .set_json(json!({ "code": "code", "state": install_state }))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = test::call_service(
        &app,
        post("/api/v1/discord/install/callback".to_string(), &raider)
            .cookie(cookie.clone())
            .set_json(json!({ "code": "code", "state": install_state }))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // The admin cancels on Discord: the state is consumed, so a replay is rejected.
    for expected in ["discord.install_cancelled", "discord.invalid_install_state"] {
        let response = test::call_service(
            &app,
            post("/api/v1/discord/install/callback".to_string(), &admin)
                .cookie(cookie.clone())
                .set_json(json!({ "state": install_state, "error": "access_denied" }))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body: Value = test::read_body_json(response).await;
        assert_eq!(body["error"]["code"], expected);
    }

    // Resync: not linked → 404; raiders may not; admins may (the bot answers are tested apart).
    let resync = format!("/api/v1/guilds/{guild_id}/discord/resync");
    let response = test::call_service(&app, post(resync.clone(), &admin).to_request()).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let server = snowflake();
    link(&state, guild_id, &server, admin.id).await;
    let response = test::call_service(&app, post(resync, &raider).to_request()).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // A second site guild on the same server keeps the server linked after the first unlinks.
    let other_guild = insert_guild(&state).await;
    insert_membership(&state, other_guild, admin.id, "admin").await;
    link(&state, other_guild, &server, admin.id).await;
    let unlink = |guild: Uuid| {
        test::TestRequest::delete()
            .uri(&format!("/api/v1/guilds/{guild}/discord"))
            .cookie(admin.cookie.clone())
            .insert_header(("X-CSRF-Token", admin.csrf.clone()))
            .to_request()
    };
    let unlinked_since = || async {
        sqlx::query_scalar::<_, bool>(
            "select unlinked_since is not null from discord_servers where discord_guild_id = $1",
        )
        .bind(&server)
        .fetch_one(&state.db_pool)
        .await
        .unwrap()
    };
    let response = test::call_service(&app, unlink(guild_id)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!unlinked_since().await);
    let response = test::call_service(&app, unlink(other_guild)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(unlinked_since().await);
}

#[actix_web::test]
#[ignore = "requires Postgres and Redis; runs in CI"]
async fn deploy_smoke_discord_overlapping_syncs_and_bot_removal() {
    let state = migrated_state().await;
    let auth = bearer(&state);
    let app = test::init_service(
        App::new()
            .app_data(state.clone())
            .service(internal::scope()),
    )
    .await;
    let owner = insert_user(&state, "Owner").await;
    let guild_id = insert_guild(&state).await;
    let server = snowflake();
    link(&state, guild_id, &server, owner.id).await;
    let (m1, m2) = (snowflake(), snowflake());
    let sync_uri = format!("/internal/v1/discord/servers/{server}/members/sync");
    let chunk = |sync: Uuid, complete: bool, members: Vec<Value>| {
        test::TestRequest::post()
            .uri(&sync_uri)
            .insert_header(auth.clone())
            .set_json(json!({ "sync_id": sync, "complete": complete, "members": members }))
            .to_request()
    };
    let pause = || actix_web::rt::time::sleep(std::time::Duration::from_millis(20));

    // Sync A sees M1, then sync B starts and sees M1 too, then A sees M2 and completes.
    // B's retag of M1 happened after A started, so A must not mark M1 as left.
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    for request in [
        chunk(a, false, vec![member(&m1, None)]),
        chunk(b, false, vec![member(&m1, None)]),
        chunk(a, true, vec![member(&m2, None)]),
    ] {
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        pause().await;
    }
    assert!(!left_at_is_set(&state, &server, &m1).await);
    assert!(!left_at_is_set(&state, &server, &m2).await);
    let response = test::call_service(&app, chunk(b, true, vec![member(&m2, None)])).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(!left_at_is_set(&state, &server, &m1).await);
    assert!(!left_at_is_set(&state, &server, &m2).await);

    // The bot is removed: nobody can be seen any more, so everyone counts as gone.
    let response = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&format!("/internal/v1/discord/servers/{server}"))
            .insert_header(auth.clone())
            .set_json(json!({ "name": "Server", "icon": null, "bot_present": false }))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(left_at_is_set(&state, &server, &m1).await);
    assert!(left_at_is_set(&state, &server, &m2).await);
}

#[actix_web::test]
#[ignore = "requires Postgres and Redis; runs in CI"]
async fn deploy_smoke_discord_resync_reaches_the_bot_and_gives_back_the_cooldown_when_it_is_down() {
    // A stand-in bot that accepts resync requests carrying the shared token.
    let token = std::env::var("INTERNAL_API_TOKEN").expect("token");
    let expected = format!("Bearer {token}");
    let fake_bot = actix_web::HttpServer::new(move || {
        let expected = expected.clone();
        App::new().route(
            "/internal/v1/servers/{id}/resync",
            web::post().to(move |req: actix_web::HttpRequest| {
                let ok = req
                    .headers()
                    .get("authorization")
                    .is_some_and(|value| value.as_bytes() == expected.as_bytes());
                async move {
                    if ok {
                        actix_web::HttpResponse::Accepted().finish()
                    } else {
                        actix_web::HttpResponse::Unauthorized().finish()
                    }
                }
            }),
        )
    })
    .workers(1)
    .bind(("127.0.0.1", 0))
    .unwrap();
    let address = fake_bot.addrs()[0];
    actix_web::rt::spawn(fake_bot.run());

    let up = migrated_state_with(|config| {
        config.internal.discord_bot_url = format!("http://{address}");
    })
    .await;
    let down = migrated_state_with(|config| {
        config.internal.discord_bot_url = "http://127.0.0.1:9".to_string();
    })
    .await;
    let admin = insert_user(&up, "Admin").await;
    let post = |guild: Uuid| {
        test::TestRequest::post()
            .uri(&format!("/api/v1/guilds/{guild}/discord/resync"))
            .cookie(admin.cookie.clone())
            .insert_header(("X-CSRF-Token", admin.csrf.clone()))
            .to_request()
    };

    let reachable = insert_guild(&up).await;
    insert_membership(&up, reachable, admin.id, "admin").await;
    link(&up, reachable, &snowflake(), admin.id).await;
    let app = test::init_service(App::new().app_data(up).service(routes::api_v1())).await;
    let response = test::call_service(&app, post(reachable)).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let response = test::call_service(&app, post(reachable)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

    let unreachable = insert_guild(&down).await;
    insert_membership(&down, unreachable, admin.id, "admin").await;
    link(&down, unreachable, &snowflake(), admin.id).await;
    let app = test::init_service(App::new().app_data(down).service(routes::api_v1())).await;
    for _ in 0..2 {
        let response = test::call_service(&app, post(unreachable)).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}

#[actix_web::test]
#[ignore = "requires Postgres and Redis; runs in CI"]
async fn deploy_smoke_discord_cleanup_keeps_linked_servers_and_purges_after_thirty_days() {
    let state = migrated_state().await;
    let user = insert_user(&state, "Keeper").await;
    let guild_id = insert_guild(&state).await;
    let pool = &state.db_pool;
    let old = Utc::now() - Duration::days(31);
    let recent = Utc::now() - Duration::days(29);

    let (linked, abandoned, fresh) = (snowflake(), snowflake(), snowflake());
    link(&state, guild_id, &linked, user.id).await;
    sqlx::query("update discord_servers set bot_present = false, created_at = $2 where discord_guild_id = $1")
        .bind(&linked)
        .bind(old)
        .execute(pool)
        .await
        .unwrap();
    for (server, unlinked) in [(&abandoned, old), (&fresh, recent)] {
        sqlx::query("insert into discord_servers (discord_guild_id, name, bot_present, unlinked_since) values ($1, 'S', true, $2)")
            .bind(server)
            .bind(unlinked)
            .execute(pool)
            .await
            .unwrap();
    }
    let (gone, stays) = (snowflake(), snowflake());
    for (user_id, left) in [(&gone, old), (&stays, recent)] {
        sqlx::query("insert into discord_server_members (discord_guild_id, discord_user_id, left_at) values ($1, $2, $3)")
            .bind(&linked)
            .bind(user_id)
            .bind(left)
            .execute(pool)
            .await
            .unwrap();
    }

    // A deleted guild's link is released and its server starts the 30-day clock.
    let deleted_guild = insert_guild(&state).await;
    let orphan = snowflake();
    link(&state, deleted_guild, &orphan, user.id).await;
    sqlx::query("update guilds set deleted_at = now() where id = $1")
        .bind(deleted_guild)
        .execute(pool)
        .await
        .unwrap();

    cleanup::purge(pool).await.unwrap();

    let orphan_unlinked: bool = sqlx::query_scalar(
        "select unlinked_since is not null from discord_servers where discord_guild_id = $1",
    )
    .bind(&orphan)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(orphan_unlinked);

    let exists = |table: &'static str, column: &'static str, id: String| async move {
        sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(format!(
            "select exists(select 1 from {table} where {column} = $1)"
        )))
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
    };
    assert!(exists("discord_servers", "discord_guild_id", linked.clone()).await);
    assert!(!exists("discord_servers", "discord_guild_id", abandoned).await);
    assert!(exists("discord_servers", "discord_guild_id", fresh).await);
    assert!(!exists("discord_server_members", "discord_user_id", gone).await);
    assert!(exists("discord_server_members", "discord_user_id", stays).await);
}
