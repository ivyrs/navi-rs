//! ATProto OAuth client and teal.fm scrobbler (`fm.teal.feed.play` + `fm.teal.actor.status`).

use std::collections::HashMap;

use anyhow::{Context as _, Result, bail};
use jacquard_common::{
    BosStr,
    deps::{fluent_uri::Uri, smol_str::SmolStr},
    types::did::Did,
    xrpc::{GenericError, XrpcClient as _, XrpcMethod, XrpcRequest, XrpcResp},
};
use jacquard_identity::JacquardResolver;
use jacquard_oauth::{
    atproto::{AtprotoClientMetadata, atproto_client_metadata},
    client::OAuthClient,
    scopes::Scopes,
    session::ClientData,
    types::{AuthorizeOptions, CallbackParams},
};
use poise::serenity_prelude::{self as serenity, GuildId};
use rand::distr::{Alphanumeric, SampleString};
use serde::Serialize;
use serde_json::Value;

use crate::{
    db::{SqliteStore, TealLink},
    subsonic::{Song, Subsonic},
};

const TEAL_SCOPES: &str = "atproto repo:fm.teal.feed.play repo:fm.teal.actor.status";
const TID_ALPHABET: &[u8; 32] = b"234567abcdefghijklmnopqrstuvwxyz";

/// Encodes a 64-bit ATProto TID: 53 bits of Unix microseconds + 10-bit clock id.
/// Matches `navidrome-plugin-tealfm`'s `src/tid.rs` so retries and cross-client
/// scrobbles for the same `(played_second, song.id)` land on the same `rkey`.
fn tid_encode(micros: u64, clock_id: u16) -> String {
    let value = ((micros & ((1 << 53) - 1)) << 10) | (clock_id as u64 & 0x3ff);
    (0..13)
        .map(|i| TID_ALPHABET[((value >> (5 * (12 - i))) & 0x1f) as usize] as char)
        .collect()
}

/// Stable 10-bit FNV-1a id so distinct tracks starting in the same second don't collide.
fn tid_clock_id(seed: &str) -> u16 {
    let mut h: u32 = 0x811c9dc5;
    for b in seed.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    (h & 0x3ff) as u16
}

fn play_rkey(played_at: chrono::DateTime<chrono::Utc>, song_id: &str) -> String {
    let micros = played_at.timestamp().max(0) as u64 * 1_000_000;
    tid_encode(micros, tid_clock_id(song_id))
}

pub struct TealClient {
    pub db: SqliteStore,
    oauth: OAuthClient<JacquardResolver<reqwest::Client>, SqliteStore>,
    subsonic: Subsonic,
    public_url: Option<String>,
    pub skip_deafened: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TealArtist {
    artist_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    artist_mb_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TrackMeta {
    track_name: String,
    artists: Vec<TealArtist>,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recording_mb_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_mb_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    isrc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration: Option<u64>,
    submission_client_agent: String,
}

struct GenericJsonResp;

impl XrpcResp for GenericJsonResp {
    const NSID: &'static str = "com.atproto.repo.generic";
    const ENCODING: &'static str = "application/json";
    type Output<S: BosStr> = Value;
    type Err = GenericError;
}

#[derive(Serialize)]
#[serde(transparent)]
struct PutRecordReq<'a>(&'a Value);

impl XrpcRequest for PutRecordReq<'_> {
    const NSID: &'static str = "com.atproto.repo.putRecord";
    const METHOD: XrpcMethod = XrpcMethod::Procedure("application/json");
    type Response = GenericJsonResp;
}

fn mbid_uri(id: Option<String>) -> Option<String> {
    id.map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.starts_with("mbid:") {
                s
            } else {
                format!("mbid:{s}")
            }
        })
}

