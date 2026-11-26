-- Short links: a random code per guild and a number per composition within its guild, so pages
-- read /guilds/x7kp2q/compositions/4 instead of two UUIDs. Access is still checked per request.

-- Six characters from an alphabet without look-alikes (0/o, 1/l): about a billion codes.
create function short_code() returns text
language sql volatile as $$
    select string_agg(substr('abcdefghijkmnpqrstuvwxyz23456789', 1 + floor(random() * 32)::int, 1), '')
    from generate_series(1, 6)
$$;

alter table guilds add column code text;
do $$
begin
    update guilds set code = short_code();
    -- Redraw the rare duplicates until every code is unique.
    while exists (select 1 from guilds group by code having count(*) > 1) loop
        update guilds set code = short_code()
        where id in (
            select id from (
                select id, row_number() over (partition by code order by created_at) as n from guilds
            ) ranked
            where n > 1
        );
    end loop;
end $$;
alter table guilds alter column code set not null;
alter table guilds alter column code set default short_code();
create unique index idx_guilds_code on guilds(code);

-- Numbers are never reused, deleted compositions included, so an old link cannot open another.
alter table compositions add column number integer;
update compositions c
set number = ranked.n
from (
    select id, row_number() over (partition by guild_id order by created_at, id) as n
    from compositions
) ranked
where ranked.id = c.id;
alter table compositions alter column number set not null;
create unique index idx_compositions_guild_number on compositions(guild_id, number);

create function compositions_assign_number() returns trigger
language plpgsql as $$
begin
    if new.number is null then
        -- Serialises concurrent creations in one guild so they cannot draw the same number.
        perform pg_advisory_xact_lock(hashtext('compositions:' || new.guild_id::text));
        select coalesce(max(number), 0) + 1 into new.number
        from compositions
        where guild_id = new.guild_id;
    end if;
    return new;
end $$;

create trigger compositions_assign_number
before insert on compositions
for each row execute function compositions_assign_number();
