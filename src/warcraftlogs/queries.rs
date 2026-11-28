/// Rankings for the given zones in one request, each zone under the alias `z<zone id>`.
/// The character is found by its Warcraft Logs id when known, otherwise by name and realm.
pub fn character_rankings_query(zone_ids: &[u32], metric: Metric) -> String {
    let zones = zone_ids
        .iter()
        .map(|zone| {
            format!(
                "z{zone}: zoneRankings(zoneID: {zone}, metric: {})",
                metric.as_str()
            )
        })
        .collect::<Vec<_>>()
        .join("\n        ");
    format!(
        r#"query CharacterRankings($id: Int, $name: String, $serverSlug: String, $serverRegion: String) {{
  characterData {{
    character(id: $id, name: $name, serverSlug: $serverSlug, serverRegion: $serverRegion) {{
        id
        {zones}
    }}
  }}
}}"#
    )
}

pub const GUILD_MEMBERS: &str = r#"
  query GuildMembers($id: Int!, $page: Int!) {
    guildData {
      guild(id: $id) {
        members(limit: 100, page: $page) {
          has_more_pages
          data { id name }
        }
      }
    }
  }
"#;

/// Damage for everyone but healers, whom Warcraft Logs ranks by healing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Dps,
    Hps,
}

impl Metric {
    pub fn for_role(role: &str) -> Self {
        if matches!(role, "heal" | "healer") {
            Self::Hps
        } else {
            Self::Dps
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dps => "dps",
            Self::Hps => "hps",
        }
    }
}
