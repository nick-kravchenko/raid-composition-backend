# Raid Composition Backend

Backend API for a raid composition application. The service is written in Rust with Actix Web, uses PostgreSQL through SQLx, uses Redis for cache/session-ready infrastructure, and implements Discord OAuth authentication with server-side sessions.

## Stack

- Rust 2024 edition
- Actix Web
- SQLx `0.8.6` with PostgreSQL
- Redis with the `redis` Rust crate
- Discord OAuth with HTTP-only server-side sessions
- Docker and Docker Compose for local development
- GitHub Actions for clippy, tests, and Docker image builds

## Project Structure

```text
src/
  main.rs                 # Actix server bootstrap
  config.rs               # Environment-driven application config
  db.rs                   # PostgreSQL connection setup
  auth/                   # Auth service, Discord client, crypto, and GeoIP helpers
  discord/                # Discord server links, bot-facing internal API, member retention
  api/
    routes/               # Versioned route registration
      v1/
        auth/             # Authentication route modules
        health/           # App, PostgreSQL, and Redis health route modules
    error.rs              # Structured JSON API errors
migrations/
  *.sql                   # Embedded SQLx migrations
Dockerfile                # Production image build
local.Dockerfile          # Compose development image with cargo-watch and sqlx-cli
docker-compose.yml        # Local PostgreSQL, Redis, and API services
```

## Configuration

The application reads required configuration from environment variables. During local development, `dotenvy` loads values from `.env` once during startup.

Create your local environment file from the example:

```bash
cp .env.example .env
```

Required variables:

| Variable | Description |
| --- | --- |
| `APP_PORT` | Port the Actix server binds to. Use `8000` with the current Docker Compose setup. |
| `FRONTEND_BASE_URL` | Frontend base URL used for credentialed CORS origin checks. |
| `DB_HOST` | PostgreSQL host. Use `localhost` for native local runs or `postgres` inside Docker Compose. |
| `DB_PORT` | PostgreSQL port. |
| `DB_USER` | PostgreSQL user. |
| `DB_PASSWORD` | PostgreSQL password. |
| `DB_NAME` | PostgreSQL database name. |
| `REDIS_HOST` | Redis host. Use `localhost` for native local runs or `redis` inside Docker Compose. The Compose API container overrides this to `redis`. |
| `REDIS_PORT` | Redis port. |
| `REDIS_PASSWORD` | Redis password. Redis starts with `--requirepass`; Docker Compose defaults this to `password` if unset. |
| `DISCORD_CLIENT_ID` | Discord OAuth application client ID. |
| `DISCORD_CLIENT_SECRET` | Discord OAuth application client secret. |
| `DISCORD_REDIRECT_URL` | Exact Discord OAuth redirect URL sent during authorization and token exchange. |
| `DISCORD_TOKEN_ENCRYPTION_KEY` | 32-byte Discord token encryption key, encoded as hex, standard base64, or unpadded URL-safe base64. |
| `SESSION_HMAC_SECRET` | Secret used to HMAC session, CSRF, and OAuth state tokens. Must be at least 32 bytes. |
| `INTERNAL_API_TOKEN` | Bearer token shared with the Discord bot for the internal API. Must be at least 32 bytes. |
| `GEOIP_DATABASE_PATH` | Path to a MaxMind GeoLite2 City `.mmdb` file. Missing files disable GeoIP lookup without failing startup. |
| `COOKIE_DOMAIN` | Cookie domain for auth/session cookies. |
| `WCL_CLIENT_ID` | Warcraft Logs API client ID. |
| `WCL_CLIENT_SECRET` | Warcraft Logs API client secret. |
| `BNET_CLIENT_ID` | Battle.net API client ID. |
| `BNET_CLIENT_SECRET` | Battle.net API client secret. |

Optional cookie variables:

| Variable | Default | Description |
| --- | --- | --- |
| `COOKIE_SECURE` | `true` | Whether auth cookies require HTTPS. Use `false` for local plain HTTP. |
| `COOKIE_SAME_SITE` | `Lax` | Cookie SameSite policy: `Lax`, `Strict`, or `None`. |
| `SESSION_COOKIE_NAME` | `session` | HTTP-only session cookie name. |
| `CSRF_COOKIE_NAME` | `csrf` | Readable CSRF cookie name. |

