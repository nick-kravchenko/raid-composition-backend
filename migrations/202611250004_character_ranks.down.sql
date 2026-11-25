-- Characters keep their last effective rank.
drop function character_effective_rank(uuid, text);
alter table characters drop column rank_override;
drop table guild_rank_mappings;
