use serde_json::{Value, json};

use crate::battlenet::dto::BattleNetCharacterSummary;

pub fn normalize_character(
    profile: &Value,
    media: Option<&Value>,
    fallback_realm_slug: &str,
    region: &str,
) -> BattleNetCharacterSummary {
    BattleNetCharacterSummary {
        character_name: string_at(profile, &["name"]).unwrap_or_default(),
        realm_slug: string_at(profile, &["realm", "slug"])
            .unwrap_or_else(|| fallback_realm_slug.to_string()),
        region: region.to_string(),
        battlenet_character_id: i64_at(profile, &["id"]),
        race_id: i32_at(profile, &["race", "id"]),
        race_name: string_at(profile, &["race", "name"]),
        class_id: i32_at(profile, &["character_class", "id"]),
        class_name: string_at(profile, &["character_class", "name"]),
        gender: typed_value(profile, &["gender"]),
        faction: typed_value(profile, &["faction"]),
        level: i32_at(profile, &["level"]),
        active_spec_id: i32_at(profile, &["active_spec", "id"]),
        active_spec_name: string_at(profile, &["active_spec", "name"]),
        average_item_level: i32_at(profile, &["average_item_level"]),
        equipped_item_level: i32_at(profile, &["equipped_item_level"]),
        avatar_url: media.and_then(|media| media_asset_url(media, "avatar")),
        main_raw_url: media.and_then(|media| media_asset_url(media, "main-raw")),
        raw: json!({
            "profile": profile,
            "media": media,
        }),
    }
}

fn typed_value(profile: &Value, path: &[&str]) -> Option<String> {
    string_at(nested_value(profile, path)?, &["type"]).map(|value| value.to_ascii_lowercase())
}

fn media_asset_url(media: &Value, key: &str) -> Option<String> {
    media
        .get("assets")
        .and_then(Value::as_array)?
        .iter()
        .find(|asset| asset.get("key").and_then(Value::as_str) == Some(key))
        .and_then(|asset| asset.get("value").and_then(Value::as_str))
        .map(ToString::to_string)
}

fn string_at(value: &Value, path: &[&str]) -> Option<String> {
    nested_value(value, path)?.as_str().map(ToString::to_string)
}

fn i64_at(value: &Value, path: &[&str]) -> Option<i64> {
    nested_value(value, path)?.as_i64()
}

fn i32_at(value: &Value, path: &[&str]) -> Option<i32> {
    nested_value(value, path)?
        .as_i64()
        .and_then(|value| i32::try_from(value).ok())
}

fn nested_value<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(value, |current, key| current.get(key))
}

/// The worn items from a Battle.net equipment response, as the character page shows them:
/// slot, item, quality, the permanent enchant, socketed gems and the set pieces worn with it.
pub fn normalize_equipment(raw: &Value) -> Value {
    let items = raw
        .get("equipped_items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let slot = item.pointer("/slot/type")?.as_str()?.to_ascii_lowercase();
            let id = item.pointer("/item/id")?.as_i64()?;
            let enchantments = item.get("enchantments").and_then(Value::as_array);
            let enchant_id = enchantments.into_iter().flatten().find_map(|enchantment| {
                (enchantment.pointer("/enchantment_slot/type")?.as_str()? == "PERMANENT")
                    .then(|| enchantment.get("enchantment_id")?.as_i64())?
            });
            // Gems are the enchantments that come from a socketed item.
            let gem_ids: Vec<i64> = enchantments
                .into_iter()
                .flatten()
                .filter(|enchantment| {
                    enchantment.pointer("/enchantment_slot/type").and_then(Value::as_str)
                        != Some("PERMANENT")
                })
                .filter_map(|enchantment| enchantment.pointer("/source_item/id")?.as_i64())
                .collect();
            let set_item_ids: Vec<i64> = item
                .pointer("/set/items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|piece| piece.get("is_equipped").and_then(Value::as_bool) == Some(true))
                .filter_map(|piece| piece.pointer("/item/id")?.as_i64())
                .collect();
            Some(json!({
                "slot": slot,
                "id": id,
                "name": item.get("name").and_then(Value::as_str),
                "quality": item.pointer("/quality/type").and_then(Value::as_str).map(str::to_ascii_lowercase),
                "item_level": item.pointer("/level/value").and_then(Value::as_i64),
                "enchant_id": enchant_id,
                "gem_ids": gem_ids,
                "set_item_ids": set_item_ids,
            }))
        })
        .collect::<Vec<_>>();
    Value::Array(items)
}

#[cfg(test)]
mod equipment_tests {
    use serde_json::json;

    use super::normalize_equipment;

    #[test]
    fn keeps_enchant_gems_and_worn_set_pieces() {
        let raw = json!({ "equipped_items": [{
            "slot": { "type": "HEAD" },
            "item": { "id": 30972 },
            "name": "Onslaught Battle-Helm",
            "quality": { "type": "EPIC" },
            "enchantments": [
                { "enchantment_id": 3003, "enchantment_slot": { "id": 0, "type": "PERMANENT" },
                  "source_item": { "id": 29192 } },
                { "enchantment_id": 3154, "enchantment_slot": { "id": 2 }, "source_item": { "id": 32409 } },
                { "enchantment_id": 2927, "enchantment_slot": { "id": 5 } }
            ],
            "set": { "items": [
                { "item": { "id": 30972 }, "is_equipped": true },
                { "item": { "id": 30969 }, "is_equipped": false }
            ] }
        }, { "slot": { "type": "SHIRT" } }] });

        assert_eq!(
            normalize_equipment(&raw),
            json!([{
                "slot": "head", "id": 30972, "name": "Onslaught Battle-Helm", "quality": "epic",
                "item_level": null, "enchant_id": 3003, "gem_ids": [32409], "set_item_ids": [30972]
            }])
        );
    }
}