impl TealClient {
    pub fn new(
        db: SqliteStore,
        http: reqwest::Client,
        subsonic: Subsonic,
        public_url: Option<String>,
        skip_deafened: bool,
    ) -> Result<Self> {
        let keyset = db.load_or_create_keyset()?;
        let scopes = Scopes::new(SmolStr::new_static(TEAL_SCOPES))
            .map_err(|e| anyhow::anyhow!("invalid ATProto scopes: {e}"))?;

        let config = match &public_url {
            Some(base) => {
                let client_id = Uri::parse(format!("{base}/oauth/client-metadata.json"))
                    .map_err(|(e, _)| anyhow::anyhow!("invalid PUBLIC_URL for client_id: {e}"))?;
                let redirect = Uri::parse(format!("{base}/oauth/callback"))
                    .map_err(|(e, _)| anyhow::anyhow!("invalid PUBLIC_URL for redirect_uri: {e}"))?;
                let jwks = Uri::parse(format!("{base}/oauth/jwks.json"))
                    .map_err(|(e, _)| anyhow::anyhow!("invalid PUBLIC_URL for jwks_uri: {e}"))?;
                AtprotoClientMetadata::new(vec![redirect], client_id, Some(scopes))
                    .with_jwks_uri(jwks)
                    .with_client_name(SmolStr::new_static("navi-rs"))
            }
            None => AtprotoClientMetadata::new_localhost(None, Some(scopes))
                .with_client_name(SmolStr::new_static("navi-rs")),
        };

        let client_data = ClientData {
            keyset: Some(keyset),
            config,
        };
        let oauth = OAuthClient::new(db.clone(), client_data, http);

        Ok(Self {
            db,
            oauth,
            subsonic,
            public_url,
            skip_deafened,
        })
    }

    pub fn is_configured(&self) -> bool {
        self.public_url.is_some()
    }

    pub fn client_metadata_json(&self) -> Result<Value> {
        let meta = atproto_client_metadata(
            &self.oauth.registry.client_data.config,
            &self.oauth.registry.client_data.keyset,
        )?;
        Ok(serde_json::to_value(meta)?)
    }

    pub fn jwks_json(&self) -> Value {
        serde_json::to_value(self.oauth.jwks()).unwrap_or_else(|_| serde_json::json!({ "keys": [] }))
    }

    pub async fn start_link(&self, discord_user_id: u64, handle_or_pds: &str) -> Result<String> {
        if self.public_url.is_none() {
            bail!("PUBLIC_URL is not configured in .env");
        }
        let state_token = Alphanumeric.sample_string(&mut rand::rng(), 32);
        let scopes = Scopes::new(SmolStr::new_static(TEAL_SCOPES))
            .map_err(|e| anyhow::anyhow!("invalid ATProto scopes: {e}"))?;
        let options = AuthorizeOptions {
            scopes,
            state: Some(SmolStr::from(state_token.as_str())),
            ..Default::default()
        };
        let auth_url = self
            .oauth
            .start_auth(handle_or_pds.trim(), options)
            .await
            .map_err(|e| anyhow::anyhow!("ATProto OAuth start failed: {e}"))?;

        self.db.set_pending_link_user(&state_token, discord_user_id)?;
        Ok(auth_url)
    }

    pub async fn finish_link(
        &self,
        code: String,
        state: String,
        iss: Option<String>,
    ) -> Result<(u64, String)> {
        let discord_user_id = self
            .db
            .take_pending_link_user(&state)?
            .context("Unknown or expired OAuth state")?;

        let session = self
            .oauth
            .callback(CallbackParams {
                code: SmolStr::from(code),
                state: Some(SmolStr::from(state)),
                iss: iss.map(SmolStr::from),
            })
            .await
            .map_err(|e| anyhow::anyhow!("ATProto OAuth callback failed: {e}"))?;

        let (did, session_id) = session.session_info().await;
        let did_str = did.as_str().to_owned();
        self.db
            .upsert_teal_link(discord_user_id, &did_str, session_id.as_str(), None)?;
        tracing::info!(discord_user_id, did = %did_str, "linked Discord user to teal.fm");
        Ok((discord_user_id, did_str))
    }

