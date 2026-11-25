-- Characters keep their last spec and role.
alter table characters drop column spec_manual;
drop table character_talents;
