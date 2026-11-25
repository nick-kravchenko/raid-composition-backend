-- Guild imports call the provider before they can check the fresh rank, so they are spaced per user.
alter table bnet_connections add column last_guild_import_at timestamptz null;
