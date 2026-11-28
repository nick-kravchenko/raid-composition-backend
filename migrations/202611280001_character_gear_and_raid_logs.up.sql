-- Gear now comes from Battle.net; Warcraft Logs keeps only raid rankings.
alter table character_battlenet_snapshots add column equipment jsonb null;

-- Warcraft Logs cannot look Forever characters up by name, only through their guild.
alter table guilds add column warcraftlogs_guild_id bigint null
    constraint guilds_warcraftlogs_guild_id_positive check (warcraftlogs_guild_id > 0);