Optional Warcraft Logs variables:

| Variable | Default | Description |
| --- | --- | --- |
| `WCL_OAUTH_TOKEN_URL` | `https://www.warcraftlogs.com/oauth/token` | Warcraft Logs OAuth client-credentials token URL. |
| `WCL_ENDPOINT` | `https://fresh.warcraftlogs.com/api/v2/client` | Warcraft Logs v2 GraphQL client endpoint. |
| `WCL_ZONE_ID` | unset | Optional zone ID used to filter character rankings. |
| `WCL_SKIP_GEAR` | `false` | Set to `true` to skip CombatantInfo gear fetching during refresh. |
| `WCL_API_DELAY_MS` | `300` | Delay between Warcraft Logs API calls within one refresh. |

Optional Battle.net variables:

| Variable | Default | Description |
| --- | --- | --- |
| `BNET_REDIRECT_URL` | `http://localhost:4200/auth/battlenet/callback` | OAuth callback. Must match a redirect URL registered on the Battle.net client exactly; set it outside local development. |
| `BNET_SYNC_INTERVAL_SECONDS` | `21600` | Interval between successful account and roster refreshes. |
| `BNET_SYNC_POLL_SECONDS` | `15` | How often an idle worker looks for due refreshes. |
| `BNET_SYNC_CONCURRENCY` | `2` | Refresh workers per API process (1-16). |

Optional Discord bot variables:

| Variable | Default | Description |
| --- | --- | --- |
| `INTERNAL_PORT` | `8001` | Port of the internal listener that serves only `/internal/*` to the Discord bot. Never expose it through an ingress or edge proxy. |
| `DISCORD_BOT_INTERNAL_URL` | `http://raid-composition-discord-bot:8090` | Base URL of the bot's internal API, used to request member resyncs. |
| `DISCORD_INSTALL_REDIRECT_URL` | `${FRONTEND_BASE_URL}/discord/install/callback` | Where Discord returns after the bot is added to a server. Must be registered on the Discord application. |

Optional logging variables:

| Variable | Default | Description |
| --- | --- | --- |
| `RUST_LOG` | `info` | `env_logger` filter for request and library logs. |

Battle.net and Warcraft Logs refreshes read the character's `server` and `region` from the database row. There are no separate realm or region environment variables for those refresh paths.

The API requires every required variable above to be present, non-empty, and valid at startup. Ports must be non-zero `u16` values. Missing, malformed, or weak auth configuration stops the server before it binds an HTTP port.

The application runtime uses the `DB_*` variables above and does not require `DATABASE_URL`. `DATABASE_URL` is only needed when running manual SQLx CLI commands.

Example Docker Compose-oriented values:

```env
APP_PORT=8000
FRONTEND_BASE_URL=http://localhost:4200

DB_HOST=postgres
DB_PORT=5432
DB_USER=user
DB_PASSWORD=password
DB_NAME=app_db

REDIS_HOST=redis
REDIS_PORT=6379
REDIS_PASSWORD=password

DISCORD_CLIENT_ID=your_discord_client_id
DISCORD_CLIENT_SECRET=your_discord_client_secret
DISCORD_REDIRECT_URL=http://localhost:4200/auth/discord/callback
DISCORD_TOKEN_ENCRYPTION_KEY=0000000000000000000000000000000000000000000000000000000000000000
SESSION_HMAC_SECRET=replace-with-at-least-32-random-bytes
INTERNAL_API_TOKEN=replace-with-at-least-32-random-bytes
GEOIP_DATABASE_PATH=/app/local/GeoLite2-City.mmdb

COOKIE_DOMAIN=localhost
COOKIE_SECURE=false
COOKIE_SAME_SITE=Lax

WCL_CLIENT_ID=your_warcraftlogs_client_id
WCL_CLIENT_SECRET=your_warcraftlogs_client_secret

BNET_CLIENT_ID=your_battlenet_client_id
BNET_CLIENT_SECRET=your_battlenet_client_secret
```

