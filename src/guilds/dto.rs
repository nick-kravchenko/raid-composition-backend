use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuildRole {
    Applicant,
    Raider,
    Officer,
    Admin,
}

impl GuildRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applicant => "applicant",
            Self::Raider => "raider",
            Self::Officer => "officer",
            Self::Admin => "admin",
        }
    }

    pub fn is_allowed_promotion_target(self) -> bool {
        matches!(self, Self::Raider | Self::Officer)
    }

    /// Applicants joined through a shareable link and have not been vetted yet.
    pub fn can_view_roster(self) -> bool {
        !matches!(self, Self::Applicant)
    }

    pub fn can_manage_roster(self) -> bool {
        matches!(self, Self::Admin | Self::Officer)
    }
}

impl FromStr for GuildRole {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "applicant" => Ok(Self::Applicant),
            "raider" => Ok(Self::Raider),
            "officer" => Ok(Self::Officer),
            "admin" => Ok(Self::Admin),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateGuildRequestDto {
    pub name: Option<String>,
    pub realm: Option<String>,
    pub region: Option<String>,
    pub faction: Option<String>,
    /// A Warcraft Logs guild link; empty clears it.
    pub warcraftlogs_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct GuildResponseDto {
    pub guild: GuildDto,
}

#[derive(Debug, Serialize)]
pub struct GuildsResponseDto {
    pub guilds: Vec<GuildDto>,
}

#[derive(Debug, Serialize)]
pub struct GuildDto {
    pub id: Uuid,
    /// Short code for links.
    pub code: String,
    pub name: String,
    pub realm: String,
    pub region: String,
    pub faction: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub membership_role: GuildRole,
    /// Games this guild is imported for or has characters in.
    pub game_versions: Vec<String>,
    /// The guild on Warcraft Logs, for finding Forever characters there.
    pub warcraftlogs_guild_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct GuildMembersResponseDto {
    pub members: Vec<GuildMemberDto>,
}

#[derive(Debug, Serialize)]
pub struct GuildMemberDto {
    pub user_id: Uuid,
    pub role: GuildRole,
    pub discord: GuildMemberDiscordDto,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct GuildMemberDiscordDto {
    pub id: String,
    pub username: Option<String>,
    pub global_name: Option<String>,
    /// Nickname in the guild's linked Discord server, when the member is in it.
    pub server_nick: Option<String>,
    /// What the guild's Discord server shows for this member, falling back to the login profile.
    pub display_name: Option<String>,
    pub avatar_url: String,
}

#[derive(Debug, Deserialize)]
pub struct UpdateGuildMemberRoleRequestDto {
    pub role: GuildRole,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guild_role_accepts_known_values() {
        assert_eq!(
            "admin".parse::<GuildRole>().expect("role"),
            GuildRole::Admin
        );
        assert_eq!(
            "officer".parse::<GuildRole>().expect("role"),
            GuildRole::Officer
        );
        assert_eq!(
            "raider".parse::<GuildRole>().expect("role"),
            GuildRole::Raider
        );
        assert_eq!(
            "applicant".parse::<GuildRole>().expect("role"),
            GuildRole::Applicant
        );
    }

    #[test]
    fn guild_role_rejects_unknown_values() {
        assert!("owner".parse::<GuildRole>().is_err());
    }

    #[test]
    fn promotion_targets_are_limited_to_raider_and_officer() {
        assert!(GuildRole::Raider.is_allowed_promotion_target());
        assert!(GuildRole::Officer.is_allowed_promotion_target());
        assert!(!GuildRole::Applicant.is_allowed_promotion_target());
        assert!(!GuildRole::Admin.is_allowed_promotion_target());
    }
}
