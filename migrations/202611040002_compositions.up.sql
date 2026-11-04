create table compositions (
    id uuid primary key default gen_random_uuid(),
    guild_id uuid not null references guilds(id) on delete restrict,
    game_version text not null,
    name text not null,
    raid_size integer not null,
    raids jsonb not null default '[]',
    revision integer not null default 1,
    created_by_user_id uuid not null references users(id) on delete restrict,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    deleted_at timestamptz null,
    constraint compositions_game_version_valid check (game_version in ('classicann', 'forever')),
    constraint compositions_name_not_blank check (length(trim(name)) > 0),
    constraint compositions_raid_size_valid check (raid_size in (10, 20, 25, 40))
);

create index idx_compositions_guild_id
    on compositions(guild_id, created_at desc)
    where deleted_at is null;

create trigger compositions_set_updated_at
before update on compositions
for each row execute function set_updated_at();