Generate local development secrets with:

```bash
openssl rand -hex 32
```

Use a different generated value for `DISCORD_TOKEN_ENCRYPTION_KEY`, `SESSION_HMAC_SECRET` and `INTERNAL_API_TOKEN`.

## Running Locally

Start PostgreSQL and Redis with Docker Compose:

```bash
docker compose up postgres redis
```

Use `DB_HOST=localhost` and `REDIS_HOST=localhost` in `.env` when running the API directly on the host. Keep `REDIS_PASSWORD` aligned with the password used by the Redis container, then start the server:

```bash
cargo run
```

The API connects to PostgreSQL, runs embedded SQLx migrations, creates the Redis client, then binds to `0.0.0.0:${APP_PORT}`. If migrations fail, startup stops before the HTTP port is bound.

GeoIP lookup is best-effort. To enable it locally, download a MaxMind GeoLite2 City database and set `GEOIP_DATABASE_PATH` to the `.mmdb` file path visible to the API process. If the file is missing, GeoIP is disabled and location fields remain `null`.

## Battle.net Imports

A new installation needs configuration and migrations only; there are no seeds. Users sign in with Discord, connect Battle.net (`openid wow.profile` scope) and import a guild they lead.

- Supported: EU TBC Anniversary (`classicann`) and WoW Forever (`forever`).
- Importing requires a fresh Battle.net confirmation that the user owns a character at in-game guild rank 0 or 1.
- Importing attaches the importer's own site guild when they are its manually assigned admin and name, realm and faction match, so its roster and compositions stay in place. For WoW Forever, which has no realms, the site guild must already have Forever characters or compositions. Several matches are rejected as ambiguous. Otherwise a new site guild is created and matching characters move to it; compositions in their previous site guild then lose them.
- Complete rosters set site roles: ranks 0 and 1 become `admin`, others `raider`. Roles granted on the site are stored separately and never overwritten. Incomplete or failed refreshes change no access. Once a Battle.net login expires it can no longer raise access, only keep or lower it, until the user reconnects.
- Roster refreshes read each member's talents and set spec and role from the tree with the most points in the active group, unless they were chosen by hand. Characters without readable talents, or with a tie, keep their spec. Feral druids start as melee.
- A character is main or alt by its manual override, else by the guild's mapping of its in-game rank, else alt. Roster refreshes apply mappings and never change overrides.
- Refreshes are PostgreSQL-backed jobs with expiring leases, so several API processes can run and restarts resume due work. Failures back off from 30 seconds to one hour and honor `Retry-After`.
- `reconnect_required` stops account refreshes until the user connects again. `partial` means some records were skipped.
- Skipped records conflict with existing data: duplicate legacy characters, or a character bound to another user. They are never merged or reassigned automatically. Guild leaders can release a wrong manual binding from the roster, and admins an owner whose Battle.net login has expired; resolve duplicates in the database. Then retry.
- Rolling back the migrations is refused while imported characters still have an unset spec or role.

## Running With Docker Compose

Run the API, PostgreSQL, and Redis together:

```bash
docker compose up --build
```

The local Docker image uses `cargo-watch`. Changes under `src/` are synced into the container. Dependency or manifest changes in `Cargo.toml` require rebuilding/recreating the API container so the container sees the updated manifest and lockfile:

```bash
docker compose up -d --build api
```

Environment changes in `.env` require recreating the container, not just restarting it:

```bash
docker compose up -d --force-recreate api
```

With the current `docker-compose.yml`, keep `APP_PORT=8000` in `.env` because the API service exposes container port `8000`. Redis is exposed on `${REDIS_PORT:-6379}` and requires `REDIS_PASSWORD` for clients. Compose still uses shell defaults for local infrastructure convenience, but the API runtime itself requires explicit environment values.

`docker-compose.yml` builds the API from `local.Dockerfile`. The local image includes `cargo-watch` for the development loop and `sqlx-cli` for migration commands. The production `Dockerfile` is separate and builds a locked release binary for a minimal runtime image.

## Database Migrations

