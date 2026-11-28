use serde_json::{Value, json};

use crate::warcraftlogs::{queries::Metric, raids::Raid};

/// The character page's raid logs, with averages over the bosses the character killed.
#[derive(Debug, Clone, PartialEq)]
pub struct RaidLogs {
    pub value: Value,
    pub best_performance_average: Option<f64>,
    pub median_performance_average: Option<f64>,
    pub total_kills: i32,
}

/// Splits the `z<zone id>` rankings of a character response into the page's raids.
///
/// Warcraft Logs averages over a whole zone and leaves out the kill count, so every average and
/// count here is worked out from the bosses themselves.
pub fn normalize_raid_logs(character: &Value, raids: &[Raid], metric: Metric) -> RaidLogs {
    let mut all_best = Vec::new();
    let mut all_median = Vec::new();
    let mut all_kills = 0;
    let raids_json = raids
        .iter()
        .map(|raid| {
            let rankings = character
                .pointer(&format!("/z{}/rankings", raid.zone_id))
                .and_then(Value::as_array);
            let bosses: Vec<Value> = rankings
                .into_iter()
                .flatten()
                .filter(|ranking| {
                    let id = ranking.pointer("/encounter/id").and_then(Value::as_i64);
                    raid.encounter_ids.is_empty()
                        || id.is_some_and(|id| raid.encounter_ids.contains(&id))
                })
                .map(boss)
                .collect();
            let killed: Vec<&Value> = bosses
                .iter()
                .filter(|b| b["total_kills"].as_i64() > Some(0))
                .collect();
            let best: Vec<f64> = killed
                .iter()
                .filter_map(|b| b["rank_percent"].as_f64())
                .collect();
            let median: Vec<f64> = killed
                .iter()
                .filter_map(|b| b["median_percent"].as_f64())
                .collect();
            let kills: i64 = bosses
                .iter()
                .filter_map(|b| b["total_kills"].as_i64())
                .sum();
            all_best.extend(&best);
            all_median.extend(&median);
            all_kills += kills;
            json!({
                "key": raid.key,
                "name": raid.name,
                "zone_id": raid.zone_id,
                "best_performance_average": average(&best),
                "median_performance_average": average(&median),
                "total_kills": kills,
                "bosses": bosses,
            })
        })
        .collect::<Vec<_>>();

    RaidLogs {
        value: json!({ "metric": metric.as_str(), "raids": raids_json }),
        best_performance_average: average(&all_best),
        median_performance_average: average(&all_median),
        total_kills: i32::try_from(all_kills).unwrap_or(i32::MAX),
    }
}

fn boss(ranking: &Value) -> Value {
    json!({
        "id": ranking.pointer("/encounter/id").and_then(Value::as_i64),
        "name": ranking.pointer("/encounter/name").and_then(Value::as_str),
        "rank_percent": ranking.get("rankPercent").and_then(Value::as_f64),
        "median_percent": ranking.get("medianPercent").and_then(Value::as_f64),
        "best_amount": ranking.get("bestAmount").and_then(Value::as_f64).filter(|amount| *amount > 0.0),
        "total_kills": ranking.get("totalKills").and_then(Value::as_i64).unwrap_or(0),
        "fastest_kill_ms": ranking.get("fastestKill").and_then(Value::as_i64).filter(|ms| *ms > 0),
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

    fn ranking(
        id: i64,
        name: &str,
        best: Option<f64>,
        median: Option<f64>,
        kills: i64,
    ) -> serde_json::Value {
        json!({ "encounter": { "id": id, "name": name }, "rankPercent": best,
                "medianPercent": median, "bestAmount": 2000.5, "totalKills": kills, "fastestKill": 90000 })
    }

    #[test]
    fn splits_a_shared_zone_into_its_raids_and_averages_killed_bosses_only() {
        let (_, raids) = raids_for("classicann").unwrap();
        let character = json!({ "id": 1, "z1060": { "rankings": [
            ranking(50601, "High Warlord Naj'entus", Some(96.0), Some(86.0), 11),
            ranking(50609, "Illidan Stormrage", Some(80.0), Some(70.0), 3),
            ranking(50618, "Rage Winterchill", Some(90.0), Some(88.0), 9),
            ranking(50622, "Archimonde", None, None, 0),
        ] } });

        let logs = normalize_raid_logs(&character, raids, Metric::Dps);

        assert_eq!(logs.best_performance_average, Some(88.67));
        assert_eq!(logs.median_performance_average, Some(81.33));
        assert_eq!(logs.total_kills, 23);
        let bt = &logs.value["raids"][0];
        assert_eq!(bt["name"], "Black Temple");
        assert_eq!(bt["bosses"].as_array().unwrap().len(), 2);
        assert_eq!(bt["best_performance_average"], 88.0);
        let hyjal = &logs.value["raids"][1];
        assert_eq!(hyjal["bosses"].as_array().unwrap().len(), 2);
        assert_eq!(
            hyjal["best_performance_average"], 90.0,
            "unkilled bosses are not averaged"
        );
        assert_eq!(logs.value["metric"], "dps");
    }

    #[test]
    fn a_character_without_logs_has_no_averages() {
        let (_, raids) = raids_for("forever").unwrap();
        let logs = normalize_raid_logs(
            &json!({ "id": 1, "z3001": { "rankings": [] } }),
            raids,
            Metric::Hps,
        );

        assert_eq!(logs.best_performance_average, None);
        assert_eq!(logs.total_kills, 0);
        assert_eq!(logs.value["raids"].as_array().unwrap().len(), 3);
        assert_eq!(logs.value["metric"], "hps");
    }

    #[test]
    fn matches_forever_names_written_either_way() {
        assert!(same_character_name("Krava Warrior", "krava-warrior"));
        assert!(!same_character_name("Krava Warrior", "Krava"));
    }
}
