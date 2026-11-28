//! The raids each game's character page ranks, and where Warcraft Logs keeps them.

/// One raid on the character page, ranked by Warcraft Logs as a whole run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Raid {
    pub key: &'static str,
    pub name: &'static str,
    /// The encounter that ranks a full run of the raid; none until Warcraft Logs has one.
    pub encounter_id: Option<i64>,
}

/// Which Warcraft Logs site holds a game's logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    /// fresh.warcraftlogs.com, for TBC Anniversary.
    Fresh,
    /// The main site, for WoW Forever.
    Main,
}

/// The "BT / Hyjal Complete Raid" zone ranks each raid as one encounter.
const TBC: &[Raid] = &[
    Raid {
        key: "bt",
        name: "Black Temple",
        encounter_id: Some(50704),
    },
    Raid {
        key: "hyjal",
        name: "Mount Hyjal",
        encounter_id: Some(50705),
    },
];

/// Onyxia is a single boss. Hyjal Summit and Barrow Deeps have no ranked encounters yet.
const FOREVER: &[Raid] = &[
    Raid {
        key: "onyxia",
        name: "Onyxia's Lair",
        encounter_id: Some(251084),
    },
    Raid {
        key: "hyjal",
        name: "Hyjal Summit",
        encounter_id: None,
    },
    Raid {
        key: "barrow",
        name: "Barrow Deeps",
        encounter_id: None,
    },
];

pub fn raids_for(game_version: &str) -> Option<(Site, &'static [Raid])> {
    match game_version {
        "classicann" => Some((Site::Fresh, TBC)),
        "forever" => Some((Site::Main, FOREVER)),
        _ => None,
    }
}