SQLx migrations are embedded into the application binary and run automatically on every API startup. Startup order is PostgreSQL pool creation, migration execution, Redis client creation, then HTTP server bind. If migration execution fails, startup stops with `Failed to run database migrations` and the HTTP server does not bind.

Migration files live in `migrations/`. Existing migrations may be single `.sql` files. For new schema changes, prefer reversible `.up.sql` and `.down.sql` pairs:

```text
migrations/
  20260430120000_create_some_table.up.sql
  20260430120000_create_some_table.down.sql
```

Do not edit migrations after they have been applied in a shared environment. SQLx records checksums, so changing applied files can create version or checksum conflicts. Treat a migration as irreversible if it destroys data, transforms data non-bijectively, depends on external state, or would require guessing to revert. Irreversible migrations must include a `.down.sql` file that fails explicitly with a clear reason.

Migration file changes are not watched by Docker Compose. Restart or rebuild the API container after adding or changing migrations so the embedded migration set is compiled into the binary.

### Docker Compose SQLx CLI

The local API image includes `sqlx-cli` pinned to the same SQLx version used by the application. Use the Docker network host name `postgres` for CLI commands run through Compose:

```bash
export DATABASE_URL=postgres://user:password@postgres:5432/app_db

docker compose run --rm -e DATABASE_URL api sqlx migrate add -r create_some_table
docker compose run --rm -e DATABASE_URL api sqlx migrate run
docker compose run --rm -e DATABASE_URL api sqlx migrate revert
```

The `-r` flag creates the required reversible `.up.sql` and `.down.sql` files. `DATABASE_URL` is passed to the one-off container for SQLx CLI use only; the application runtime still reads `DB_HOST`, `DB_PORT`, `DB_USER`, `DB_PASSWORD`, and `DB_NAME`.

### Host SQLx CLI

Host CLI usage is optional. Install the matching CLI version with PostgreSQL support:

```bash
cargo install sqlx-cli --version 0.9.0 --no-default-features --features postgres
```

Use `localhost` for the database host when running SQLx from the host against the Compose PostgreSQL port mapping:

```bash
export DATABASE_URL=postgres://user:password@localhost:5432/app_db

sqlx migrate add -r create_some_table
sqlx migrate run
sqlx migrate revert
```

## API Endpoints

Base path: `/api/v1`

