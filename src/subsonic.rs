//! A small client for the Subsonic API as served by Navidrome.
//!
//! Only the endpoints the bot needs are implemented. Every request authenticates
//! with the salted-token scheme (`t = md5(password + salt)`), so the password
//! itself never goes over the wire.

use std::fmt;

use anyhow::{Context as _, Result, anyhow, bail};
use rand::distr::{Alphanumeric, SampleString};
use reqwest::Url;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

pub const API_VERSION: &str = "1.16.1";
pub const CLIENT_NAME: &str = "navi-rs";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Song {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_id: Option<String>,
    pub artist_id: Option<String>,
    /// Every credited artist (OpenSubsonic; Navidrome fills this in).
    #[serde(default)]
    pub artists: Vec<ArtistRef>,
    /// Length in seconds.
    pub duration: Option<u64>,
    pub cover_art: Option<String>,
    pub track: Option<u32>,
    pub year: Option<i32>,
    pub music_brainz_id: Option<String>,
    #[serde(default)]
    pub isrc: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistRef {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub music_brainz_id: Option<String>,
}

impl Song {
    /// Whether `artist_id` is credited on this song.
    pub fn is_by(&self, artist_id: &str) -> bool {
        self.artist_id.as_deref() == Some(artist_id)
            || self.artists.iter().any(|a| a.id == artist_id)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Album {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub artist: Option<String>,
    pub year: Option<i32>,
    pub song_count: Option<u32>,
    pub duration: Option<u64>,
    pub cover_art: Option<String>,
    pub music_brainz_id: Option<String>,
    #[serde(default)]
    pub song: Vec<Song>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artist {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub album_count: Option<u32>,
    pub cover_art: Option<String>,
    pub music_brainz_id: Option<String>,
    #[serde(default)]
    pub album: Vec<Album>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub owner: Option<String>,
    pub song_count: Option<u32>,
    pub duration: Option<u64>,
    pub cover_art: Option<String>,
    #[serde(default)]
    pub entry: Vec<Song>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    #[serde(default)]
    pub artist: Vec<Artist>,
    #[serde(default)]
    pub album: Vec<Album>,
    #[serde(default)]
    pub song: Vec<Song>,
}

#[derive(Deserialize)]
struct PlaylistList {
    #[serde(default)]
    playlist: Vec<Playlist>,
}

#[derive(Deserialize)]
struct SongList {
    #[serde(default)]
    song: Vec<Song>,
}

/// An error reported by the server inside a `status: "failed"` response.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiError {
    pub code: i64,
    pub message: String,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Navidrome error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for ApiError {}

/// How Navidrome should encode streams for the bot.
#[derive(Debug, Clone, Default)]
pub struct StreamOptions {
    /// `format` parameter: e.g. `mp3`, `opus`, or `raw` for the original file.
    pub format: Option<String>,
    /// `maxBitRate` parameter in kbps.
    pub max_bitrate: Option<u32>,
}

#[derive(Clone)]
enum SubsonicAuth {
    Password { user: String, password: String },
    ApiKey { api_key: String },
}

#[derive(Clone)]
pub struct Subsonic {
    http: reqwest::Client,
    rest: Url,
    auth: SubsonicAuth,
    stream: StreamOptions,
}

impl fmt::Debug for Subsonic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("Subsonic");
        s.field("rest", &self.rest.as_str());
        match &self.auth {
            SubsonicAuth::Password { user, .. } => {
                s.field("user", user);
            }
            SubsonicAuth::ApiKey { .. } => {
                s.field("auth", &"apiKey");
            }
        }
        s.finish_non_exhaustive()
    }
}

/// `md5(password + salt)` as lowercase hex, per the Subsonic auth spec.
pub fn auth_token(password: &str, salt: &str) -> String {
    format!("{:x}", md5::compute(format!("{password}{salt}")))
}

/// Normalises a server address to its `/rest/` endpoint base. Accepts the
/// address with or without a trailing slash or `/rest`, and with a subpath.
pub fn rest_base(server: &str) -> Result<Url> {
    let mut url = Url::parse(server.trim()).context("NAVIDROME_URL is not a valid URL")?;
    if url.cannot_be_a_base() || !matches!(url.scheme(), "http" | "https") {
        bail!("NAVIDROME_URL must be an http(s) URL, got `{server}`");
    }
    let path = url.path().trim_end_matches('/');
    let path = path.strip_suffix("/rest").unwrap_or(path).to_owned();
    url.set_path(&format!("{path}/rest/"));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// Unwraps a `subsonic-response` envelope and deserialises the payload under
/// `key`. A missing key is treated as an empty object, which is how Navidrome
/// answers searches with no hits.
pub fn parse_response<T: DeserializeOwned>(body: Value, key: &str) -> Result<T> {
    let mut response = check_response(body)?;
    let payload = response
        .get_mut(key)
        .map(Value::take)
        .unwrap_or_else(|| Value::Object(Default::default()));
    serde_json::from_value(payload)
        .with_context(|| format!("unexpected `{key}` payload from Navidrome"))
}

fn check_response(mut body: Value) -> Result<Value> {
    let response = body
        .get_mut("subsonic-response")
        .map(Value::take)
        .context("response is missing `subsonic-response`")?;
    if response.get("status").and_then(Value::as_str) == Some("ok") {
        return Ok(response);
    }
    let error = response.get("error");
    Err(ApiError {
        code: error
            .and_then(|e| e.get("code"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        message: error
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("unknown error")
            .to_owned(),
    }
    .into())
}

impl Subsonic {
    pub fn new(
        http: reqwest::Client,
        server: &str,
        user: impl Into<String>,
        password: impl Into<String>,
        stream: StreamOptions,
    ) -> Result<Self> {
        Ok(Self {
            http,
            rest: rest_base(server)?,
            auth: SubsonicAuth::Password {
                user: user.into(),
                password: password.into(),
            },
            stream,
        })
    }

    /// Builds an authenticated URL for `endpoint` with extra query `params`.
    ///
    /// The URL carries a login token or API key, so never show it to Discord users.
    pub fn url(&self, endpoint: &str, params: &[(&str, &str)]) -> Url {
        let mut url = self
            .rest
            .join(endpoint)
            .expect("endpoint names are valid relative URLs");
        let mut q = url.query_pairs_mut();
        match &self.auth {
            SubsonicAuth::Password { user, password } => {
                let salt = Alphanumeric.sample_string(&mut rand::rng(), 16);
                let token = auth_token(password, &salt);
                q.append_pair("u", user)
                    .append_pair("t", &token)
                    .append_pair("s", &salt);
            }
            SubsonicAuth::ApiKey { api_key } => {
                q.append_pair("apiKey", api_key);
            }
        }
        q.append_pair("v", API_VERSION)
            .append_pair("c", CLIENT_NAME)
            .append_pair("f", "json")
            .extend_pairs(params);
        drop(q);
        url
    }

    async fn call<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        key: &str,
        params: &[(&str, &str)],
    ) -> Result<T> {
        // reqwest errors print the URL, which holds the auth token: strip it.
        let response = self
            .http
            .get(self.url(endpoint, params))
            .send()
            .await
            .map_err(|e| anyhow!(e.without_url()))
            .with_context(|| format!("couldn't reach Navidrome (`{endpoint}`)"))?;
        let status = response.status();
        if !status.is_success() {
            bail!("Navidrome answered `{endpoint}` with HTTP {status}");
        }
        let body: Value = response
            .json()
            .await
            .map_err(|e| anyhow!(e.without_url()))
            .with_context(|| format!("Navidrome sent an unreadable `{endpoint}` response"))?;
        parse_response(body, key)
    }

    /// Returns a client pointing at the same server authenticated with an OpenSubsonic API key.
    pub fn with_api_key(&self, api_key: impl Into<String>) -> Self {
        Self {
            http: self.http.clone(),
            rest: self.rest.clone(),
            auth: SubsonicAuth::ApiKey {
                api_key: api_key.into(),
            },
            stream: self.stream.clone(),
        }
    }

    /// Checks the server is reachable and the credentials work.
    pub async fn ping(&self) -> Result<()> {
        self.call::<Value>("ping", "ping", &[]).await.map(drop)
    }

    /// Reports playback (`submission = false`) or a completed scrobble (`submission = true`).
    pub async fn scrobble(&self, id: &str, submission: bool, time_ms: Option<i64>) -> Result<()> {
        let submission = if submission { "true" } else { "false" };
        let time_str = time_ms.map(|t| t.to_string());
        let mut params = vec![("id", id), ("submission", submission)];
        if let Some(time) = &time_str {
            params.push(("time", time.as_str()));
        }
        self.call::<Value>("scrobble", "scrobble", &params)
            .await
            .map(drop)
    }

    pub async fn search(
        &self,
        query: &str,
        songs: u32,
        albums: u32,
        artists: u32,
    ) -> Result<SearchResult> {
        let (songs, albums, artists) = (songs.to_string(), albums.to_string(), artists.to_string());
        self.call(
            "search3",
            "searchResult3",
            &[
                ("query", query),
                ("songCount", &songs),
                ("albumCount", &albums),
                ("artistCount", &artists),
            ],
        )
        .await
    }

    pub async fn song(&self, id: &str) -> Result<Song> {
        self.call("getSong", "song", &[("id", id)]).await
    }

    /// An album with its songs.
    pub async fn album(&self, id: &str) -> Result<Album> {
        self.call("getAlbum", "album", &[("id", id)]).await
    }

    /// An artist with their albums (without songs).
    pub async fn artist(&self, id: &str) -> Result<Artist> {
        self.call("getArtist", "artist", &[("id", id)]).await
    }

    /// Everything by an artist: their albums oldest first, then songs they
    /// are credited on elsewhere (features, compilations). Artists who only
    /// appear as track artists have no albums of their own.
    pub async fn artist_songs(&self, id: &str) -> Result<(Artist, Vec<Song>)> {
        let mut artist = self.artist(id).await?;
        artist.album.sort_by_key(|a| a.year.unwrap_or(i32::MAX));
        let mut songs = Vec::new();
        for album in &artist.album {
            songs.extend(self.album(&album.id).await?.song);
        }
        let mut seen: std::collections::HashSet<String> =
            songs.iter().map(|s| s.id.clone()).collect();
        let found = self.search(&artist.name, 500, 0, 0).await?;
        songs.extend(
            found
                .song
                .into_iter()
                .filter(|s| s.is_by(id) && seen.insert(s.id.clone())),
        );
        Ok((artist, songs))
    }

    /// Playlists visible to the bot's user (without entries).
    pub async fn playlists(&self) -> Result<Vec<Playlist>> {
        let list: PlaylistList = self.call("getPlaylists", "playlists", &[]).await?;
        Ok(list.playlist)
    }

    /// A playlist with its entries.
    pub async fn playlist(&self, id: &str) -> Result<Playlist> {
        self.call("getPlaylist", "playlist", &[("id", id)]).await
    }

    pub async fn random_songs(&self, size: u32) -> Result<Vec<Song>> {
        let size = size.to_string();
        let list: SongList = self
            .call("getRandomSongs", "randomSongs", &[("size", &size)])
            .await?;
        Ok(list.song)
    }

    /// The authenticated stream URL for a song, honouring the stream options.
    pub fn stream_url(&self, id: &str) -> Url {
        let bitrate = self.stream.max_bitrate.map(|b| b.to_string());
        let mut params = vec![("id", id)];
        if let Some(format) = &self.stream.format {
            params.push(("format", format));
        }
        if let Some(bitrate) = &bitrate {
            params.push(("maxBitRate", bitrate));
        }
        self.url("stream", &params)
    }

    /// Downloads cover art, returning the bytes and a file extension.
    pub async fn cover_art(&self, id: &str, size: u32) -> Result<(Vec<u8>, &'static str)> {
        let size = size.to_string();
        let response = self
            .http
            .get(self.url("getCoverArt", &[("id", id), ("size", &size)]))
            .send()
            .await
            .map_err(|e| anyhow!(e.without_url()))?;
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if !response.status().is_success() || !content_type.starts_with("image/") {
            bail!(
                "no cover art for `{id}` ({}, {content_type})",
                response.status()
            );
        }
        let ext = match content_type.as_str() {
            "image/png" => "png",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => "jpg",
        };
        let bytes = response
            .bytes()
            .await
            .map_err(|e| anyhow!(e.without_url()))?;
        Ok((bytes.to_vec(), ext))
    }
}

/// Filters playlists by case-insensitive substring match on the name.
pub fn matching_playlists(playlists: Vec<Playlist>, partial: &str) -> Vec<Playlist> {
    let needle = partial.trim().to_lowercase();
    if needle.is_empty() {
        return playlists;
    }
    playlists
        .into_iter()
        .filter(|p| p.name.to_lowercase().contains(&needle))
        .collect()
}

/// Fetches playlists visible to `user` (if linked) merged with those visible to `bot`,
/// deduplicated by playlist ID. Falls back to `bot` if the user's request fails.
pub async fn playlists_for_user(user: Option<&Subsonic>, bot: &Subsonic) -> Result<Vec<Playlist>> {
    let Some(user) = user else {
        return bot.playlists().await;
    };

    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    let mut user_ok = false;

    match user.playlists().await {
        Ok(list) => {
            user_ok = true;
            for p in list {
                if seen.insert(p.id.clone()) {
                    merged.push(p);
                }
            }
        }
        Err(e) => {
            tracing::warn!("user playlists fetch failed, falling back to bot: {e:#}");
        }
    }

    match bot.playlists().await {
        Ok(list) => {
            for p in list {
                if seen.insert(p.id.clone()) {
                    merged.push(p);
                }
            }
        }
        Err(e) if !user_ok => return Err(e),
        Err(e) => {
            tracing::warn!("bot playlists fetch failed, using user playlists only: {e:#}");
        }
    }

    Ok(merged)
}

/// Fetches a playlist by ID using `user`'s credentials first (for private user playlists),
/// falling back to `bot` if not found or inaccessible to the user.
pub async fn playlist_for_user(
    id: &str,
    user: Option<&Subsonic>,
    bot: &Subsonic,
) -> Result<Playlist> {
    if let Some(user) = user {
        match user.playlist(id).await {
            Ok(playlist) => return Ok(playlist),
            Err(e) => {
                tracing::debug!("user playlist fetch for `{id}` failed, trying bot: {e:#}");
            }
        }
    }
    bot.playlist(id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn token_matches_spec_example() {
        // Example from http://www.subsonic.org/pages/api.jsp
        assert_eq!(
            auth_token("sesame", "c19b2d"),
            "26719a1196d2a940705a59634eb18eab"
        );
    }

    #[test]
    fn rest_base_normalises_addresses() {
        for (input, want) in [
            (
                "https://music.example.com",
                "https://music.example.com/rest/",
            ),
            (
                "https://music.example.com/",
                "https://music.example.com/rest/",
            ),
            (
                "https://music.example.com/rest",
                "https://music.example.com/rest/",
            ),
            (
                "http://host:4533/navidrome/",
                "http://host:4533/navidrome/rest/",
            ),
            ("https://x.org/nd/rest/?a=b", "https://x.org/nd/rest/"),
        ] {
            assert_eq!(rest_base(input).unwrap().as_str(), want, "{input}");
        }
        assert!(rest_base("music.example.com").is_err());
        assert!(rest_base("ftp://music.example.com").is_err());
    }

    fn client() -> Subsonic {
        Subsonic::new(
            reqwest::Client::new(),
            "https://music.example.com/",
            "bot",
            "hunter2",
            StreamOptions {
                format: Some("mp3".into()),
                max_bitrate: Some(192),
            },
        )
        .unwrap()
    }

    #[test]
    fn urls_carry_salted_token_not_password() {
        let url = client().stream_url("song 1");
        assert_eq!(url.path(), "/rest/stream");
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["id"], "song 1");
        assert_eq!(q["format"], "mp3");
        assert_eq!(q["maxBitRate"], "192");
        assert_eq!(q["u"], "bot");
        assert_eq!(q["t"], auth_token("hunter2", &q["s"]));
        assert_eq!(q["s"].len(), 16);
        assert!(!url.as_str().contains("hunter2"));
    }

    #[test]
    fn api_key_urls_omit_password_params() {
        let url = client().with_api_key("nds_testkey123").url("scrobble", &[("id", "s1"), ("submission", "true")]);
        assert_eq!(url.path(), "/rest/scrobble");
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(q["apiKey"], "nds_testkey123");
        assert_eq!(q["id"], "s1");
        assert_eq!(q["submission"], "true");
        assert!(!q.contains_key("u"));
        assert!(!q.contains_key("t"));
        assert!(!q.contains_key("s"));
    }

    #[test]
    fn parses_search_results() {
        let body = json!({"subsonic-response": {
            "status": "ok", "version": "1.16.1",
            "searchResult3": {
                "song": [{"id": "s1", "title": "Song", "artist": "A", "album": "B",
                          "albumId": "al1", "duration": 302, "coverArt": "mf-s1",
                          "track": 1, "year": 2020, "isDir": false}],
                "album": [{"id": "al1", "name": "B", "artist": "A", "songCount": 1}]
            }
        }});
        let result: SearchResult = parse_response(body, "searchResult3").unwrap();
        assert_eq!(result.song.len(), 1);
        assert_eq!(result.song[0].duration, Some(302));
        assert_eq!(result.song[0].cover_art.as_deref(), Some("mf-s1"));
        assert_eq!(result.album[0].song_count, Some(1));
        assert!(result.artist.is_empty());
    }

    #[test]
    fn song_credits() {
        let song: Song = serde_json::from_value(json!({
            "id": "s1", "title": "T", "artistId": "main",
            "artists": [{"id": "main", "name": "Main"}, {"id": "feat", "name": "Feat"}]
        }))
        .unwrap();
        assert!(song.is_by("main") && song.is_by("feat") && !song.is_by("other"));
    }

    #[test]
    fn empty_search_is_empty_not_error() {
        let body = json!({"subsonic-response": {"status": "ok", "searchResult3": {}}});
        let result: SearchResult = parse_response(body, "searchResult3").unwrap();
        assert_eq!(result, SearchResult::default());
        let body = json!({"subsonic-response": {"status": "ok"}});
        let result: SearchResult = parse_response(body, "searchResult3").unwrap();
        assert_eq!(result, SearchResult::default());
    }

    #[test]
    fn failed_status_becomes_api_error() {
        let body = json!({"subsonic-response": {
            "status": "failed",
            "error": {"code": 40, "message": "Wrong username or password"}
        }});
        let err = parse_response::<Value>(body, "ping").unwrap_err();
        let api = err.downcast_ref::<ApiError>().unwrap();
        assert_eq!(api.code, 40);
        assert_eq!(
            err.to_string(),
            "Navidrome error 40: Wrong username or password"
        );
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(parse_response::<Value>(json!({"nope": 1}), "ping").is_err());
    }

    #[test]
    fn matching_playlists_is_case_insensitive_substring() {
        let mk = |id: &str, name: &str| Playlist {
            id: id.into(),
            name: name.into(),
            owner: None,
            song_count: None,
            duration: None,
            cover_art: None,
            entry: Vec::new(),
        };
        let all = vec![
            mk("1", "Late Night Jazz"),
            mk("2", "Jazz Classics"),
            mk("3", "Road Trip"),
        ];
        let matched: Vec<_> = matching_playlists(all.clone(), "jazz")
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(matched, vec!["1", "2"]);
        assert_eq!(matching_playlists(all, "  ").len(), 3);
    }
}
