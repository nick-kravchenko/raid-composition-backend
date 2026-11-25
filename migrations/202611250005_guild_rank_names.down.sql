-- Names without a mapping cannot be represented before this migration.
delete from guild_rank_mappings where character_rank is null;
alter table guild_rank_mappings
    drop constraint guild_rank_mappings_not_empty,
    drop column name,
    alter column character_rank set not null;
