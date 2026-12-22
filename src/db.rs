//! SQLite persistence for ATProto OAuth sessions, P-256 keys, and Discord <-> teal.fm links.

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context as _, Result};
use jacquard_common::{
    IntoStatic as _,
    bos::BosStr,
    session::{SessionKey, SessionStoreError},
    types::did::Did,
};
use jacquard_oauth::{
    authstore::ClientAuthStore,
    keyset::Keyset,
    session::{AuthRequestData, ClientSessionData},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::subsonic::Song;

pub const QUEUE_RETENTION_MAX_AGE_SECS: i64 = 3600;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PersistedGuildQueue {
    pub voice_channel_id: u64,
    pub text_channel_id: Option<u64>,
    #[serde(default)]
    pub now_playing_message: Option<(u64, u64)>,
    pub volume: f32,
    pub paused: bool,
    pub position_secs: u64,
    pub songs: Vec<Song>,
}

#[derive(Debug, Clone)]
pub struct TealLink {
    pub discord_user_id: u64,
    pub did: String,
    pub session_id: String,
    pub handle: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavidromeLink {
    pub discord_user_id: u64,
    pub api_key: String,
    pub enabled: bool,
}

#[derive(Clone)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("opening SQLite database at {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS kv (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS oauth_sessions (
                did TEXT NOT NULL,
                session_id TEXT NOT NULL,
                data TEXT NOT NULL,
                PRIMARY KEY (did, session_id)
            );
            CREATE TABLE IF NOT EXISTS oauth_requests (
                state TEXT PRIMARY KEY,
                data TEXT NOT NULL,
                discord_user_id INTEGER,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS teal_links (
                discord_user_id INTEGER PRIMARY KEY,
                did TEXT NOT NULL,
                session_id TEXT NOT NULL,
                handle TEXT,
                enabled INTEGER NOT NULL DEFAULT 1,
                linked_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS guild_queues (
                guild_id INTEGER PRIMARY KEY,
                data TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS navidrome_links (
                discord_user_id INTEGER PRIMARY KEY,
                api_key TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                linked_at INTEGER NOT NULL
            );
            ",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn with_conn<R>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<R>) -> Result<R> {
        let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        f(&guard).map_err(anyhow::Error::from)
    }

    /// Loads the persistent ES256/P-256 keyset from SQLite, generating and saving one if absent.
    pub fn load_or_create_keyset(&self) -> Result<Keyset> {
        const KEY_NAME: &str = "atproto_keyset";
        if let Some(raw) = self.with_conn(|c| {
            c.query_row("SELECT value FROM kv WHERE key = ?1", [KEY_NAME], |r| {
                r.get::<_, String>(0)
            })
            .optional()
        })? {
            let keyset: Keyset =
                serde_json::from_str(&raw).context("parsing stored ATProto keyset")?;
            return Ok(keyset);
        }

        let keyset = Keyset::generate_es256("navi-rs-1")
            .context("generating ES256 keyset for ATProto OAuth")?;
        let raw = serde_json::to_string(&keyset)?;
        self.with_conn(|c| {
            c.execute(
                "INSERT INTO kv (key, value) VALUES (?1, ?2)",
                params![KEY_NAME, raw],
            )
        })?;
        tracing::info!("generated and persisted new P-256 ATProto OAuth keyset in SQLite");
        Ok(keyset)
    }

    pub fn set_pending_link_user(&self, state: &str, discord_user_id: u64) -> Result<()> {
        self.with_conn(|c| {
            c.execute(
                "UPDATE oauth_requests SET discord_user_id = ?2 WHERE state = ?1",
                params![state, discord_user_id as i64],
            )
        })?;
        Ok(())
    }

    pub fn take_pending_link_user(&self, state: &str) -> Result<Option<u64>> {
        self.with_conn(|c| {
            c.query_row(
                "SELECT discord_user_id FROM oauth_requests WHERE state = ?1",
                [state],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()
        })
        .map(|opt| opt.flatten().map(|id| id as u64))
    }

    pub fn upsert_teal_link(
        &self,
        discord_user_id: u64,
        did: &str,
        session_id: &str,
        handle: Option<&str>,
    ) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        self.with_conn(|c| {
            c.execute(
                "
                INSERT INTO teal_links (discord_user_id, did, session_id, handle, enabled, linked_at)
                VALUES (?1, ?2, ?3, ?4, 1, ?5)
                ON CONFLICT(discord_user_id) DO UPDATE SET
                    did = excluded.did,
                    session_id = excluded.session_id,
                    handle = COALESCE(excluded.handle, teal_links.handle),
                    linked_at = excluded.linked_at
                ",
                params![discord_user_id as i64, did, session_id, handle, now],
            )
        })?;
        Ok(())
    }

    pub fn get_teal_link(&self, discord_user_id: u64) -> Result<Option<TealLink>> {
        self.with_conn(|c| {
            c.query_row(
                "SELECT discord_user_id, did, session_id, handle, enabled FROM teal_links WHERE discord_user_id = ?1",
                [discord_user_id as i64],
                |r| {
                    Ok(TealLink {
                        discord_user_id: r.get::<_, i64>(0)? as u64,
                        did: r.get(1)?,
                        session_id: r.get(2)?,
                        handle: r.get(3)?,
                        enabled: r.get::<_, i64>(4)? != 0,
                    })
                },
            )
            .optional()
        })
    }

    pub fn set_teal_enabled(&self, discord_user_id: u64, enabled: bool) -> Result<bool> {
        let rows = self.with_conn(|c| {
            c.execute(
                "UPDATE teal_links SET enabled = ?2 WHERE discord_user_id = ?1",
                params![discord_user_id as i64, i64::from(enabled)],
            )
        })?;
        Ok(rows > 0)
    }

    pub fn delete_teal_link(&self, discord_user_id: u64) -> Result<Option<TealLink>> {
        let existing = self.get_teal_link(discord_user_id)?;
        if existing.is_some() {
            self.with_conn(|c| {
                c.execute(
                    "DELETE FROM teal_links WHERE discord_user_id = ?1",
                    [discord_user_id as i64],
                )
            })?;
        }
        Ok(existing)
    }

    pub fn enabled_links_for_users(&self, user_ids: &[u64]) -> Result<Vec<TealLink>> {
        let mut links = Vec::new();
        for &uid in user_ids {
            if let Some(link) = self.get_teal_link(uid)?
                && link.enabled
            {
                links.push(link);
            }
        }
        Ok(links)
    }

    pub fn upsert_navidrome_link(&self, discord_user_id: u64, api_key: &str) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        self.with_conn(|c| {
            c.execute(
                "
                INSERT INTO navidrome_links (discord_user_id, api_key, enabled, linked_at)
                VALUES (?1, ?2, 1, ?3)
                ON CONFLICT(discord_user_id) DO UPDATE SET
                    api_key = excluded.api_key,
                    enabled = 1,
                    linked_at = excluded.linked_at
                ",
                params![discord_user_id as i64, api_key, now],
            )
        })?;
        Ok(())
    }

    pub fn get_navidrome_link(&self, discord_user_id: u64) -> Result<Option<NavidromeLink>> {
        self.with_conn(|c| {
            c.query_row(
                "SELECT discord_user_id, api_key, enabled FROM navidrome_links WHERE discord_user_id = ?1",
                [discord_user_id as i64],
                |r| {
                    Ok(NavidromeLink {
                        discord_user_id: r.get::<_, i64>(0)? as u64,
                        api_key: r.get(1)?,
                        enabled: r.get::<_, i64>(2)? != 0,
                    })
                },
            )
            .optional()
        })
    }

    pub fn set_navidrome_enabled(&self, discord_user_id: u64, enabled: bool) -> Result<bool> {
        let rows = self.with_conn(|c| {
            c.execute(
                "UPDATE navidrome_links SET enabled = ?2 WHERE discord_user_id = ?1",
                params![discord_user_id as i64, i64::from(enabled)],
            )
        })?;
        Ok(rows > 0)
    }

    pub fn delete_navidrome_link(&self, discord_user_id: u64) -> Result<Option<NavidromeLink>> {
        let existing = self.get_navidrome_link(discord_user_id)?;
        if existing.is_some() {
            self.with_conn(|c| {
                c.execute(
                    "DELETE FROM navidrome_links WHERE discord_user_id = ?1",
                    [discord_user_id as i64],
                )
            })?;
        }
        Ok(existing)
    }

    pub fn enabled_navidrome_links_for_users(&self, user_ids: &[u64]) -> Result<Vec<NavidromeLink>> {
        let mut links = Vec::new();
        for &uid in user_ids {
            if let Some(link) = self.get_navidrome_link(uid)?
                && link.enabled
            {
                links.push(link);
            }
        }
        Ok(links)
    }
}

fn store_err(e: impl std::error::Error + Send + Sync + 'static) -> SessionStoreError {
    SessionStoreError::Other(Box::new(e))
}

impl ClientAuthStore for SqliteStore {
    async fn get_session<D: BosStr + Send + Sync>(
        &self,
        did: &Did<D>,
        session_id: &str,
    ) -> std::result::Result<Option<ClientSessionData>, SessionStoreError> {
        let did_str = did.as_ref().to_owned();
        let sid = session_id.to_owned();
        let raw = self
            .with_conn(|c| {
                c.query_row(
                    "SELECT data FROM oauth_sessions WHERE did = ?1 AND session_id = ?2",
                    params![did_str, sid],
                    |r| r.get::<_, String>(0),
                )
                .optional()
            })
            .map_err(|e| SessionStoreError::Other(e.into()))?;
        raw.map(|s| serde_json::from_str(&s).map_err(store_err))
            .transpose()
    }

    async fn upsert_session(
        &self,
        session: ClientSessionData,
    ) -> std::result::Result<(), SessionStoreError> {
        let did = session.account_did.as_str().to_owned();
        let sid = session.session_id.to_string();
        let data = serde_json::to_string(&session).map_err(store_err)?;
        self.with_conn(|c| {
            c.execute(
                "
                INSERT INTO oauth_sessions (did, session_id, data)
                VALUES (?1, ?2, ?3)
                ON CONFLICT(did, session_id) DO UPDATE SET data = excluded.data
                ",
                params![did, sid, data],
            )
        })
        .map_err(|e| SessionStoreError::Other(e.into()))?;
        Ok(())
    }

    async fn delete_session<D: BosStr + Send + Sync>(
        &self,
        did: &Did<D>,
        session_id: &str,
    ) -> std::result::Result<(), SessionStoreError> {
        let did_str = did.as_ref().to_owned();
        let sid = session_id.to_owned();
        self.with_conn(|c| {
            c.execute(
                "DELETE FROM oauth_sessions WHERE did = ?1 AND session_id = ?2",
                params![did_str, sid],
            )
        })
        .map_err(|e| SessionStoreError::Other(e.into()))?;
        Ok(())
    }

    async fn get_auth_req_info(
        &self,
        state: &str,
    ) -> std::result::Result<Option<AuthRequestData>, SessionStoreError> {
        let state = state.to_owned();
        let raw = self
            .with_conn(|c| {
                c.query_row(
                    "SELECT data FROM oauth_requests WHERE state = ?1",
                    [state],
                    |r| r.get::<_, String>(0),
                )
                .optional()
            })
            .map_err(|e| SessionStoreError::Other(e.into()))?;
        raw.map(|s| serde_json::from_str(&s).map_err(store_err))
            .transpose()
    }

    async fn save_auth_req_info(
        &self,
        auth_req_info: &AuthRequestData,
    ) -> std::result::Result<(), SessionStoreError> {
        let state = auth_req_info.state.to_string();
        let data = serde_json::to_string(auth_req_info).map_err(store_err)?;
        let now = chrono::Utc::now().timestamp();
        self.with_conn(|c| {
            c.execute(
                "
                INSERT INTO oauth_requests (state, data, created_at)
                VALUES (?1, ?2, ?3)
                ON CONFLICT(state) DO UPDATE SET data = excluded.data, created_at = excluded.created_at
                ",
                params![state, data, now],
            )
        })
        .map_err(|e| SessionStoreError::Other(e.into()))?;
        Ok(())
    }

    async fn delete_auth_req_info(
        &self,
        state: &str,
    ) -> std::result::Result<(), SessionStoreError> {
        let state = state.to_owned();
        self.with_conn(|c| c.execute("DELETE FROM oauth_requests WHERE state = ?1", [state]))
            .map_err(|e| SessionStoreError::Other(e.into()))?;
        Ok(())
    }

    async fn list_session_keys(&self) -> std::result::Result<Vec<SessionKey>, SessionStoreError> {
        let rows = self
            .with_conn(|c| {
                let mut stmt = c.prepare("SELECT did, session_id FROM oauth_sessions")?;
                let iter = stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                iter.collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| SessionStoreError::Other(e.into()))?;

        let mut keys = Vec::with_capacity(rows.len());
        for (did_str, sid) in rows {
            if let Ok(did) = Did::new(did_str.as_str()) {
                keys.push(SessionKey {
                    did: did.into_static(),
                    session_id: sid.into(),
                });
            }
        }
        Ok(keys)
    }
}

impl SqliteStore {
    pub fn save_guild_queue(&self, guild_id: u64, queue: &PersistedGuildQueue) -> Result<()> {
        let data = serde_json::to_string(queue)?;
        let now = chrono::Utc::now().timestamp();
        self.with_conn(|c| {
            c.execute(
                "
                INSERT INTO guild_queues (guild_id, data, updated_at)
                VALUES (?1, ?2, ?3)
                ON CONFLICT(guild_id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at
                ",
                params![guild_id as i64, data, now],
            )
        })?;
        Ok(())
    }

    pub fn delete_guild_queue(&self, guild_id: u64) -> Result<()> {
        self.with_conn(|c| {
            c.execute(
                "DELETE FROM guild_queues WHERE guild_id = ?1",
                params![guild_id as i64],
            )
        })?;
        Ok(())
    }

    pub fn load_all_guild_queues(&self) -> Result<Vec<(u64, PersistedGuildQueue)>> {
        let cutoff = chrono::Utc::now().timestamp() - QUEUE_RETENTION_MAX_AGE_SECS;
        self.with_conn(|c| {
            c.execute(
                "DELETE FROM guild_queues WHERE updated_at < ?1",
                params![cutoff],
            )
        })?;
        let rows = self.with_conn(|c| {
            let mut stmt = c.prepare("SELECT guild_id, data FROM guild_queues")?;
            let iter = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            iter.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let mut out = Vec::with_capacity(rows.len());
        for (gid, raw) in rows {
            match serde_json::from_str::<PersistedGuildQueue>(&raw) {
                Ok(q) => out.push((gid as u64, q)),
                Err(e) => tracing::warn!(guild = gid, "ignoring corrupt saved queue: {e}"),
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guild_queue_round_trips_and_deletes() {
        let store = SqliteStore::open(Path::new(":memory:")).unwrap();
        let queue = PersistedGuildQueue {
            voice_channel_id: 111,
            text_channel_id: Some(222),
            now_playing_message: Some((222, 333)),
            volume: 0.75,
            paused: true,
            position_secs: 42,
            songs: vec![Song {
                id: "s1".into(),
                title: "Track One".into(),
                artist: Some("Artist".into()),
                album: Some("Album".into()),
                album_id: None,
                artist_id: None,
                artists: Vec::new(),
                duration: Some(180),
                cover_art: None,
                track: Some(1),
                year: Some(2024),
                isrc: Vec::new(),
                music_brainz_id: None,
            }],
        };

        store.save_guild_queue(99, &queue).unwrap();
        let loaded = store.load_all_guild_queues().unwrap();
        assert_eq!(loaded, vec![(99, queue)]);

        store.delete_guild_queue(99).unwrap();
        assert!(store.load_all_guild_queues().unwrap().is_empty());
    }

    #[test]
    fn expired_guild_queues_are_pruned_on_load() {
        let store = SqliteStore::open(Path::new(":memory:")).unwrap();
        let queue = PersistedGuildQueue {
            voice_channel_id: 111,
            text_channel_id: None,
            now_playing_message: None,
            volume: 1.0,
            paused: false,
            position_secs: 0,
            songs: Vec::new(),
        };
        store.save_guild_queue(55, &queue).unwrap();
        let expired_at = chrono::Utc::now().timestamp() - QUEUE_RETENTION_MAX_AGE_SECS - 10;
        store
            .with_conn(|c| {
                c.execute(
                    "UPDATE guild_queues SET updated_at = ?1 WHERE guild_id = 55",
                    params![expired_at],
                )
            })
            .unwrap();
        assert!(store.load_all_guild_queues().unwrap().is_empty());
    }

    #[test]
    fn navidrome_link_crud_and_filter() {
        let store = SqliteStore::open(Path::new(":memory:")).unwrap();
        assert!(store.get_navidrome_link(42).unwrap().is_none());

        store.upsert_navidrome_link(42, "nds_secret123").unwrap();
        let link = store.get_navidrome_link(42).unwrap().unwrap();
        assert_eq!(link.api_key, "nds_secret123");
        assert!(link.enabled);

        assert_eq!(store.enabled_navidrome_links_for_users(&[42, 99]).unwrap().len(), 1);
        assert!(store.set_navidrome_enabled(42, false).unwrap());
        assert!(store.enabled_navidrome_links_for_users(&[42]).unwrap().is_empty());

        let removed = store.delete_navidrome_link(42).unwrap();
        assert!(removed.is_some());
        assert!(store.get_navidrome_link(42).unwrap().is_none());
    }
}
