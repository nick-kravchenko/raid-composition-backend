-- No provider API exposes rank names, so guilds may enter them. A rank can be named without a mapping.
alter table guild_rank_mappings
    add column name text null check (name = trim(name) and length(name) between 1 and 30),
    alter column character_rank drop not null,
    add constraint guild_rank_mappings_not_empty check (name is not null or character_rank is not null);
