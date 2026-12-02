-- Specs characters play in this composition instead of their own, keyed by character id:
-- { "<character id>": { "spec": "Feral", "role": "tank" } }.
alter table compositions
    add column flex jsonb not null default '{}';
