alter table characters
    add column guild_id uuid null references guilds(id) on delete restrict,
    add column game_version text not null default 'classicann',
    add column player_name text null,
    alter column user_id drop not null,
    alter column server drop not null,
    add constraint characters_game_version_valid check (game_version in ('classicann', 'forever')),
    add constraint characters_server_required check (game_version = 'forever' or server is not null),
    add constraint characters_player_name_not_blank check (player_name is null or length(trim(player_name)) > 0);

-- Rosters were implied by membership; a character now lives in one guild, the owner's earliest.
update characters c
set guild_id = (
    select gm.guild_id
    from guild_memberships gm
    join guilds g on g.id = gm.guild_id
    where gm.user_id = c.user_id
      and gm.deleted_at is null
      and g.deleted_at is null
    order by gm.created_at asc
    limit 1
);

drop index idx_characters_active_identity;
drop index idx_characters_identity_lookup;

create unique index idx_characters_active_identity
    on characters(guild_id, game_version, lower(trim(name)), lower(trim(region)), lower(trim(coalesce(server, ''))))
    where deleted_at is null;

create index idx_characters_guild_id
    on characters(guild_id, game_version)
    where deleted_at is null;

alter table guilds
    drop constraint guilds_game_version_valid,
    drop column game_version;
