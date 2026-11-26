-- The guild the app shows, picked in the header and kept with the account so every device opens it.
alter table users
    add column selected_guild_id uuid null references guilds(id) on delete set null;
