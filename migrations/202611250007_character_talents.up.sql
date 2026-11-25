-- Talents of the active group. Spec and role follow them until someone chooses by hand.
create table character_talents (
    character_id uuid primary key references characters(id) on delete restrict,
    spec text not null check (length(trim(spec)) > 0),
    role text not null check (role in ('tank', 'heal', 'melee', 'ranged')),
    trees jsonb not null,
    observed_at timestamptz not null default now()
);

alter table characters add column spec_manual boolean not null default false;
update characters set spec_manual = true where spec <> '' or role <> 'unknown';