    pub async fn unlink(&self, discord_user_id: u64) -> Result<bool> {
        let Some(link) = self.db.delete_teal_link(discord_user_id)? else {
            return Ok(false);
        };
        if let Ok(did) = Did::new(link.did.as_str()) {
            let _ = self.oauth.revoke(&did, &link.session_id).await;
        }
        Ok(true)
    }

    async fn build_track_meta(&self, song: &Song) -> TrackMeta {
        let release_mb_id = match &song.album_id {
            Some(album_id) => self
                .subsonic
                .album(album_id)
                .await
                .ok()
                .and_then(|a| a.music_brainz_id),
            None => None,
        };

        let mut artist_mb_cache: HashMap<String, Option<String>> = HashMap::new();
        let mut artists = Vec::new();

        if !song.artists.is_empty() {
            for ar in &song.artists {
                let mb_id = if ar.music_brainz_id.is_some() {
                    ar.music_brainz_id.clone()
                } else if let Some(cached) = artist_mb_cache.get(&ar.id) {
                    cached.clone()
                } else {
                    let fetched = self
                        .subsonic
                        .artist(&ar.id)
                        .await
                        .ok()
                        .and_then(|a| a.music_brainz_id);
                    artist_mb_cache.insert(ar.id.clone(), fetched.clone());
                    fetched
                };
                artists.push(TealArtist {
                    artist_name: ar.name.clone(),
                    artist_mb_id: mbid_uri(mb_id),
                });
            }
        } else if let Some(name) = &song.artist {
            let mb_id = match &song.artist_id {
                Some(id) => self
                    .subsonic
                    .artist(id)
                    .await
                    .ok()
                    .and_then(|a| a.music_brainz_id),
                None => None,
            };
            artists.push(TealArtist {
                artist_name: name.clone(),
                artist_mb_id: mbid_uri(mb_id),
            });
        }

        if artists.is_empty() {
            artists.push(TealArtist {
                artist_name: "Unknown Artist".into(),
                artist_mb_id: None,
            });
        }

        TrackMeta {
            track_name: song.title.clone(),
            artists,
            release_name: song.album.clone(),
            recording_mb_id: mbid_uri(song.music_brainz_id.clone()),
            release_mb_id: mbid_uri(release_mb_id),
            isrc: song.isrc.first().cloned(),
            duration: song.duration,
            submission_client_agent: crate::user_agent(),
        }
    }

    async fn put_record(&self, link: &TealLink, body: &Value) -> Result<()> {
        let did = Did::new(link.did.as_str()).map_err(|e| anyhow::anyhow!("invalid DID: {e}"))?;
        let session = self
            .oauth
            .restore(&did, &link.session_id)
            .await
            .map_err(|e| anyhow::anyhow!("restoring ATProto session for {}: {e}", link.did))?;

        let resp = session
            .send(PutRecordReq(body))
            .await
            .map_err(|e| anyhow::anyhow!("ATProto putRecord failed: {e}"))?;
        resp.into_output()
            .map_err(|e| anyhow::anyhow!("ATProto XRPC error: {e}"))?;
        Ok(())
    }

    /// Updates `fm.teal.actor.status` (`rkey: self`) for all linked listeners in the voice channel.
    pub async fn update_status_for_listeners(&self, user_ids: &[u64], song: &Song) {
        let Ok(links) = self.db.enabled_links_for_users(user_ids) else {
            return;
        };
        if links.is_empty() {
            return;
        }
        let meta = self.build_track_meta(song).await;
        let now = chrono::Utc::now();
        let ttl = song.duration.unwrap_or(600).max(600) as i64;
        let expiry = now + chrono::Duration::seconds(ttl);

        for link in links {
            let body = serde_json::json!({
                "repo": link.did,
                "collection": "fm.teal.actor.status",
                "rkey": "self",
                "record": {
                    "$type": "fm.teal.actor.status",
                    "time": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    "expiry": expiry.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    "item": &meta,
                }
            });
            if let Err(e) = self.put_record(&link, &body).await {
                tracing::warn!(did = %link.did, "teal.fm status update failed: {e:#}");
            } else {
                tracing::info!(did = %link.did, track = %song.title, "updated teal.fm status");
            }
        }
    }

