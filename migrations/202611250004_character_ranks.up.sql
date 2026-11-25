-- In-game ranks have no meaning of their own here; each guild decides which are mains and alts.
create table guild_rank_mappings (
    guild_id uuid not null references guilds(id) on delete restrict,
    game_version text not null check (game_version in ('classicann', 'forever')),
    guild_rank integer not null check (guild_rank >= 0),
    character_rank text not null check (character_rank in ('main', 'alt')),
    updated_at timestamptz not null default now(),
    primary key (guild_id, game_version, guild_rank)
);

alter table characters
    add column rank_override text null check (rank_override in ('main', 'alt'));

-- Imports always start as alt, so a main, or any rank on a record that was never imported, was chosen.
update characters c
set rank_override = c.rank
where c.rank = 'main'
   or not exists (select 1 from bnet_character_identities bi where bi.character_id = c.id);

-- characters.rank stays the effective value that rosters and compositions read.
create function character_effective_rank(target_id uuid, override_rank text) returns text
language sql stable as $$
    select coalesce(
        override_rank,
        (
            select m.character_rank
            from bnet_roster_members rm
            join bnet_guilds bg on bg.id = rm.bnet_guild_id
            join guild_rank_mappings m
                on m.guild_id = bg.guild_id
                and m.game_version = bg.game_version
                and m.guild_rank = rm.guild_rank
            where rm.character_id = target_id and rm.active
        ),
        'alt'
    )
$$;
