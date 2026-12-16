//! Configuration from environment variables (and an optional `.env` file).

use std::{env, net::SocketAddr, path::PathBuf, time::Duration};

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
    /// Leave and clear the queue after everyone else leaves for this long (`None` disables).
    pub idle_leave: Option<Duration>,
    /// Address for the Activity HTTP/API server (`HTTP_BIND`, default `127.0.0.1:3000`).
    pub http_bind: SocketAddr,
    /// OAuth2 client secret for Discord Activity token exchange (`DISCORD_OAUTH_SECRET`).
    pub discord_oauth_secret: Option<String>,
    /// Public HTTPS base URL for ATProto/teal.fm OAuth (`PUBLIC_URL`).
    pub public_url: Option<String>,
    /// SQLite database path (`DATABASE_PATH`, default `navi-bot.db`).
    pub database_path: PathBuf,
    /// Skip deafened listeners when scrobbling (`SCROBBLE_SKIP_DEAFENED`, default `true`).
    pub scrobble_skip_deafened: bool,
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

fn parse_idle_leave(value: Option<&str>) -> Result<Option<Duration>> {
    let minutes: u64 = match value {
        Some(v) => v
            .parse()
            .context("IDLE_LEAVE_MINUTES must be a whole number (0 to disable)")?,
        None => 5,
    };
    Ok((minutes > 0).then(|| Duration::from_secs(minutes * 60)))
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
        let idle_leave = parse_idle_leave(optional("IDLE_LEAVE_MINUTES").as_deref())?;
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
            idle_leave,
            http_bind: optional("HTTP_BIND")
                .map(|v| v.parse().context("HTTP_BIND must be a socket address like 127.0.0.1:3000"))
                .transpose()?
                .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 3000))),
            discord_oauth_secret: optional("DISCORD_OAUTH_SECRET"),
            public_url: optional("PUBLIC_URL").map(|u| u.trim_end_matches('/').to_owned()),
            database_path: optional("DATABASE_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("navi-bot.db")),
            scrobble_skip_deafened: optional("SCROBBLE_SKIP_DEAFENED")
                .map(|v| parse_bool("SCROBBLE_SKIP_DEAFENED", &v))
                .transpose()?
                .unwrap_or(true),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_leave_defaults_and_disables() {
        assert_eq!(
            parse_idle_leave(None).unwrap(),
            Some(Duration::from_secs(300))
        );
        assert_eq!(parse_idle_leave(Some("0")).unwrap(), None);
        assert_eq!(
            parse_idle_leave(Some("3")).unwrap(),
            Some(Duration::from_secs(180))
        );
        assert!(parse_idle_leave(Some("-1")).is_err());
        assert!(parse_idle_leave(Some("abc")).is_err());
    }
}
