-- An imported guild belongs to one game; only older site guilds may hold characters of both.
create function guild_game_versions(target_id uuid) returns text[]
language sql stable as $$
    select array(
        select game_version from bnet_guilds where guild_id = target_id
        union
        select game_version from characters where guild_id = target_id and deleted_at is null
        order by 1
    )
$$;
