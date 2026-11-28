use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuildMembersResponse {
    pub guild_data: GuildData,
}

#[derive(Debug, Deserialize)]
pub struct GuildData {
    pub guild: Option<WclGuild>,
}

#[derive(Debug, Deserialize)]
pub struct WclGuild {
    pub members: GuildMembersPage,
}

#[derive(Debug, Deserialize)]
pub struct GuildMembersPage {
    pub has_more_pages: bool,
    pub data: Vec<GuildMember>,
}

#[derive(Debug, Deserialize)]
pub struct GuildMember {
    pub id: i64,
    pub name: String,
}
