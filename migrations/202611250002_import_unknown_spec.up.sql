-- Account summaries do not prove a player-selected specialization. Empty string is explicit unset.
alter table characters drop constraint characters_spec_not_blank;
