create table guild_invites (
    id uuid primary key default gen_random_uuid(),
    guild_id uuid not null references guilds(id) on delete restrict,
    code text not null,
    created_by_user_id uuid not null references users(id) on delete restrict,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    revoked_at timestamptz null,
    constraint guild_invites_code_not_blank check (length(trim(code)) > 0)
);

create unique index idx_guild_invites_active_code
    on guild_invites(code)
    where revoked_at is null;

create index idx_guild_invites_guild_id
    on guild_invites(guild_id)
    where revoked_at is null;

create trigger guild_invites_set_updated_at
before update on guild_invites
for each row execute function set_updated_at();
