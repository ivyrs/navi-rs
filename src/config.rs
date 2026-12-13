//! Configuration from environment variables (and an optional `.env` file).

use std::env;

use anyhow::{Context as _, Result, bail};
use poise::serenity_prelude::GuildId;

use crate::subsonic::StreamOptions;

#[derive(Debug, Clone)]
pub struct Config {
    pub discord_token: String,
    pub navidrome_url: String,
    pub navidrome_user: String,
    pub navidrome_password: String,
    pub stream: StreamOptions,
    /// Register commands in this guild only, for instant updates.
    pub guild_id: Option<GuildId>,
    /// Starting volume, 1.0 = 100%.
    pub default_volume: f32,
    pub announce_tracks: bool,
}

fn required(name: &str) -> Result<String> {
    match env::var(name) {
        Ok(v) if !v.trim().is_empty() => Ok(v.trim().to_owned()),
        _ => bail!("{name} must be set (see .env.example)"),
    }
}

fn optional(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn parse_bool(name: &str, value: &str) -> Result<bool> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => bail!("{name} must be true or false, got `{value}`"),
    }
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let format = optional("STREAM_FORMAT").unwrap_or_else(|| "mp3".into());
        let max_bitrate = match optional("STREAM_MAX_BITRATE") {
            Some(v) => Some(
                v.parse()
                    .context("STREAM_MAX_BITRATE must be a number (kbps)")?,
            ),
            None if format == "raw" => None,
            None => Some(320),
        };
        let default_volume: u32 = match optional("DEFAULT_VOLUME") {
            Some(v) => v.parse().context("DEFAULT_VOLUME must be a whole number")?,
            None => 100,
        };
        if default_volume > 200 {
            bail!("DEFAULT_VOLUME must be between 0 and 200");
        }
        Ok(Self {
            discord_token: required("DISCORD_TOKEN")?,
            navidrome_url: required("NAVIDROME_URL")?,
            navidrome_user: required("NAVIDROME_USER")?,
            navidrome_password: required("NAVIDROME_PASSWORD")?,
            stream: StreamOptions {
                format: Some(format),
                max_bitrate,
            },
            guild_id: optional("GUILD_ID")
                .map(|v| v.parse::<u64>().map(GuildId::new))
                .transpose()
                .context("GUILD_ID must be a numeric Discord server id")?,
            default_volume: default_volume as f32 / 100.0,
            announce_tracks: optional("ANNOUNCE_TRACKS")
                .map(|v| parse_bool("ANNOUNCE_TRACKS", &v))
                .transpose()?
                .unwrap_or(true),
        })
    }
}
