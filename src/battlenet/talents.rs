//! Spec and role from the talents a character currently plays.
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction, types::Json};

use super::{
    client::{BattleNetClient, BattleNetError},
    dto::ImportGame,
    guild_imports::RosterMember,
    persistence::SyncGuard,
    service::battlenet_bad_gateway,
};
use crate::{api::error::ApiError, state::AppState};

/// An outage is left to the next refresh instead of timing out once per member.
const MAX_FAILURES_IN_A_ROW: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TalentTree {
    pub name: String,
    pub points: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Talents {
    pub spec: &'static str,
    pub role: &'static str,
    pub trees: Vec<TalentTree>,
}

/// Talent trees named as the provider names them, mapped to this app's specs. Feral druids play
/// either role with the same tree, so they start as melee.
fn spec_for(class: &str, tree: &str) -> Option<(&'static str, &'static str)> {
    Some(match (class, tree) {
        ("warrior", "Arms") => ("Arms", "melee"),
        ("warrior", "Fury") => ("Fury", "melee"),
        ("warrior", "Protection") => ("Protection", "tank"),
        ("paladin", "Holy") => ("Holy", "heal"),
        ("paladin", "Protection") => ("Protection", "tank"),
        ("paladin", "Retribution") => ("Retribution", "melee"),
        ("hunter", "Beast Mastery") => ("BeastMastery", "ranged"),
        ("hunter", "Marksmanship") => ("Marksmanship", "ranged"),
        ("hunter", "Survival") => ("Survival", "ranged"),
        ("rogue", "Assassination") => ("Assassination", "melee"),
        ("rogue", "Combat") => ("Combat", "melee"),
        ("rogue", "Subtlety") => ("Subtlety", "melee"),
        ("priest", "Discipline") => ("Discipline", "heal"),
        ("priest", "Holy") => ("Holy", "heal"),
        ("priest", "Shadow" | "Shadow Magic") => ("Shadow", "ranged"),
        ("shaman", "Elemental" | "Elemental Combat") => ("Elemental", "ranged"),
        ("shaman", "Enhancement") => ("Enhancement", "melee"),
        ("shaman", "Restoration") => ("Restoration", "heal"),
        ("mage", "Arcane") => ("Arcane", "ranged"),
        ("mage", "Fire") => ("Fire", "ranged"),
        ("mage", "Frost") => ("Frost", "ranged"),
        ("warlock", "Affliction") => ("Affliction", "ranged"),
        ("warlock", "Demonology") => ("Demonology", "ranged"),
        ("warlock", "Destruction") => ("Destruction", "ranged"),
        ("druid", "Balance") => ("Balance", "ranged"),
        ("druid", "Feral" | "Feral Combat") => ("Feral", "melee"),
        ("druid", "Restoration") => ("Restoration", "heal"),
        _ => return None,
    })
}

/// `None` unless one known tree of the active group clearly has the most points.
pub fn parse_talents(value: &Value, class: &str, provider_id: i64) -> Option<Talents> {
    if value.pointer("/character/id").and_then(Value::as_i64) != Some(provider_id) {
        return None;
    }
    let group = value
        .get("specialization_groups")?
        .as_array()?
        .iter()
        .find(|group| group.get("is_active").and_then(Value::as_bool) == Some(true))?;
    let mut trees: Vec<TalentTree> = group
        .get("specializations")?
        .as_array()?
        .iter()
        .filter_map(|tree| {
            Some(TalentTree {
                name: tree.get("specialization_name")?.as_str()?.to_owned(),
                points: tree.get("spent_points")?.as_i64().filter(|n| *n > 0)?,
            })
        })
        .collect();
    trees.sort_by_key(|tree| std::cmp::Reverse(tree.points));
    let first = trees.first()?;
    if trees.get(1).is_some_and(|next| next.points == first.points) {
        return None;
    }
    let (spec, role) = spec_for(class, &first.name)?;
    Some(Talents { spec, role, trees })
}

/// Reads every roster member's talents. Characters without readable talents keep what is known about
/// them; only a rate limit fails the refresh, so that its delay is honored.
pub async fn refresh_roster(
    state: &AppState,
    client: &BattleNetClient<'_>,
    token: &str,
    game: ImportGame,
    members: &[RosterMember],
    guard: &SyncGuard,
) -> Result<(), ApiError> {
    let mut found = Vec::new();
    let mut limited = None;
    let mut failures_in_a_row = 0;
    for member in members {
        let character = &member.character;
        match client
            .specializations(token, game, character.realm.as_deref(), &character.slug)
            .await
        {
            Ok(Some(value)) => {
                failures_in_a_row = 0;
                if let Some(talents) =
                    parse_talents(&value, &character.class, character.provider_id)
                {
                    found.push((character.provider_id, talents));
                }
            }
            Err(error @ BattleNetError::RateLimited { .. }) => {
                limited = Some(error);
                break;
            }
            // Not published; common for low-level characters.
            Ok(None) => failures_in_a_row = 0,
            Err(_) => {
                failures_in_a_row += 1;
                if failures_in_a_row == MAX_FAILURES_IN_A_ROW {
                    break;
                }
            }
        }
    }
    let mut tx = state.db_pool.begin().await?;
    guard.check(&mut tx).await?;
    apply_talents(&mut tx, game, found).await?;
    tx.commit().await?;
    limited.map_or(Ok(()), |error| Err(battlenet_bad_gateway(error)))
}

async fn apply_talents(
    tx: &mut Transaction<'_, Postgres>,
    game: ImportGame,
    mut found: Vec<(i64, Talents)>,
) -> Result<(), ApiError> {
    // Same order as roster imports lock characters in.
    found.sort_by_key(|(provider_id, _)| *provider_id);
    for (provider_id, talents) in found {
        sqlx::query(
            r#"
            with target as (
                select c.id
                from characters c
                join bnet_character_identities bi on bi.character_id = c.id
                where bi.region = 'eu' and bi.game_version = $1 and bi.provider_id = $2
                  and c.deleted_at is null
                for update of c
            ), stored as (
                insert into character_talents (character_id, spec, role, trees)
                select id, $3, $4, $5 from target
                on conflict (character_id) do update
                set spec = excluded.spec, role = excluded.role, trees = excluded.trees,
                    observed_at = now()
            )
            update characters c
            set spec = $3, role = $4
            from target
            where c.id = target.id
              and not c.spec_manual
              and (c.spec, c.role) is distinct from ($3, $4)
            "#,
        )
        .bind(game.as_str())
        .bind(provider_id)
        .bind(talents.spec)
        .bind(talents.role)
        .bind(Json(json!(talents.trees)))
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn payload(active: Value) -> Value {
        json!({
            "character": { "id": 7 },
            "specialization_groups": [
                { "is_active": false, "specializations": [
                    { "specialization_name": "Restoration", "spent_points": 61 }] },
                { "is_active": true, "specializations": active },
            ],
        })
    }
    fn tree(name: &str, points: i64) -> Value {
        json!({ "specialization_name": name, "spent_points": points, "talents": [] })
    }

    #[test]
    fn the_active_group_decides_spec_and_role() {
        let value = payload(json!([tree("Restoration", 14), tree("Feral Combat", 47)]));
        let talents = parse_talents(&value, "druid", 7).unwrap();
        assert_eq!((talents.spec, talents.role), ("Feral", "melee"));
        assert_eq!(talents.trees[0].points, 47);
        assert_eq!(talents.trees.len(), 2);
        assert_eq!(parse_talents(&value, "druid", 8), None, "another character");
    }

    #[test]
    fn unclear_talents_decide_nothing() {
        for value in [
            payload(json!([])),
            payload(json!([tree("Arms", 0)])),
            payload(json!([tree("Arms", 20), tree("Fury", 20)])),
            payload(json!([tree("Unheard Of", 30), tree("Fury", 20)])),
            json!({ "character": { "id": 7 } }),
            json!({ "character": { "id": 7 }, "specialization_groups": [] }),
        ] {
            assert_eq!(parse_talents(&value, "warrior", 7), None, "{value}");
        }
    }

    #[test]
    fn both_games_tree_names_are_known_for_every_class() {
        for (class, trees) in [
            ("warrior", vec!["Arms", "Fury", "Protection"]),
            ("paladin", vec!["Holy", "Protection", "Retribution"]),
            ("hunter", vec!["Beast Mastery", "Marksmanship", "Survival"]),
            ("rogue", vec!["Assassination", "Combat", "Subtlety"]),
            (
                "priest",
                vec!["Discipline", "Holy", "Shadow", "Shadow Magic"],
            ),
            ("shaman", vec!["Elemental", "Enhancement", "Restoration"]),
            ("mage", vec!["Arcane", "Fire", "Frost"]),
            ("warlock", vec!["Affliction", "Demonology", "Destruction"]),
            ("druid", vec!["Balance", "Feral Combat", "Restoration"]),
        ] {
            for name in trees {
                assert!(spec_for(class, name).is_some(), "{class} {name}");
            }
        }
    }

    #[actix_web::test]
    #[ignore = "requires isolated PostgreSQL via BNET_TEST_DATABASE_URL"]
    async fn talents_follow_respecs_but_never_replace_a_manual_choice() {
        let pool = sqlx::PgPool::connect(
            &std::env::var("BNET_TEST_DATABASE_URL").expect("isolated database URL"),
        )
        .await
        .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let mut ids = Vec::new();
        for provider_id in [8_999_999_401_i64, 8_999_999_402] {
            let id: Uuid = sqlx::query_scalar("insert into characters(game_version,name,region,class,race,spec,role,rank) values('forever',$1,'eu','warrior','Orc','','unknown','alt') returning id")
                .bind(provider_id.to_string()).fetch_one(&mut *tx).await.unwrap();
            sqlx::query("insert into bnet_character_identities(character_id,region,game_version,provider_id,slug) values($1,'eu','forever',$2,'t')")
                .bind(id).bind(provider_id).execute(&mut *tx).await.unwrap();
            ids.push((id, provider_id));
        }
        sqlx::query("update characters set spec='Arms',role='melee',spec_manual=true where id=$1")
            .bind(ids[1].0)
            .execute(&mut *tx)
            .await
            .unwrap();
        for (spec, role) in [("Protection", "tank"), ("Fury", "melee")] {
            let found = ids
                .iter()
                .map(|(_, provider_id)| {
                    let trees = vec![TalentTree {
                        name: spec.into(),
                        points: 40,
                    }];
                    (*provider_id, Talents { spec, role, trees })
                })
                .chain([(
                    1,
                    Talents {
                        spec,
                        role,
                        trees: vec![],
                    },
                )])
                .collect();
            apply_talents(&mut tx, ImportGame::Forever, found)
                .await
                .unwrap();
            let rows: Vec<(String, String, String)> = sqlx::query_as("select c.spec,c.role,t.spec from characters c join character_talents t on t.character_id=c.id where c.id=any($1) order by array_position($1,c.id)")
                .bind(vec![ids[0].0, ids[1].0]).fetch_all(&mut *tx).await.unwrap();
            assert_eq!(rows[0], (spec.into(), role.into(), spec.into()));
            assert_eq!(rows[1], ("Arms".into(), "melee".into(), spec.into()));
        }
        // The same provider ID in the other game is a different character.
        apply_talents(
            &mut tx,
            ImportGame::ClassicAnn,
            vec![(
                ids[0].1,
                Talents {
                    spec: "Arms",
                    role: "melee",
                    trees: vec![],
                },
            )],
        )
        .await
        .unwrap();
        let spec: String = sqlx::query_scalar("select spec from characters where id=$1")
            .bind(ids[0].0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(spec, "Fury");
        tx.rollback().await.unwrap();
    }
}
