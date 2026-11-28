use crate::warcraftlogs::raids::Raid;

/// What a raid's row ranks: damage on bosses, damage on bosses and trash, or healing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RankKind {
    Bosses,
    BossesAndTrash,
    Healing,
}

impl RankKind {
    /// Damage dealers get both damage rows; healers are ranked by healing alone.
    pub fn for_metric(metric: Metric) -> &'static [RankKind] {
        match metric {
            Metric::Dps => &[Self::Bosses, Self::BossesAndTrash],
            Metric::Hps => &[Self::Healing],
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Bosses => "bosses",
            Self::BossesAndTrash => "bosses_trash",
            Self::Healing => "healing",
        }
    }

    /// Warcraft Logs' metric: `wdps` counts damage to trash as well.
    fn wcl_metric(self) -> &'static str {
        match self {
            Self::Bosses => "dps",
            Self::BossesAndTrash => "wdps",
            Self::Healing => "hps",
        }
    }
}

/// The alias a raid's row comes back under.
pub fn alias(raid_key: &str, kind: RankKind) -> String {
    format!("{raid_key}_{}", kind.key())
}

/// Every raid's full-run rankings in one request, one alias per row. The character is found by
/// its Warcraft Logs id when known, otherwise by name and realm.
pub fn character_rankings_query(raids: &[Raid], metric: Metric) -> String {
    let rows = raids
        .iter()
        .filter_map(|raid| raid.encounter_id.map(|id| (raid.key, id)))
        .flat_map(|(key, id)| {
            RankKind::for_metric(metric).iter().map(move |kind| {
                format!(
                    "{}: encounterRankings(encounterID: {id}, metric: {})",
                    alias(key, *kind),
                    kind.wcl_metric()
                )
            })
        })
        .collect::<Vec<_>>()
        .join("\n        ");
    format!(
        r#"query CharacterRankings($id: Int, $name: String, $serverSlug: String, $serverRegion: String) {{
  characterData {{
    character(id: $id, name: $name, serverSlug: $serverSlug, serverRegion: $serverRegion) {{
        id
        {rows}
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
