-- Refuse to invent specializations when rolling back imported characters.
alter table characters add constraint characters_spec_not_blank check (length(trim(spec)) > 0);
