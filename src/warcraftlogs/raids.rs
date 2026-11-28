//! The raids each game's character page ranks, and where Warcraft Logs keeps them.

/// One raid on the character page: a Warcraft Logs zone, or the bosses of a zone it shares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Raid {
    pub key: &'static str,
    pub name: &'static str,
    pub zone_id: u32,
    /// The zone's bosses that belong to this raid; empty takes them all.
    pub encounter_ids: &'static [i64],
}

/// Which Warcraft Logs site holds a game's logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    /// fresh.warcraftlogs.com, for TBC Anniversary.
    Fresh,
    /// The main site, for WoW Forever.
    Main,
}

/// Black Temple and Mount Hyjal share the "BT / Hyjal" zone.
const TBC: &[Raid] = &[
    Raid {
        key: "bt",
        name: "Black Temple",
        zone_id: 1060,
        encounter_ids: &[
            50601, 50602, 50603, 50604, 50605, 50606, 50607, 50608, 50609,
        ],
    },
    Raid {
        key: "hyjal",
        name: "Mount Hyjal",
        zone_id: 1060,
        encounter_ids: &[50618, 50619, 50620, 50621, 50622],
    },
];

const FOREVER: &[Raid] = &[
    Raid {
        key: "onyxia",
        name: "Onyxia's Lair",
        zone_id: 3001,
        encounter_ids: &[],
    },
    Raid {
        key: "hyjal",
        name: "Hyjal Summit",
        zone_id: 3002,
        encounter_ids: &[],
    },
    Raid {
        key: "barrow",
        name: "Barrow Deeps",
        zone_id: 3003,
        encounter_ids: &[],
    },
];

pub fn raids_for(game_version: &str) -> Option<(Site, &'static [Raid])> {
    match game_version {
        "classicann" => Some((Site::Fresh, TBC)),
        "forever" => Some((Site::Main, FOREVER)),
        _ => None,
    }
}

/// Each zone once, in page order.
pub fn zone_ids(raids: &[Raid]) -> Vec<u32> {
    let mut zones = Vec::new();
    for raid in raids {
        if !zones.contains(&raid.zone_id) {
            zones.push(raid.zone_id);
        }
    }
    zones
}
