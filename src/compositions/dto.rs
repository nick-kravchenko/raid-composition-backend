use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::characters::dto::GameVersion;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompositionRaidDto {
    pub title: String,
    pub slots: Vec<Option<Uuid>>,
    pub bench: Vec<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct CreateCompositionRequestDto {
    pub game_version: String,
    pub name: String,
    pub raid_size: i32,
}

#[derive(Debug, Deserialize)]
pub struct UpdateCompositionRequestDto {
    pub name: String,
    pub raid_size: i32,
    pub raids: Vec<CompositionRaidDto>,
    pub revision: i32,
}

#[derive(Debug, Deserialize)]
pub struct CompositionsQuery {
    pub game_version: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct CompositionDto {
    pub id: Uuid,
    /// Number within the guild, for links.
    pub number: i32,
    pub guild_id: Uuid,
    pub game_version: GameVersion,
    pub name: String,
    pub raid_size: i32,
    pub raids: Vec<CompositionRaidDto>,
    pub revision: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct CompositionResponseDto {
    pub composition: CompositionDto,
}

#[derive(Debug, Serialize)]
pub struct CompositionsResponseDto {
    pub compositions: Vec<CompositionDto>,
}
