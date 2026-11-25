-- New imported unknown-role rows must be explicitly classified before rollback.
do $$ begin
    if exists (select 1 from characters where role = 'unknown') then
        raise exception 'Cannot roll back Battle.net imports while characters have unknown combat roles';
    end if;
end $$;
drop trigger guild_memberships_provenance on guild_memberships;
drop function bnet_membership_provenance();
drop function bnet_effective_guild_role(text, text);
-- Provider-derived access must not become permanent: keep only what was granted manually.
update guild_memberships set deleted_at = now() where manual_role is null and deleted_at is null;
update guild_memberships set role = manual_role where manual_role is not null;
alter table guild_memberships drop column manual_role, drop column provider_role;
alter table characters drop constraint characters_role_valid;
alter table characters add constraint characters_role_valid check (role in ('tank', 'heal', 'melee', 'ranged'));
drop table bnet_sync_targets;
drop table bnet_discoveries;
drop table bnet_owned_characters;
drop table bnet_roster_members;
drop table bnet_guilds;
drop table bnet_character_identities;
drop table bnet_oauth_states;
drop table bnet_connections;
