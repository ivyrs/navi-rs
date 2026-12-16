//! navi-rs: a Discord music bot that plays from a Navidrome library.

pub mod commands;
pub mod config;
pub mod db;
pub mod format;
pub mod player;
pub mod subsonic;
pub mod teal;
pub mod web;

use std::sync::Arc;

pub use player::GuildStates;
pub use subsonic::Subsonic;
pub use teal::TealClient;

/// Shared state handed to every command.
pub struct Data {
    pub subsonic: Subsonic,
    /// HTTP client used for audio streams (shared with the Subsonic client).
    pub http: reqwest::Client,
    pub guilds: Arc<GuildStates>,
    pub teal: Arc<TealClient>,
}

pub type Error = anyhow::Error;
pub type Context<'a> = poise::Context<'a, Data, Error>;

/// User agent for every request to Navidrome.
pub fn user_agent() -> String {
    format!("navi-rs/{}", env!("CARGO_PKG_VERSION"))
}
