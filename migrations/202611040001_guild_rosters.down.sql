alter table guilds
    add column game_version text not null default 'classicann',
    add constraint guilds_game_version_valid check (game_version in ('classic1x', 'classic', 'classicann'));

drop index if exists idx_characters_guild_id;
drop index if exists idx_characters_active_identity;

-- The previous schema cannot hold Forever characters, unbound characters or per-guild duplicates.
delete from character_battlenet_snapshots
where character_id in (select id from characters where game_version = 'forever' or user_id is null);
delete from character_warcraftlogs_snapshots
where character_id in (select id from characters where game_version = 'forever' or user_id is null);
delete from characters where game_version = 'forever' or user_id is null;

alter table characters
    drop constraint characters_player_name_not_blank,
    drop constraint characters_server_required,
    drop constraint characters_game_version_valid,
    alter column server set not null,
    alter column user_id set not null,
    drop column player_name,
    drop column game_version,
    drop column guild_id;

create unique index idx_characters_active_identity
    on characters(lower(trim(name)), lower(trim(region)), lower(trim(server)))
    where deleted_at is null;

create index idx_characters_identity_lookup
    on characters(lower(trim(region)), lower(trim(server)), lower(trim(name)))
    where deleted_at is null;