    /// Scrobbles `fm.teal.feed.play` for all linked listeners in the voice channel.
    pub async fn scrobble_for_listeners(
        &self,
        user_ids: &[u64],
        song: &Song,
        played_at: chrono::DateTime<chrono::Utc>,
    ) {
        let Ok(links) = self.db.enabled_links_for_users(user_ids) else {
            return;
        };
        if links.is_empty() {
            return;
        }
        let meta = self.build_track_meta(song).await;
        let mut record = serde_json::to_value(&meta).unwrap_or_default();
        if let Some(obj) = record.as_object_mut() {
            obj.insert("$type".into(), Value::String("fm.teal.feed.play".into()));
            obj.insert(
                "playedTime".into(),
                Value::String(played_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            );
        }

        let rkey = play_rkey(played_at, &song.id);
        for link in links {
            let body = serde_json::json!({
                "repo": link.did,
                "collection": "fm.teal.feed.play",
                "rkey": &rkey,
                "record": &record,
            });
            match self.put_record(&link, &body).await {
                Ok(()) => {
                    tracing::info!(did = %link.did, track = %song.title, rkey = %rkey, "scrobbled to teal.fm");
                }
                Err(e) => {
                    tracing::warn!(did = %link.did, "teal.fm scrobble failed: {e:#}");
                }
            }
        }
    }
}

/// Collects non-bot Discord user IDs currently listening in the bot's voice channel.
pub fn vc_listener_ids(
    cache: &serenity::Cache,
    guild_id: GuildId,
    channel_id: serenity::ChannelId,
    skip_deafened: bool,
) -> Vec<u64> {
    let Some(guild) = cache.guild(guild_id) else {
        return Vec::new();
    };
    let bot_id = cache.current_user().id;
    guild
        .voice_states
        .values()
        .filter(|vs| vs.channel_id == Some(channel_id))
        .filter(|vs| vs.user_id != bot_id)
        .filter(|vs| {
            !guild
                .members
                .get(&vs.user_id)
                .is_some_and(|m| m.user.bot)
        })
        .filter(|vs| !skip_deafened || (!vs.self_deaf && !vs.deaf))
        .map(|vs| vs.user_id.get())
        .collect()
}

pub fn scrobble_delay(duration_secs: Option<u64>) -> std::time::Duration {
    let secs = match duration_secs {
        Some(d) if d > 0 => (d / 2).clamp(5, 30),
        _ => 30,
    };
    std::time::Duration::from_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_valid_tid(s: &str) -> bool {
        let b = s.as_bytes();
        b.len() == 13
            && b"234567abcdefghij".contains(&b[0])
            && b[1..].iter().all(|c| TID_ALPHABET.contains(c))
    }

    #[test]
    fn tid_matches_navidrome_plugin_encoding() {
        assert_eq!(tid_encode(0, 0), "2222222222222");
        let a = tid_encode(1_700_000_000_000_000, 1023);
        let b = tid_encode(1_700_000_001_000_000, 0);
        assert!(is_valid_tid(&a) && is_valid_tid(&b));
        assert!(a < b);
        assert!(is_valid_tid(&tid_encode(u64::MAX, u16::MAX)));
    }

    #[test]
    fn play_rkey_is_deterministic_per_second_and_song() {
        let t1 = chrono::DateTime::from_timestamp(1_703_270_400, 100_000_000).unwrap();
        let t2 = chrono::DateTime::from_timestamp(1_703_270_400, 900_000_000).unwrap();
        assert_eq!(play_rkey(t1, "song-abc"), play_rkey(t2, "song-abc"));
        assert_ne!(play_rkey(t1, "song-abc"), play_rkey(t1, "song-xyz"));
        assert!(is_valid_tid(&play_rkey(t1, "song-abc")));
    }
}
