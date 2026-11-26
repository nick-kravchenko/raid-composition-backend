drop trigger if exists compositions_assign_number on compositions;
drop function if exists compositions_assign_number();
drop index if exists idx_compositions_guild_number;
alter table compositions drop column if exists number;

drop index if exists idx_guilds_code;
alter table guilds drop column if exists code;
drop function if exists short_code();
