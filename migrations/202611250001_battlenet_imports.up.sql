-- Provider identity is deliberately separate from mutable guild membership and display names.
create table bnet_connections (
    id uuid primary key default gen_random_uuid(),
    user_id uuid not null unique references users(id) on delete restrict,
    provider_subject text not null unique check (length(trim(provider_subject)) > 0),
    battletag text null,
    encrypted_access_token text not null,
    encrypted_refresh_token text null,
    token_expires_at timestamptz not null,
    generation uuid not null default gen_random_uuid(),
    reconnect_required boolean not null default false,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now()
);

create table bnet_oauth_states (
    state_hash text primary key,
    user_id uuid not null references users(id) on delete restrict,
    session_id uuid not null references user_sessions(id) on delete restrict,
    expires_at timestamptz not null,
    consumed_at timestamptz null,
    created_at timestamptz not null default now()
);

create table bnet_character_identities (
    character_id uuid primary key references characters(id) on delete restrict,
    region text not null check (region = 'eu'),
    game_version text not null check (game_version in ('classicann', 'forever')),
    provider_id bigint not null check (provider_id > 0),
    slug text not null check (length(trim(slug)) > 0),
    surname text null,
    realm_slug text null,
    observed_at timestamptz not null default now(),
    unique (region, game_version, provider_id)
);

create table bnet_guilds (
    id uuid primary key default gen_random_uuid(),
    guild_id uuid not null references guilds(id) on delete restrict,
    region text not null check (region = 'eu'),
    game_version text not null check (game_version in ('classicann', 'forever')),
    provider_id bigint not null check (provider_id > 0),
    slug text not null check (length(trim(slug)) > 0),
    realm_slug text null,
    name text not null,
    observed_at timestamptz not null default now(),
    unique (region, game_version, provider_id),
    unique (guild_id, game_version)
);

create table bnet_roster_members (
    bnet_guild_id uuid not null references bnet_guilds(id) on delete restrict,
    character_id uuid not null references characters(id) on delete restrict,
    guild_rank integer not null check (guild_rank >= 0),
    guild_rank_name text null,
    active boolean not null default true,
    observed_at timestamptz not null default now(),
    primary key (bnet_guild_id, character_id)
);
create unique index bnet_one_active_guild_per_character on bnet_roster_members(character_id) where active;

create table bnet_owned_characters (
    connection_id uuid not null references bnet_connections(id) on delete restrict,
    character_id uuid not null references characters(id) on delete restrict,
    connection_generation uuid not null,
    active boolean not null default true,
    observed_at timestamptz not null default now(),
    primary key (connection_id, character_id)
);
create unique index bnet_one_active_owner on bnet_owned_characters(character_id) where active;

create table bnet_discoveries (
    id uuid primary key default gen_random_uuid(),
    connection_id uuid not null references bnet_connections(id) on delete restrict,
    character_id uuid not null references characters(id) on delete restrict,
    game_version text not null check (game_version in ('classicann', 'forever')),
    provider_guild_id bigint not null check (provider_guild_id > 0),
    guild_slug text not null,
    guild_name text not null,
    realm_slug text null,
    guild_rank integer null check (guild_rank >= 0),
    faction text null,
    observed_at timestamptz not null default now(),
    unique (connection_id, character_id, game_version, provider_guild_id)
);

create table bnet_sync_targets (
    id uuid primary key default gen_random_uuid(),
    connection_id uuid null references bnet_connections(id) on delete restrict,
    bnet_guild_id uuid null references bnet_guilds(id) on delete restrict,
    game_version text not null check (game_version in ('classicann', 'forever')),
    state text not null default 'queued' check (state in ('queued', 'running', 'succeeded', 'partial', 'failed', 'reconnect_required')),
    next_run_at timestamptz not null default now(),
    last_started_at timestamptz null,
    last_success_at timestamptz null,
    last_finished_at timestamptz null,
    error_code text null,
    imported_count integer not null default 0 check (imported_count >= 0),
    failed_count integer not null default 0 check (failed_count >= 0),
    attempts integer not null default 0 check (attempts >= 0),
    lease_token uuid null,
    lease_expires_at timestamptz null,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    check ((connection_id is not null)::integer + (bnet_guild_id is not null)::integer = 1),
    check ((lease_token is null) = (lease_expires_at is null)),
    check ((state = 'running') = (lease_token is not null)),
    unique (connection_id, game_version),
    unique (bnet_guild_id, game_version)
);
create index bnet_sync_due on bnet_sync_targets(next_run_at) where state <> 'reconnect_required';

alter table characters drop constraint characters_role_valid;
alter table characters add constraint characters_role_valid check (role in ('tank', 'heal', 'melee', 'ranged', 'unknown'));

-- Existing explicit grants remain manual. Imported roles can subsequently change independently.
alter table guild_memberships add column manual_role text null;
alter table guild_memberships add column provider_role text null;
update guild_memberships set manual_role = role;
alter table guild_memberships add constraint guild_memberships_manual_role_valid check (manual_role in ('applicant', 'raider', 'officer', 'admin'));
alter table guild_memberships add constraint guild_memberships_provider_role_valid check (provider_role in ('raider', 'admin'));

-- Effective role stays in the original column so every existing SQL authorization path agrees.
create function bnet_effective_guild_role(manual_role text, provider_role text) returns text
language sql immutable as $$
    select case
        when manual_role = 'admin' or provider_role = 'admin' then 'admin'
        when manual_role = 'officer' then 'officer'
        when manual_role = 'raider' or provider_role = 'raider' then 'raider'
        else 'applicant'
    end
$$;

create function bnet_membership_provenance() returns trigger language plpgsql as $$
begin
    if tg_op = 'INSERT' and new.manual_role is null and new.provider_role is null then
        new.manual_role := new.role;
    elsif tg_op = 'UPDATE' and new.role is distinct from old.role
        and new.manual_role is not distinct from old.manual_role
        and new.provider_role is not distinct from old.provider_role then
        -- Existing explicit role-edit endpoints create a manual grant.
        new.manual_role := new.role;
    end if;
    new.role := bnet_effective_guild_role(new.manual_role, new.provider_role);
    return new;
end
$$;
create trigger guild_memberships_provenance before insert or update on guild_memberships
for each row execute function bnet_membership_provenance();