| Method | Path | Status |
| --- | --- | --- |
| `GET` | `/auth/discord/url` | Creates a server-side OAuth state and returns a Discord OAuth authorization URL. |
| `POST` | `/auth/discord/callback` | Exchanges Discord code, stores identity/profile/encrypted tokens, creates session and CSRF cookies, and returns `204 No Content`. |
| `GET` | `/auth/session` | Returns the current authenticated user and session. |
| `GET` | `/auth/sessions` | Lists active sessions for the current user. |
| `POST` | `/auth/logout` | Revokes the current session and clears auth cookies. |
| `POST` | `/auth/logout-all-other-sessions` | Revokes all active sessions except the current session. |
| `DELETE` | `/auth/sessions/{session_id}` | Revokes another active session owned by the current user. |
| `GET` | `/auth/csrf` | Refreshes the readable CSRF cookie for the current session. |
| `GET` | `/auth/battlenet` | Returns Battle.net connection and per-game import status. |
| `POST` | `/auth/battlenet/url` | Starts Battle.net linking. Requires CSRF. |
| `POST` | `/auth/battlenet/callback` | Completes linking and queues character imports. Requires CSRF. |
| `POST` | `/auth/battlenet/sync` | Queues a character refresh. Requires CSRF. |
| `GET` | `/guilds/discovery` | Lists guilds found through the user's verified characters. |
| `POST` | `/guilds/discovery/sync` | Queues a discovery refresh. Requires CSRF. |
| `POST` | `/guilds/import` | Imports a discovered guild and its full roster. Requires CSRF and in-game rank 0 or 1. |
| `GET` | `/guilds/{guild_id}/sync` | Returns roster refresh status. Requires roster access. |
| `POST` | `/guilds/{guild_id}/sync` | Queues a roster refresh. Requires CSRF and guild management. |
| `GET` | `/guilds` | Lists active guilds where the current user has membership. |
| `GET` | `/guilds/by-code/{code}` | Returns the guild a short link code names, for members only. Guild responses carry `code`; compositions carry `number`, unique within their guild and never reused. |
| `GET` | `/guilds/{guild_id}/compositions/by-number/{number}` | Returns the composition a short link number names, for roster members. |
| `GET` | `/guilds/{guild_id}` | Returns an active guild where the current user has membership. |
| `PUT` | `/guilds/{guild_id}/select` | Keeps the guild with the account as the one the app shows; any member may pick it. `GET /auth/session` returns it as `user.selected_guild` (`id`, `code`) while the user is still a member. |
| `PATCH` | `/guilds/{guild_id}` | Updates a guild. Requires guild admin membership. |
| `DELETE` | `/guilds/{guild_id}` | Soft-deletes a guild. Requires guild admin membership. |
| `GET` | `/guilds/{guild_id}/members` | Lists members for a guild where the current user has membership. |
| `PATCH` | `/guilds/{guild_id}/members/{user_id}` | Promotes an applicant to raider or officer. Requires guild admin membership. |
| `GET` | `/guilds/{guild_id}/rank-mappings` | Lists in-game ranks per game with their entered names and main/alt mapping. Requires guild management. |
| `PUT` | `/guilds/{guild_id}/rank-mappings` | Replaces one game's rank names and mapping and re-ranks its roster. Requires CSRF and guild management. |
| `PUT` | `/characters/{character_id}` | Updates `spec`, `role`, `rank` and, while unowned, `player_name`. An empty `spec` with role `unknown` follows the imported talents. `rank` is `main` or `alt` to override the guild's mapping, or `auto` to follow it. Identity fields are ignored. |
| `DELETE` | `/characters/{character_id}/owner` | Releases an owner that Battle.net does not currently confirm. Requires CSRF and guild management; guild admin if the owner was verified earlier. |
| `DELETE` | `/characters/{character_id}` | Deletes a legacy character. Returns `409` for imported ones. |
| `POST` | `/characters/{character_id}/warcraftlogs/refresh` | Refreshes the authenticated user's Warcraft Logs snapshot for a character. Requires CSRF. |
| `POST` | `/characters/{character_id}/battlenet/refresh` | Refreshes the authenticated user's Battle.net snapshot for a character. Requires CSRF. |
| `GET` | `/health` | Checks application liveness. |
| `GET` | `/health/postgres` | Checks PostgreSQL connectivity with `SELECT 1`. |
| `GET` | `/health/redis` | Checks Redis connectivity with an authenticated `PING`. |
| `GET` | `/guilds/{guild_id}/discord` | Returns the linked Discord server (name, icon, bot presence, member count, last full sync). Any member. |
| `POST` | `/guilds/{guild_id}/discord/install-url` | Starts adding the bot to a Discord server. Requires CSRF and guild admin. |
| `POST` | `/discord/install/callback` | Completes the install from the frontend callback and links the server. Requires CSRF, the browser that started it and guild admin. |
| `POST` | `/guilds/{guild_id}/discord/resync` | Asks the bot for a full member sync; `429` within five minutes of the last. Requires CSRF and guild admin. |
| `DELETE` | `/guilds/{guild_id}/discord` | Unlinks the server. Other guilds on the same server keep their link. Requires CSRF and guild admin. |

Internal API (separate `INTERNAL_PORT` listener, `Authorization: Bearer $INTERNAL_API_TOKEN`), used only by the Discord bot:

| Method | Path | Status |
| --- | --- | --- |
| `GET` | `/internal/healthz` | Liveness of the internal listener. |
| `PUT` | `/internal/v1/discord/servers/{discord_guild_id}` | Upserts server name, icon and whether the bot is present. |
| `POST` | `/internal/v1/discord/servers/{discord_guild_id}/members/sync` | One chunk (up to 1000 members) of a full sync: `{ sync_id, complete, members }`. The `complete` chunk marks members the sync did not see as left. |
| `PUT` | `/internal/v1/discord/servers/{discord_guild_id}/members/{discord_user_id}` | Upserts one member from a gateway event. |
| `DELETE` | `/internal/v1/discord/servers/{discord_guild_id}/members/{discord_user_id}` | Marks one member as left. |

