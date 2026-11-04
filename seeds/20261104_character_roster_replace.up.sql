-- Generated from wow-raid-composition src/app/_data/players.data.ts and battlenet-baked.data.ts.
-- Replaces the TBC Anniversary roster of the target guild. Accounts that ever logged in are kept,
-- and WoW Forever characters are not touched.
do $$
begin
    if not exists (select 1 from guilds where id = 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae' and deleted_at is null) then
        raise exception 'target guild a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae was not found or is deleted';
    end if;
end $$;

create temporary table seed_replace_players (
    player_name text primary key,
    discord_user_id text unique,
    user_id uuid
) on commit drop;

insert into seed_replace_players (player_name, discord_user_id)
values
('Mcballzy', '313277704432779265'),
('Lazykit', '298460716904611840'),
('Palayoshka', '193687671359406080'),
('Krava', '341841825847574528'),
('Cambells', '307413040712777730'),
('Edgelord', '257947077324177411'),
('Entim', '486541449568059402'),
('Serjio', '1322931563406688346'),
('Chaiser', '353863554585067532'),
('Xamyc', '237142360595759104'),
('Ersiliya', '212531792220127232'),
('Sayfer', '234249857085210625'),
('Legalise', '364448191724257280'),
('Strike', '235195687996882954'),
('Swotch', '226071331697852416'),
('Lloydaustin', '625411819334270976'),
('Zulnani', '521657297693573120'),
('Roombaboomba', '209028340114391040'),
('Renko', '319831527821410316'),
('Retributia', '250341256318681088'),
('Thundermate', '247320467310903297'),
('Rinn', '244543163702837259'),
('Chortenya', '163288553923543041'),
('Ryzha', '128246284447514624'),
('Dixonmyez', '598212398125416468'),
('Professor', '1002921317051420703'),
('Fline', '431791718535528448'),
('Deserve', '961651735187841114'),
('Obivan', '305053799523942401'),
('Joyboyx', '320898119082573824'),
('Grobash', '839586121754476545'),
('Dieforyou', '260805426340298754'),
('Drwala', '434434231045718027'),
('Biruang', '840952972850233375'),
('Handirel', '580497070285389854'),
('Arnsgar', '440836552243806218'),
('Bachmann', '477121453356220436'),
('Iesha', '238749916988571648');

create temporary table seed_replace_characters (
    player_name text not null,
    name text primary key,
    class text not null,
    race text not null,
    spec text not null,
    role text not null,
    rank text not null
) on commit drop;

insert into seed_replace_characters (player_name, name, class, race, spec, role, rank)
values
('Mcballzy', 'Mcballzy', 'warlock', 'Orc', 'Destruction', 'ranged', 'main'),
('Mcballzy', 'Bombawar', 'warrior', 'Orc', 'Arms', 'melee', 'alt'),
('Lazykit', 'Lazykit', 'shaman', 'Orc', 'Enhancement', 'melee', 'main'),
('Lazykit', 'Notalazy', 'paladin', 'Blood Elf', 'Retribution', 'melee', 'alt'),
('Lazykit', 'Moneylazy', 'rogue', 'Troll', 'Combat', 'melee', 'alt'),
('Lazykit', 'Lazykitstop', 'druid', 'Tauren', 'Feral', 'tank', 'alt'),
('Palayoshka', 'Yoshkad', 'druid', 'Unknown', 'Dreamstate', 'heal', 'main'),
('Palayoshka', 'Palayoshka', 'paladin', 'Blood Elf', 'Holy', 'heal', 'alt'),
('Palayoshka', 'Yoshkap', 'priest', 'Undead', 'Holy', 'heal', 'alt'),
('Krava', 'Kravá', 'warrior', 'Orc', 'Fury', 'melee', 'main'),
('Krava', 'Kravä', 'hunter', 'Orc', 'BeastMastery', 'ranged', 'alt'),
('Krava', 'Kravarlocka', 'warlock', 'Orc', 'Destruction', 'ranged', 'alt'),
('Krava', 'Kravashamanb', 'shaman', 'Orc', 'Restoration', 'heal', 'alt'),
('Krava', 'Kravapalc', 'paladin', 'Blood Elf', 'Protection', 'tank', 'alt'),
('Cambells', 'Cambels', 'mage', 'Troll', 'Arcane', 'ranged', 'main'),
('Cambells', 'Cambellsh', 'hunter', 'Orc', 'Survival', 'ranged', 'alt'),
('Cambells', 'Cambellsw', 'warrior', 'Orc', 'Fury', 'melee', 'alt'),
('Cambells', 'Heymanatomb', 'rogue', 'Undead', 'Combat', 'melee', 'alt'),
('Edgelord', 'Edgelørd', 'warlock', 'Orc', 'Destruction', 'ranged', 'main'),
('Edgelord', 'Udy', 'priest', 'Undead', 'Shadow', 'ranged', 'alt'),
('Edgelord', 'Abuse', 'warrior', 'Unknown', 'Fury', 'melee', 'alt'),
('Entim', 'Êntim', 'shaman', 'Orc', 'Restoration', 'heal', 'main'),
('Entim', 'Entim', 'druid', 'Tauren', 'Dreamstate', 'heal', 'alt'),
('Entim', 'Entimx', 'priest', 'Undead', 'Discipline', 'heal', 'alt'),
('Serjio', 'Serjioo', 'hunter', 'Orc', 'Survival', 'ranged', 'main'),
('Serjio', 'Serjoo', 'warrior', 'Orc', 'Arms', 'melee', 'alt'),
('Serjio', 'Serjo', 'druid', 'Tauren', 'Balance', 'ranged', 'alt'),
('Chaiser', 'Chaiser', 'druid', 'Tauren', 'Feral', 'tank', 'main'),
('Chaiser', 'Globaldoctor', 'shaman', 'Troll', 'Enhancement', 'melee', 'alt'),
('Chaiser', 'Altezzå', 'rogue', 'Unknown', 'Combat', 'melee', 'alt'),
('Xamyc', 'Xamyc', 'shaman', 'Orc', 'Restoration', 'heal', 'main'),
('Xamyc', 'Morfoza', 'priest', 'Undead', 'Shadow', 'ranged', 'alt'),
('Ersiliya', 'Ersiliya', 'shaman', 'Troll', 'Restoration', 'heal', 'main'),
('Ersiliya', 'Lifehard', 'paladin', 'Blood Elf', 'Holy', 'heal', 'alt'),
('Sayfer', 'Frenzyrage', 'warrior', 'Orc', 'Fury', 'melee', 'main'),
('Sayfer', 'Sayfer', 'paladin', 'Blood Elf', 'Holy', 'heal', 'alt'),
('Legalise', 'Legalise', 'hunter', 'Troll', 'BeastMastery', 'ranged', 'main'),
('Legalise', 'Tenten', 'druid', 'Tauren', 'Feral', 'tank', 'alt'),
('Legalise', 'Alpine', 'paladin', 'Blood Elf', 'Protection', 'tank', 'alt'),
('Legalise', 'Livingstone', 'mage', 'Troll', 'Arcane', 'ranged', 'alt'),
('Legalise', 'Yesterday', 'warrior', 'Orc', 'Arms', 'melee', 'alt'),
('Strike', 'Hellpapa', 'warlock', 'Orc', 'Destruction', 'ranged', 'main'),
('Strike', 'Strikex', 'rogue', 'Orc', 'Combat', 'melee', 'alt'),
('Swotch', 'Swotchw', 'warlock', 'Orc', 'Destruction', 'ranged', 'main'),
('Swotch', 'Swotchww', 'warrior', 'Orc', 'Fury', 'melee', 'alt'),
('Lloydaustin', 'Llóydaustin', 'warrior', 'Orc', 'Fury', 'melee', 'main'),
('Lloydaustin', 'Pigtasty', 'hunter', 'Orc', 'BeastMastery', 'ranged', 'alt'),
('Lloydaustin', 'Shamkira', 'shaman', 'Troll', 'Enhancement', 'melee', 'alt'),
('Lloydaustin', 'Lloydflurry', 'rogue', 'Orc', 'Combat', 'melee', 'alt'),
('Zulnani', 'Natatus', 'druid', 'Tauren', 'Feral', 'tank', 'main'),
('Zulnani', 'Garhard', 'warlock', 'Orc', 'Destruction', 'ranged', 'alt'),
('Zulnani', 'Nahába', 'warrior', 'Orc', 'Fury', 'melee', 'alt'),
('Roombaboomba', 'Serlo', 'warrior', 'Orc', 'Fury', 'melee', 'main'),
('Roombaboomba', 'Roombaboomba', 'warlock', 'Orc', 'Destruction', 'ranged', 'alt'),
('Roombaboomba', 'Moorkit', 'druid', 'Tauren', 'Balance', 'ranged', 'alt'),
('Roombaboomba', 'Wolfgangster', 'shaman', 'Orc', 'Enhancement', 'melee', 'alt'),
('Roombaboomba', 'Bdzhilka', 'paladin', 'Blood Elf', 'Protection', 'tank', 'alt'),
('Roombaboomba', 'Roganb', 'rogue', 'Troll', 'Combat', 'melee', 'alt'),
('Renko', 'Renko', 'rogue', 'Troll', 'Combat', 'melee', 'main'),
('Renko', 'Anyataylorj', 'druid', 'Tauren', 'Feral', 'tank', 'alt'),
('Renko', 'Fantagodx', 'mage', 'Undead', 'Arcane', 'ranged', 'alt'),
('Retributia', 'Retributia', 'paladin', 'Blood Elf', 'Retribution', 'melee', 'main'),
('Retributia', 'Retrivutia', 'paladin', 'Blood Elf', 'Retribution', 'melee', 'alt'),
('Retributia', 'Xalvessa', 'priest', 'Unknown', 'Shadow', 'ranged', 'alt'),
('Thundermate', 'Thundermate', 'shaman', 'Orc', 'Enhancement', 'melee', 'main'),
('Thundermate', 'Blinkmate', 'mage', 'Troll', 'Arcane', 'ranged', 'alt'),
('Rinn', 'Rinn', 'paladin', 'Blood Elf', 'Protection', 'tank', 'main'),
('Rinn', 'Figurehead', 'shaman', 'Troll', 'Restoration', 'heal', 'alt'),
('Rinn', 'Rinrogue', 'rogue', 'Orc', 'Combat', 'melee', 'alt'),
('Chortenya', 'Chortenya', 'warlock', 'Orc', 'Destruction', 'ranged', 'main'),
('Chortenya', 'Sypukha', 'druid', 'Tauren', 'Dreamstate', 'heal', 'alt'),
('Ryzha', 'Ryzhã', 'priest', 'Troll', 'Holy', 'heal', 'main'),
('Ryzha', 'Ryzha', 'priest', 'Troll', 'Holy', 'heal', 'alt'),
('Dixonmyez', 'Paladigga', 'paladin', 'Blood Elf', 'Retribution', 'melee', 'main'),
('Dixonmyez', 'Dixonmyez', 'priest', 'Blood Elf', 'Shadow', 'ranged', 'alt'),
('Professor', 'Prõfessõr', 'paladin', 'Blood Elf', 'Protection', 'tank', 'main'),
('Professor', 'Professadin', 'paladin', 'Blood Elf', 'Protection', 'tank', 'alt'),
('Professor', 'Prõfessõrr', 'warlock', 'Unknown', 'Destruction', 'ranged', 'alt'),
('Fline', 'Skifon', 'mage', 'Troll', 'Arcane', 'ranged', 'main'),
('Fline', 'Flinesham', 'shaman', 'Orc', 'Enhancement', 'melee', 'alt'),
('Deserve', 'Deserve', 'hunter', 'Troll', 'BeastMastery', 'ranged', 'main'),
('Deserve', 'Deserv', 'druid', 'Tauren', 'Feral', 'tank', 'alt'),
('Deserve', 'Deserving', 'priest', 'Undead', 'Shadow', 'ranged', 'alt'),
('Obivan', 'Obivankapman', 'rogue', 'Orc', 'Combat', 'melee', 'main'),
('Obivan', 'Yourßunywrot', 'priest', 'Undead', 'Holy', 'heal', 'alt'),
('Joyboyx', 'Hromovyk', 'shaman', 'Orc', 'Enhancement', 'melee', 'main'),
('Joyboyx', 'Joyboyx', 'paladin', 'Blood Elf', 'Retribution', 'melee', 'alt'),
('Grobash', 'Grobash', 'warrior', 'Orc', 'Fury', 'melee', 'main'),
('Grobash', 'Haílrake', 'shaman', 'Orc', 'Enhancement', 'melee', 'alt'),
('Dieforyou', 'Dieforyou', 'priest', 'Troll', 'Holy', 'heal', 'main'),
('Drwala', 'Drwala', 'mage', 'Troll', 'Arcane', 'ranged', 'main'),
('Drwala', 'Cheesburger', 'warrior', 'Orc', 'Arms', 'melee', 'alt'),
('Drwala', 'Stoneboner', 'shaman', 'Orc', 'Enhancement', 'melee', 'alt'),
('Biruang', 'Biruang', 'hunter', 'Orc', 'BeastMastery', 'ranged', 'main'),
('Biruang', 'Bîruang', 'shaman', 'Orc', 'Restoration', 'heal', 'alt'),
('Handirel', 'Handirel', 'druid', 'Unknown', 'Feral', 'tank', 'main'),
('Handirel', 'Handelion', 'hunter', 'Unknown', 'BeastMastery', 'ranged', 'alt'),
('Arnsgar', 'Arnsgar', 'shaman', 'Unknown', 'Restoration', 'heal', 'main'),
('Arnsgar', 'Einár', 'warlock', 'Unknown', 'Destruction', 'ranged', 'alt'),
('Bachmann', 'Báchmann', 'shaman', 'Unknown', 'Enhancement', 'melee', 'main'),
('Bachmann', 'Bächmann', 'priest', 'Unknown', 'Holy', 'heal', 'alt'),
('Iesha', 'Ieshig', 'shaman', 'Unknown', 'Enhancement', 'melee', 'main'),
('Iesha', 'Iesha', 'paladin', 'Unknown', 'Retribution', 'melee', 'alt');

-- Drop the current roster, including soft-deleted rows and characters not yet assigned to a guild.
create temporary table seed_replace_old_characters on commit drop as
select c.id, c.user_id
from characters c
where c.game_version = 'classicann'
  and (
      c.guild_id = 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae'
      or (
          c.guild_id is null
          and c.user_id in (
              select gm.user_id from guild_memberships gm where gm.guild_id = 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae'
          )
      )
  );

delete from character_battlenet_snapshots
where character_id in (select id from seed_replace_old_characters);
delete from character_warcraftlogs_snapshots
where character_id in (select id from seed_replace_old_characters);
delete from characters
where id in (select id from seed_replace_old_characters);

-- Drop players who only ever existed through the seed: no login and nothing else depending on them.
create temporary table seed_replace_old_players on commit drop as
select gm.user_id
from guild_memberships gm
where gm.guild_id = 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae'
  and not exists (select 1 from user_sessions s where s.user_id = gm.user_id)
  and not exists (select 1 from security_audit_events e where e.user_id = gm.user_id)
  and not exists (select 1 from characters c where c.user_id = gm.user_id)
  and not exists (select 1 from guild_invites i where i.created_by_user_id = gm.user_id)
  and not exists (select 1 from compositions co where co.created_by_user_id = gm.user_id)
  and not exists (
      select 1
      from guild_memberships other
      where other.user_id = gm.user_id
        and other.guild_id <> 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae'
  )
  and not exists (
      select 1
      from discord_identities di
      join discord_oauth_tokens t on t.discord_identity_id = di.id
      where di.user_id = gm.user_id
  );

delete from guild_memberships
where guild_id = 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae'
  and user_id in (select user_id from seed_replace_old_players);
delete from discord_profiles
where discord_identity_id in (
    select id from discord_identities where user_id in (select user_id from seed_replace_old_players)
);
delete from discord_identities
where user_id in (select user_id from seed_replace_old_players);
delete from users
where id in (select user_id from seed_replace_old_players);

-- Players with a Discord ID become accounts that link on first login; the rest stay unbound labels.
update seed_replace_players p
set user_id = di.user_id
from discord_identities di
where di.discord_user_id = p.discord_user_id;

update seed_replace_players
set user_id = gen_random_uuid()
where discord_user_id is not null
  and user_id is null;

insert into users (id)
select p.user_id
from seed_replace_players p
where p.discord_user_id is not null
on conflict (id) do nothing;

insert into discord_identities (user_id, discord_user_id)
select p.user_id, p.discord_user_id
from seed_replace_players p
where p.discord_user_id is not null
on conflict (discord_user_id) do nothing;

-- Shown until the player logs in, when Discord's own profile replaces it.
insert into discord_profiles (discord_identity_id, global_name)
select di.id, p.player_name
from seed_replace_players p
join discord_identities di on di.discord_user_id = p.discord_user_id
on conflict (discord_identity_id) do nothing;

update guild_memberships gm
set role = 'raider'
from seed_replace_players p
where gm.user_id = p.user_id
  and gm.guild_id = 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae'
  and gm.role = 'applicant'
  and gm.deleted_at is null;

insert into guild_memberships (guild_id, user_id, role)
select 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae', p.user_id, 'raider'
from seed_replace_players p
where p.user_id is not null
  and not exists (
      select 1
      from guild_memberships gm
      where gm.guild_id = 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae'
        and gm.user_id = p.user_id
        and gm.deleted_at is null
  );

insert into characters (
    guild_id, game_version, user_id, player_name, name, region, server, class, race, spec, role, rank
)
select
    'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae',
    'classicann',
    p.user_id,
    case when p.user_id is null then p.player_name end,
    sc.name,
    'eu',
    'spineshatter',
    sc.class,
    sc.race,
    sc.spec,
    sc.role,
    sc.rank
from seed_replace_characters sc
join seed_replace_players p on p.player_name = sc.player_name;
