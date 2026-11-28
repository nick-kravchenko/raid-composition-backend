use serde_json::{Value, json};

use crate::warcraftlogs::{
    queries::{Metric, RankKind, alias},
    raids::Raid,
};

/// The character page's raid logs, with averages over the bosses the character killed.
#[derive(Debug, Clone, PartialEq)]
pub struct RaidLogs {
    pub value: Value,
    pub best_performance_average: Option<f64>,
    pub median_performance_average: Option<f64>,
    pub total_kills: i32,
}

/// Shapes the character response's rows into the page's raids.
///
/// Each row is one alias of `character_rankings_query`: the character's best and median parse for
/// a full run of the raid. The summary averages the main rows (bosses, or healing) of raids the
/// character has killed.
pub fn normalize_raid_logs(character: &Value, raids: &[Raid], metric: Metric) -> RaidLogs {
    let kinds = RankKind::for_metric(metric);
    let mut best = Vec::new();
    let mut median = Vec::new();
    let mut kills = 0;
    let raids_json = raids
        .iter()
        .map(|raid| {
            let rows: Vec<Value> = if raid.encounter_id.is_some() {
                kinds
                    .iter()
                    .map(|kind| row(character.get(alias(raid.key, *kind)), *kind))
                    .collect()
            } else {
                Vec::new()
            };
            // The first row is the main one; the trash row repeats its kills.
            if let Some(main) = rows
                .first()
                .filter(|row| row["total_kills"].as_i64() > Some(0))
            {
                best.extend(main["rank_percent"].as_f64());
                median.extend(main["median_percent"].as_f64());
                kills += main["total_kills"].as_i64().unwrap_or(0);
            }
            json!({
                "key": raid.key,
                "name": raid.name,
                "ranked": raid.encounter_id.is_some(),
                "rows": rows,
            })
        })
        .collect::<Vec<_>>();

    RaidLogs {
        value: json!({ "version": LOGS_VERSION, "metric": metric.as_str(), "raids": raids_json }),
        best_performance_average: average(&best),
        median_performance_average: average(&median),
        total_kills: i32::try_from(kills).unwrap_or(i32::MAX),
    }
}

/// Bumped when the shape changes, so older snapshots are fetched again.
pub const LOGS_VERSION: i64 = 2;

fn row(rankings: Option<&Value>, kind: RankKind) -> Value {
    let rankings = rankings.filter(|value| !value.is_null());
    // The best parse is the highest of the character's ranked runs.
    let best_rank = rankings
        .and_then(|r| r.get("ranks"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .max_by(|a, b| {
            let percent = |v: &Value| v.get("rankPercent").and_then(Value::as_f64).unwrap_or(-1.0);
            percent(a).total_cmp(&percent(b))
        });
    json!({
        "kind": kind.key(),
        "rank_percent": best_rank.and_then(|r| r.get("rankPercent")).and_then(Value::as_f64),
        "best_amount": rankings
            .and_then(|r| r.get("bestAmount"))
            .and_then(Value::as_f64)
            .filter(|amount| *amount > 0.0),
        "median_percent": rankings.and_then(|r| r.get("medianPerformance")).and_then(Value::as_f64),
        "total_kills": rankings.and_then(|r| r.get("totalKills")).and_then(Value::as_i64).unwrap_or(0),
    })
}

fn average(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| {
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        (mean * 100.0).round() / 100.0
    })
}

/// Names on Forever are "First Last"; Battle.net slugs them "first-last".
pub fn same_character_name(a: &str, b: &str) -> bool {
    let fold = |name: &str| name.trim().to_lowercase().replace(['-', ' '], " ");
    fold(a) == fold(b)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{normalize_raid_logs, same_character_name};
    use crate::warcraftlogs::{queries::Metric, raids::raids_for};

    fn rankings(best: f64, median: f64, amount: f64, kills: i64) -> serde_json::Value {
        json!({ "bestAmount": amount, "medianPerformance": median, "totalKills": kills,
                "ranks": [{ "rankPercent": best - 5.0 }, { "rankPercent": best }] })
    }

    #[test]
    fn ranks_each_raid_on_bosses_and_with_trash() {
        let (_, raids) = raids_for("classicann").unwrap();
        let character = json!({
            "id": 1,
            "bt_bosses": rankings(94.2, 66.3, 2012.8, 11),
            "bt_bosses_trash": rankings(89.9, 78.4, 1078.0, 11),
            "hyjal_bosses": rankings(95.0, 91.6, 2538.4, 9),
            "hyjal_bosses_trash": rankings(97.7, 88.6, 1377.5, 9),
        });

        let logs = normalize_raid_logs(&character, raids, Metric::Dps);

        let bt = &logs.value["raids"][0];
        assert_eq!(bt["name"], "Black Temple");
        assert_eq!(bt["rows"][0]["kind"], "bosses");
        assert_eq!(
            bt["rows"][0]["rank_percent"], 94.2,
            "the best of the ranked runs"
        );
        assert_eq!(bt["rows"][1]["kind"], "bosses_trash");
        assert_eq!(bt["rows"][1]["best_amount"], 1078.0);
        assert_eq!(logs.best_performance_average, Some(94.6));
        assert_eq!(logs.median_performance_average, Some(78.95));
        assert_eq!(logs.total_kills, 20, "trash rows do not count kills twice");
        assert_eq!(logs.value["version"], 2);
    }

    #[test]
    fn healers_get_one_row_and_unranked_raids_none() {
        let (_, raids) = raids_for("forever").unwrap();
        let character = json!({ "id": 1, "onyxia_healing": null });

        let logs = normalize_raid_logs(&character, raids, Metric::Hps);

        let onyxia = &logs.value["raids"][0];
        assert_eq!(onyxia["rows"].as_array().unwrap().len(), 1);
        assert_eq!(onyxia["rows"][0]["kind"], "healing");
        assert_eq!(onyxia["rows"][0]["total_kills"], 0);
        assert_eq!(logs.value["raids"][1]["ranked"], false);
        assert!(
            logs.value["raids"][1]["rows"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(logs.best_performance_average, None);
        assert_eq!(logs.value["metric"], "hps");
    }

    #[test]
    fn matches_forever_names_written_either_way() {
        assert!(same_character_name("Krava Warrior", "krava-warrior"));
        assert!(!same_character_name("Krava Warrior", "Krava"));
    }
}