Member data is stored only for servers a live guild links to; reports for other servers are acknowledged and dropped. When the bot is removed, every member of that server counts as gone. Servers no guild has used for 30 days (including guilds that were deleted), and members who left more than 30 days ago, are deleted.

Guild update payloads use `name`, `realm`, `region`, and `faction`. Guilds and characters cannot be created manually: `POST /guilds`, `POST /guilds/{guild_id}/characters`, its `lookup`, and `PUT /characters/{character_id}/owner` were removed in favor of `POST /guilds/import`.

Single-guild responses include the guild's active invite URL only when the requesting member is an `admin` or `officer`:

```json
{
  "guild": {
    "id": "00000000-0000-0000-0000-000000000000",
    "name": "Raid Team",
    "realm": "Draenor",
    "region": "eu",
    "faction": "horde",
    "invite_url": "http://localhost:4200/guild-invites/invite-code",
    "membership_role": "admin"
  }
}
```

`GET /guilds/{guild_id}/members` includes Discord identity data for each member. When the guild is linked to a Discord server, `display_name` is the member's nickname there, falling back to the global name and username; character owners get the same `display_name` and `server_nick`:

```json
{
  "members": [
    {
      "user_id": "00000000-0000-0000-0000-000000000000",
      "role": "raider",
      "discord": {
        "id": "123456789",
        "username": "discord_name",
        "global_name": "Display Name",
        "server_nick": "Raid Leader",
        "display_name": "Raid Leader",
        "avatar_url": "https://cdn.discordapp.com/avatars/123456789/avatar.png?size=128"
      }
    }
  ]
}
```

Example:

```bash
curl http://localhost:8000/api/v1/auth/discord/url
curl http://localhost:8000/api/v1/health
curl http://localhost:8000/api/v1/health/postgres
curl http://localhost:8000/api/v1/health/redis
```

Authenticated mutating requests use cookie authentication and require the readable CSRF cookie value in the `X-CSRF-Token` header. Frontend requests must include credentials:

```ts
fetch("http://localhost:8000/api/v1/auth/logout", {
  method: "POST",
  credentials: "include",
  headers: { "X-CSRF-Token": csrfToken },
});
```

## Development Commands

```bash
cargo check
cargo test --workspace --locked --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
docker compose build api
```

## Docker Images

`Dockerfile` builds a locked release binary in a Rust Alpine builder image and copies it into a `scratch` runtime image.

The production runtime image does not include `sqlx-cli` or migration files on disk. Migrations are embedded during the builder stage while `migrations/` is present in the build context, so the final image can remain `FROM scratch`.

Production also runs migrations on startup from the application binary. For future multi-replica Kubernetes deployments, this may move to a dedicated pre-deploy step or Kubernetes Job before application pods roll out.

The GitHub Actions workflow runs on pushes and pull requests to `master`, plus published GitHub releases. It performs clippy and tests, builds the production Docker image for `linux/amd64`, and publishes to GHCR and Docker Hub when publishing is allowed:

- Pushes to `master` publish `latest`, `edge-master`, and `sha-*` tags.
- Published releases require a `vMAJOR.MINOR.PATCH` or `MAJOR.MINOR.PATCH` tag and publish semver tags.
- Pull requests from the same repository publish temporary `pr-*` tags.
- Closed same-repository pull requests trigger cleanup of the temporary PR image tags.

The Docker build enables provenance and SBOM output. Docker Scout reports high vulnerabilities and fails the workflow on critical vulnerabilities for published images.

## Current Notes

- Database and Redis dependencies are initialized during startup and injected into routes through shared application state.
- Health endpoints use the shared PostgreSQL pool and Redis client.
- Auth sessions are durable in PostgreSQL. Redis is available in application state for future session caching but is not used as the session source of truth yet.
- Discord OAuth requests the `identify` scope only. Email login, passwords, roles, and permissions are not implemented.
- GeoIP lookup is optional. Missing local MaxMind databases leave session location fields as `null`.
