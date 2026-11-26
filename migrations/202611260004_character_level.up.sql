-- Character level as Battle.net reports it on roster and account imports, so compositions can
-- offer only characters at the game's level cap.
alter table characters add column level integer null;
alter table characters add constraint characters_level_valid check (level is null or level >= 0);

-- Start from the levels already fetched with character profiles.
update characters c
set level = b.level
from character_battlenet_snapshots b
where b.character_id = c.id and b.level is not null;
