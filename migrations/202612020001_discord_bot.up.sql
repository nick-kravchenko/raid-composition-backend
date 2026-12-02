-- Discord servers the bot has seen, the site guilds linked to them, and a snapshot of their members.
-- The bot owns none of this: it reports through the internal API and the backend writes.

create table discord_servers (
    discord_guild_id text primary key,
    name text not null,
    icon text null,
    bot_present boolean not null default false,
    bot_joined_at timestamptz null,
    last_full_sync_at timestamptz null,
    -- Set when the last site guild unlinks; cleared on link. Drives the 30-day purge.
    unlinked_since timestamptz null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    constraint discord_servers_id_snowflake check (discord_guild_id ~ '^[0-9]{1,20}$')
);

create table guild_discord_links (
    guild_id uuid primary key references guilds(id) on delete restrict,
    discord_guild_id text not null references discord_servers(discord_guild_id) on delete restrict,
    linked_by_user_id uuid not null references users(id) on delete restrict,
    -- Rate-limits the admin's "Resync now".
    resync_requested_at timestamptz null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now()
);

create index idx_guild_discord_links_server on guild_discord_links(discord_guild_id);

-- Not a foreign key to discord_identities: most members have no site account.
create table discord_server_members (
    discord_guild_id text not null references discord_servers(discord_guild_id) on delete cascade,
    discord_user_id text not null,
    username text null,
    global_name text null,
    avatar text null,
    bot boolean not null default false,
    nick text null,
    guild_avatar text null,
    joined_at timestamptz null,
    left_at timestamptz null,
    last_sync_id uuid null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    primary key (discord_guild_id, discord_user_id),
    constraint discord_server_members_user_snowflake check (discord_user_id ~ '^[0-9]{1,20}$')
);

create index idx_discord_server_members_user
    on discord_server_members(discord_user_id)
    where left_at is null;

create index idx_discord_server_members_left_at
    on discord_server_members(left_at)
    where left_at is not null;

-- When each full member sync started. A sync's final chunk marks as left only members untouched
-- since its own start, so overlapping syncs and live joins never hide present members.
create table discord_sync_runs (
    sync_id uuid primary key,
    discord_guild_id text not null references discord_servers(discord_guild_id) on delete cascade,
    started_at timestamptz not null default now()
);

-- Install (bot authorization) state, bound to the admin's session and the site guild.
create table discord_install_states (
    state_hash text primary key,
    user_id uuid not null references users(id) on delete restrict,
    session_id uuid not null references user_sessions(id) on delete restrict,
    guild_id uuid not null references guilds(id) on delete restrict,
    expires_at timestamptz not null,
    consumed_at timestamptz null,
    created_at timestamptz not null default now()
);

create trigger discord_servers_set_updated_at
before update on discord_servers
for each row execute function set_updated_at();

create trigger guild_discord_links_set_updated_at
before update on guild_discord_links
for each row execute function set_updated_at();

create trigger discord_server_members_set_updated_at
before update on discord_server_members
for each row execute function set_updated_at();
