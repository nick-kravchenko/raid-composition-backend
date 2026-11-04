update characters c
set guild_id = 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae'
where c.guild_id is null
  and exists (
      select 1
      from guild_memberships gm
      where gm.guild_id = 'a1f1bcf2-47c2-4d57-bf9e-24edd3a6dcae'
        and gm.user_id = c.user_id
        and gm.deleted_at is null
  );
