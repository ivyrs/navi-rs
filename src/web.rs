//! HTTP/API server for the Discord Activity frontend.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{
        FromRequestParts, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use poise::serenity_prelude::{self as serenity, ChannelId, GuildId, UserId};
use rand::{RngCore as _, seq::SliceRandom};
use serde::{Deserialize, Serialize};
use songbird::{Songbird, tracks::PlayMode};
use tower_http::services::{ServeDir, ServeFile};

use crate::{
    GuildStates, Subsonic, TealClient,
    player::{self, song_of},
    subsonic::{Album, Artist, Playlist, Song, matching_playlists, playlist_for_user, playlists_for_user},
};

#[derive(Clone)]
pub struct WebState {
    pub subsonic: Subsonic,
    pub http: reqwest::Client,
    pub serenity_http: Arc<serenity::Http>,
    pub serenity_cache: Arc<serenity::Cache>,
    pub guilds: Arc<GuildStates>,
    pub songbird: Arc<Songbird>,
    pub teal: Arc<TealClient>,
    pub app_id: Arc<OnceLock<u64>>,
    pub dev_guild_id: Option<u64>,
    pub oauth_secret: Option<String>,
    pub public_url: Option<String>,
    pub sessions: Arc<SessionStore>,
}

const SESSION_COOKIE: &str = "navi_session";
const SESSION_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const OAUTH_STATE_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug)]
pub struct DiscordSession {
    pub user_id: u64,
    pub username: String,
    pub expires_at: Instant,
}

#[derive(Default)]
pub struct SessionStore {
    sessions: StdMutex<HashMap<String, DiscordSession>>,
    oauth_states: StdMutex<HashMap<String, Instant>>,
}

impl SessionStore {
    fn random_token() -> String {
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn create_session(&self, user_id: u64, username: String) -> String {
        let token = Self::random_token();
        let now = Instant::now();
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, s| s.expires_at > now);
        map.insert(
            token.clone(),
            DiscordSession {
                user_id,
                username,
                expires_at: now + SESSION_TTL,
            },
        );
        token
    }

    pub fn get_session(&self, token: &str) -> Option<DiscordSession> {
        let now = Instant::now();
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = map.get(token) {
            if session.expires_at > now {
                return Some(session.clone());
            }
            map.remove(token);
        }
        None
    }

    pub fn remove_session(&self, token: &str) {
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(token);
    }

    pub fn create_oauth_state(&self) -> String {
        let state = Self::random_token();
        let now = Instant::now();
        let mut map = self.oauth_states.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, exp| *exp > now);
        map.insert(state.clone(), now + OAUTH_STATE_TTL);
        state
    }

    pub fn take_oauth_state(&self, state: &str) -> bool {
        let now = Instant::now();
        let mut map = self.oauth_states.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, exp| *exp > now);
        map.remove(state).is_some()
    }
}

struct AuthUser(DiscordSession);

impl FromRequestParts<WebState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &WebState,
    ) -> Result<Self, Self::Rejection> {
        let token = extract_session_token(&parts.headers)
            .or_else(|| extract_query_token(parts.uri.query()));
        let session = token
            .as_deref()
            .and_then(|t| state.sessions.get_session(t))
            .ok_or_else(|| {
                ApiError(StatusCode::UNAUTHORIZED, "Discord sign-in required.".into())
            })?;
        Ok(Self(session))
    }
}

fn extract_query_token(query: Option<&str>) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "token"
            && !v.is_empty()
        {
            return Some(v.to_owned());
        }
    }
    None
}

fn extract_session_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(token) = auth.strip_prefix("Bearer ")
    {
        let token = token.trim();
        if !token.is_empty() {
            return Some(token.to_owned());
        }
    }
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in cookie_header.split(';') {
        if let Some((name, val)) = part.trim().split_once('=')
            && name.trim() == SESSION_COOKIE
        {
            let val = val.trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

fn session_cookie(state: &WebState, token: &str, max_age: Option<u64>) -> String {
    let secure = state
        .public_url
        .as_deref()
        .is_some_and(|u| u.starts_with("https://"));
    let mut cookie = format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax");
    if secure {
        cookie.push_str("; Secure");
    }
    if let Some(secs) = max_age {
        cookie.push_str(&format!("; Max-Age={secs}"));
    }
    cookie
}

struct ApiError(StatusCode, String);

impl ApiError {
    fn bad_request(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }

    fn internal(err: impl std::fmt::Display) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if self.0.is_server_error() {
            tracing::error!(status = %self.0, "API error: {}", self.1);
        } else {
            tracing::warn!(status = %self.0, "API client error: {}", self.1);
        }
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

pub fn router(state: WebState) -> Router {
    let static_files =
        ServeDir::new("web/dist").not_found_service(ServeFile::new("web/dist/index.html"));

    Router::new()
        .route("/api/config", get(get_config))
        .route("/api/token", post(exchange_token))
        .route("/api/me", get(get_me))
        .route("/auth/discord/login", get(discord_login))
        .route("/auth/discord/callback", get(discord_callback))
        .route("/auth/logout", post(logout))
        .route("/api/search", get(search))
        .route("/api/playlists", get(get_playlists))
        .route("/api/cover/{id}", get(cover))
        .route("/api/queue", get(get_queue))
        .route("/api/ws", get(ws_handler))
        .route("/api/queue/join", post(join_voice))
        .route("/api/queue/enqueue", post(enqueue))
        .route("/api/queue/skip", post(skip))
        .route("/api/queue/pause", post(pause))
        .route("/api/queue/resume", post(resume))
        .route("/api/queue/shuffle", post(shuffle))
        .route("/api/queue/move", post(move_track))
        .route("/api/queue/remove", post(remove))
        .route("/api/queue/volume", post(volume))
        .route("/api/teal/status", get(teal_status))
        .route("/api/teal/link", post(teal_link))
        .route("/api/teal/toggle", post(teal_toggle))
        .route("/api/teal/unlink", post(teal_unlink))
        .route("/oauth/client-metadata.json", get(oauth_client_metadata))
        .route("/oauth/jwks.json", get(oauth_jwks))
        .route("/oauth/callback", get(oauth_callback))
        .with_state(state)
        .fallback_service(static_files)
}

pub async fn serve(addr: SocketAddr, state: WebState) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("Activity HTTP server listening on http://{addr}");
    axum::serve(listener, router(state)).await?;
    Ok(())
}

#[derive(Serialize)]
struct ConfigResponse {
    client_id: Option<String>,
    dev_guild_id: Option<String>,
    discord_oauth_enabled: bool,
}

async fn get_config(State(state): State<WebState>) -> Json<ConfigResponse> {
    Json(ConfigResponse {
        client_id: state.app_id.get().map(|id| id.to_string()),
        dev_guild_id: state.dev_guild_id.map(|id| id.to_string()),
        discord_oauth_enabled: state.oauth_secret.is_some(),
    })
}

fn discord_credentials(state: &WebState) -> Result<(String, &str), ApiError> {
    let client_id = state
        .app_id
        .get()
        .ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "Discord not ready yet".into()))?
        .to_string();
    let client_secret = state.oauth_secret.as_deref().ok_or_else(|| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DISCORD_OAUTH_SECRET is not configured".into(),
        )
    })?;
    Ok((client_id, client_secret))
}

async fn fetch_discord_user(
    http: &reqwest::Client,
    access_token: &str,
) -> Result<(u64, String), ApiError> {
    let resp = http
        .get("https://discord.com/api/users/@me")
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("Discord user fetch failed: {e}")))?;
    let status = resp.status();
    let user: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("Invalid Discord user JSON: {e}")))?;
    if !status.is_success() {
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            format!("Discord user error ({status}): {user}"),
        ));
    }
    let id = user["id"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| ApiError(StatusCode::BAD_GATEWAY, "Missing user id from Discord".into()))?;
    let username = user["username"]
        .as_str()
        .unwrap_or("Discord User")
        .to_owned();
    Ok((id, username))
}

async fn exchange_discord_code(
    state: &WebState,
    code: &str,
    redirect_uri: Option<&str>,
) -> Result<String, ApiError> {
    let (client_id, client_secret) = discord_credentials(state)?;
    let mut form = vec![
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret),
        ("grant_type", "authorization_code"),
        ("code", code),
    ];
    if let Some(uri) = redirect_uri {
        form.push(("redirect_uri", uri));
    }
    let resp = state
        .http
        .post("https://discord.com/api/oauth2/token")
        .form(&form)
        .send()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("Discord token request failed: {e}")))?;

    let status = resp.status();
    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("Invalid Discord token response: {e}")))?;

    if !status.is_success() {
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            format!("Discord OAuth error ({status}): {json}"),
        ));
    }

    json["access_token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ApiError(StatusCode::BAD_GATEWAY, "Missing access_token in response".into()))
}

fn discord_redirect_uri(state: &WebState, headers: &HeaderMap) -> Result<String, ApiError> {
    if let Some(base) = &state.public_url {
        return Ok(format!("{base}/auth/discord/callback"));
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::bad_request("Missing Host header; set PUBLIC_URL."))?;
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_else(|| {
            if host.starts_with("localhost") || host.starts_with("127.0.0.1") {
                "http"
            } else {
                "https"
            }
        });
    Ok(format!("{proto}://{host}/auth/discord/callback"))
}

#[derive(Deserialize)]
struct TokenRequest {
    code: String,
}

#[derive(Serialize)]
struct TokenResponse {
    access_token: String,
    session_token: String,
}

async fn exchange_token(
    State(state): State<WebState>,
    Json(body): Json<TokenRequest>,
) -> Result<Response, ApiError> {
    let access_token = exchange_discord_code(&state, &body.code, None).await?;
    let (user_id, username) = fetch_discord_user(&state.http, &access_token).await?;
    let session_token = state.sessions.create_session(user_id, username);
    let cookie = session_cookie(&state, &session_token, Some(SESSION_TTL.as_secs()));
    Ok((
        [(header::SET_COOKIE, cookie)],
        Json(TokenResponse {
            access_token,
            session_token,
        }),
    )
        .into_response())
}

async fn discord_login(
    State(state): State<WebState>,
    headers: HeaderMap,
) -> Result<Redirect, ApiError> {
    let (client_id, _) = discord_credentials(&state)?;
    let redirect_uri = discord_redirect_uri(&state, &headers)?;
    let oauth_state = state.sessions.create_oauth_state();
    let url = reqwest::Url::parse_with_params(
        "https://discord.com/oauth2/authorize",
        &[
            ("client_id", client_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", redirect_uri.as_str()),
            ("scope", "identify"),
            ("state", oauth_state.as_str()),
        ],
    )
    .map_err(ApiError::internal)?;
    Ok(Redirect::temporary(url.as_str()))
}

#[derive(Deserialize)]
struct DiscordCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn discord_callback(
    State(state): State<WebState>,
    headers: HeaderMap,
    Query(query): Query<DiscordCallbackQuery>,
) -> Response {
    if let Some(err) = query.error {
        let desc = query.error_description.unwrap_or_default();
        return (
            StatusCode::BAD_REQUEST,
            Html(format!(
                "<html><body style='font-family:sans-serif;background:#1e1f22;color:#f2f3f5;padding:32px'>\
                 <h2>Discord sign-in cancelled</h2><p>{err}: {desc}</p>\
                 <p><a href='/' style='color:#7289da'>Back to navi-rs</a></p></body></html>"
            )),
        )
            .into_response();
    }
    let (Some(code), Some(oauth_state)) = (query.code, query.state) else {
        return (
            StatusCode::BAD_REQUEST,
            Html("<h2>Missing OAuth code or state</h2>".to_owned()),
        )
            .into_response();
    };
    if !state.sessions.take_oauth_state(&oauth_state) {
        return (
            StatusCode::BAD_REQUEST,
            Html("<h2>Expired or invalid OAuth state. Please try signing in again.</h2>".to_owned()),
        )
            .into_response();
    }
    let redirect_uri = match discord_redirect_uri(&state, &headers) {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    let access_token = match exchange_discord_code(&state, &code, Some(&redirect_uri)).await {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let (user_id, username) = match fetch_discord_user(&state.http, &access_token).await {
        Ok(u) => u,
        Err(e) => return e.into_response(),
    };
    let session_token = state.sessions.create_session(user_id, username);
    let cookie = session_cookie(&state, &session_token, Some(SESSION_TTL.as_secs()));
    ([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response()
}

async fn logout(State(state): State<WebState>, headers: HeaderMap) -> Response {
    if let Some(token) = extract_session_token(&headers) {
        state.sessions.remove_session(&token);
    }
    let cookie = session_cookie(&state, "", Some(0));
    ([(header::SET_COOKIE, cookie)], StatusCode::NO_CONTENT).into_response()
}

#[derive(Serialize)]
struct MeUser {
    id: String,
    username: String,
}

#[derive(Serialize)]
struct MeVoice {
    guild_id: String,
    guild_name: String,
    channel_id: String,
    channel_name: Option<String>,
}

#[derive(Serialize)]
struct MeGuild {
    id: String,
    name: String,
}

#[derive(Serialize)]
struct MeResponse {
    user: MeUser,
    voice: Option<MeVoice>,
    guilds: Vec<MeGuild>,
}

async fn get_me(
    AuthUser(session): AuthUser,
    State(state): State<WebState>,
) -> Json<MeResponse> {
    let uid = UserId::new(session.user_id);
    let mut voice = None;
    let mut guilds = Vec::new();
    for gid in state.serenity_cache.guilds() {
        let Some(guild) = state.serenity_cache.guild(gid) else {
            continue;
        };
        if voice.is_none()
            && let Some(vc_id) = guild.voice_states.get(&uid).and_then(|vs| vs.channel_id)
        {
            let channel_name = guild.channels.get(&vc_id).map(|c| c.name.clone());
            voice = Some(MeVoice {
                guild_id: gid.to_string(),
                guild_name: guild.name.clone(),
                channel_id: vc_id.to_string(),
                channel_name,
            });
        }
        if guild.members.contains_key(&uid) || guild.voice_states.contains_key(&uid) {
            guilds.push(MeGuild {
                id: gid.to_string(),
                name: guild.name.clone(),
            });
        }
    }
    Json(MeResponse {
        user: MeUser {
            id: session.user_id.to_string(),
            username: session.username,
        },
        voice,
        guilds,
    })
}

fn user_subsonic(state: &WebState, user_id: u64) -> Option<Subsonic> {
    match state.teal.db.get_navidrome_link(user_id) {
        Ok(Some(link)) => Some(state.subsonic.with_api_key(link.api_key)),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(user_id, "failed to look up Navidrome link: {e:#}");
            None
        }
    }
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

#[derive(Serialize, Default)]
struct WebSearchResponse {
    artist: Vec<Artist>,
    album: Vec<Album>,
    song: Vec<Song>,
    playlist: Vec<Playlist>,
}

async fn search(
    AuthUser(session): AuthUser,
    State(state): State<WebState>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<WebSearchResponse>, ApiError> {
    let q = query.q.trim();
    if q.is_empty() {
        return Ok(Json(WebSearchResponse::default()));
    }
    let user_client = user_subsonic(&state, session.user_id);
    let result = state
        .subsonic
        .search(q, 15, 10, 5)
        .await
        .map_err(ApiError::internal)?;
    let playlist = match playlists_for_user(user_client.as_ref(), &state.subsonic).await {
        Ok(all) => matching_playlists(all, q),
        Err(e) => {
            tracing::warn!("web search playlist lookup failed: {e:#}");
            Vec::new()
        }
    };
    Ok(Json(WebSearchResponse {
        artist: result.artist,
        album: result.album,
        song: result.song,
        playlist,
    }))
}

async fn get_playlists(
    AuthUser(session): AuthUser,
    State(state): State<WebState>,
) -> Result<Json<Vec<Playlist>>, ApiError> {
    let user_client = user_subsonic(&state, session.user_id);
    let playlists = playlists_for_user(user_client.as_ref(), &state.subsonic)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(playlists))
}

async fn cover(
    _: AuthUser,
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (bytes, ext) = state
        .subsonic
        .cover_art(&id, 300)
        .await
        .map_err(|e| ApiError(StatusCode::NOT_FOUND, format!("Cover not found: {e}")))?;
    let content_type = match ext {
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "image/jpeg",
    };
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
struct GuildQuery {
    guild_id: String,
}

#[derive(Deserialize)]
struct GuildBody {
    guild_id: String,
}

fn parse_guild(raw: &str) -> Result<GuildId, ApiError> {
    raw.trim()
        .parse::<u64>()
        .map(GuildId::new)
        .map_err(|_| ApiError::bad_request("guild_id must be a numeric Discord ID"))
}

fn connected_call(
    state: &WebState,
    guild: GuildId,
) -> Result<Arc<tokio::sync::Mutex<songbird::Call>>, ApiError> {
    state.songbird.get(guild).ok_or_else(|| {
        ApiError(
            StatusCode::CONFLICT,
            "Bot is not in a voice channel. Use /join or /play in Discord first.".into(),
        )
    })
}

#[derive(Serialize)]
struct CurrentTrack {
    song: Song,
    position_secs: u64,
}

#[derive(Serialize)]
struct QueueResponse {
    connected: bool,
    paused: bool,
    volume: u32,
    current: Option<CurrentTrack>,
    upcoming: Vec<Song>,
}

async fn build_queue_response(state: &WebState, guild: GuildId) -> QueueResponse {
    let volume = (state.guilds.volume(guild) * 100.0).round() as u32;
    let Some(call) = state.songbird.get(guild) else {
        return QueueResponse {
            connected: false,
            paused: false,
            volume,
            current: None,
            upcoming: Vec::new(),
        };
    };

    let tracks = call.lock().await.queue().current_queue();
    let Some((first, rest)) = tracks.split_first() else {
        return QueueResponse {
            connected: true,
            paused: false,
            volume,
            current: None,
            upcoming: Vec::new(),
        };
    };

    let info = first.get_info().await.ok();
    let position_secs = info
        .as_ref()
        .map(|i| i.position)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let paused = info.is_some_and(|i| i.playing == PlayMode::Pause);

    QueueResponse {
        connected: true,
        paused,
        volume,
        current: Some(CurrentTrack {
            song: (*song_of(first)).clone(),
            position_secs,
        }),
        upcoming: rest.iter().map(|h| (*song_of(h)).clone()).collect(),
    }
}

async fn get_queue(
    _: AuthUser,
    State(state): State<WebState>,
    Query(query): Query<GuildQuery>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&query.guild_id)?;
    Ok(Json(build_queue_response(&state, guild).await))
}

async fn ws_handler(
    _: AuthUser,
    ws: WebSocketUpgrade,
    State(state): State<WebState>,
    Query(query): Query<GuildQuery>,
) -> Result<Response, ApiError> {
    let guild = parse_guild(&query.guild_id)?;
    Ok(ws.on_upgrade(move |socket| ws_loop(socket, state, guild)))
}

async fn send_queue_ws(socket: &mut WebSocket, state: &WebState, guild: GuildId) -> bool {
    let payload = build_queue_response(state, guild).await;
    let Ok(text) = serde_json::to_string(&payload) else {
        return false;
    };
    socket.send(Message::Text(text.into())).await.is_ok()
}

async fn ws_loop(mut socket: WebSocket, state: WebState, guild: GuildId) {
    let mut rx = state.guilds.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    if !send_queue_ws(&mut socket, &state, guild).await {
        return;
    }

    loop {
        tokio::select! {
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
            res = rx.recv() => {
                match res {
                    Ok(changed) if changed == guild => {
                        if !send_queue_ws(&mut socket, &state, guild).await {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if !send_queue_ws(&mut socket, &state, guild).await {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = tick.tick() => {
                if !send_queue_ws(&mut socket, &state, guild).await {
                    break;
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct JoinRequest {
    guild_id: String,
    channel_id: String,
}

async fn join_voice(
    _: AuthUser,
    State(state): State<WebState>,
    Json(body): Json<JoinRequest>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&body.guild_id)?;
    let channel = body
        .channel_id
        .trim()
        .parse::<u64>()
        .map(ChannelId::new)
        .map_err(|_| ApiError::bad_request("channel_id must be a numeric Discord ID"))?;
    state.guilds.set_text_channel_if_unset(guild, channel);
    player::join_channel(
        &state.songbird,
        guild,
        channel,
        state.serenity_http.clone(),
        state.serenity_cache.clone(),
        state.guilds.clone(),
        state.subsonic.clone(),
        state.teal.clone(),
    )
    .await
    .map_err(ApiError::internal)?;
    Ok(Json(build_queue_response(&state, guild).await))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum EnqueueKind {
    Song,
    Album,
    Artist,
    Playlist,
}

#[derive(Deserialize)]
struct EnqueueRequest {
    guild_id: String,
    kind: EnqueueKind,
    id: String,
    #[serde(default)]
    next: bool,
}

async fn enqueue(
    AuthUser(session): AuthUser,
    State(state): State<WebState>,
    Json(body): Json<EnqueueRequest>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&body.guild_id)?;
    let call = connected_call(&state, guild)?;

    let songs = match body.kind {
        EnqueueKind::Song => vec![state.subsonic.song(&body.id).await.map_err(ApiError::internal)?],
        EnqueueKind::Album => state
            .subsonic
            .album(&body.id)
            .await
            .map_err(ApiError::internal)?
            .song,
        EnqueueKind::Artist => state
            .subsonic
            .artist_songs(&body.id)
            .await
            .map_err(ApiError::internal)?
            .1,
        EnqueueKind::Playlist => {
            let user_client = user_subsonic(&state, session.user_id);
            playlist_for_user(&body.id, user_client.as_ref(), &state.subsonic)
                .await
                .map_err(ApiError::internal)?
                .entry
        }
    };

    if songs.is_empty() {
        return Err(ApiError::bad_request("No songs found to queue."));
    }

    let volume = state.guilds.volume(guild);
    player::enqueue(&call, songs, &state.subsonic, &state.http, volume, body.next).await;
    state.guilds.notify(guild);
    Ok(Json(build_queue_response(&state, guild).await))
}

async fn skip(
    _: AuthUser,
    State(state): State<WebState>,
    Json(body): Json<GuildBody>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&body.guild_id)?;
    let call = connected_call(&state, guild)?;
    {
        let handler = call.lock().await;
        if let Some(current) = handler.queue().current() {
            let _ = current.stop();
        }
    }
    state.guilds.notify(guild);
    Ok(Json(build_queue_response(&state, guild).await))
}

async fn pause(
    _: AuthUser,
    State(state): State<WebState>,
    Json(body): Json<GuildBody>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&body.guild_id)?;
    let call = connected_call(&state, guild)?;
    call.lock().await.queue().pause().map_err(ApiError::internal)?;
    state.guilds.set_paused_by_idle(guild, false);
    state.guilds.notify(guild);
    Ok(Json(build_queue_response(&state, guild).await))
}

async fn resume(
    _: AuthUser,
    State(state): State<WebState>,
    Json(body): Json<GuildBody>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&body.guild_id)?;
    let call = connected_call(&state, guild)?;
    call.lock().await.queue().resume().map_err(ApiError::internal)?;
    state.guilds.set_paused_by_idle(guild, false);
    state.guilds.notify(guild);
    Ok(Json(build_queue_response(&state, guild).await))
}

async fn shuffle(
    _: AuthUser,
    State(state): State<WebState>,
    Json(body): Json<GuildBody>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&body.guild_id)?;
    let call = connected_call(&state, guild)?;
    {
        let handler = call.lock().await;
        handler.queue().modify_queue(|queue| {
            if queue.len() > 2 {
                queue.make_contiguous()[1..].shuffle(&mut rand::rng());
            }
        });
    }
    state.guilds.notify(guild);
    Ok(Json(build_queue_response(&state, guild).await))
}

#[derive(Deserialize)]
struct MoveRequest {
    guild_id: String,
    from: usize,
    to: usize,
}

async fn move_track(
    _: AuthUser,
    State(state): State<WebState>,
    Json(body): Json<MoveRequest>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&body.guild_id)?;
    if body.from == 0 || body.to == 0 {
        return Err(ApiError::bad_request("Cannot move the currently playing song."));
    }
    let call = connected_call(&state, guild)?;
    let moved = {
        let handler = call.lock().await;
        handler.queue().modify_queue(|queue| {
            if body.from >= queue.len() || body.to >= queue.len() {
                return false;
            }
            if body.from != body.to
                && let Some(track) = queue.remove(body.from)
            {
                queue.insert(body.to, track);
            }
            true
        })
    };
    if !moved {
        return Err(ApiError::bad_request("Queue position out of range."));
    }
    state.guilds.notify(guild);
    Ok(Json(build_queue_response(&state, guild).await))
}

#[derive(Deserialize)]
struct RemoveRequest {
    guild_id: String,
    position: usize,
}

async fn remove(
    _: AuthUser,
    State(state): State<WebState>,
    Json(body): Json<RemoveRequest>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&body.guild_id)?;
    if body.position == 0 {
        return Err(ApiError::bad_request("Use skip to remove the currently playing song."));
    }
    let call = connected_call(&state, guild)?;
    {
        let removed = call.lock().await.queue().dequeue(body.position);
        let track = removed.ok_or_else(|| ApiError::bad_request("No song at that position."))?;
        let _ = track.handle().stop();
    }
    state.guilds.notify(guild);
    Ok(Json(build_queue_response(&state, guild).await))
}

#[derive(Deserialize)]
struct VolumeRequest {
    guild_id: String,
    percent: u32,
}

async fn volume(
    _: AuthUser,
    State(state): State<WebState>,
    Json(body): Json<VolumeRequest>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&body.guild_id)?;
    let percent = body.percent.min(200);
    let volume = percent as f32 / 100.0;
    state.guilds.set_volume(guild, volume);
    if let Some(call) = state.songbird.get(guild) {
        for track in call.lock().await.queue().current_queue() {
            let _ = track.set_volume(volume);
        }
    }
    state.guilds.notify(guild);
    Ok(Json(build_queue_response(&state, guild).await))
}

// ---------------------------------------------------------------------------
// ATProto / teal.fm OAuth & Activity endpoints

async fn oauth_client_metadata(
    State(state): State<WebState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .teal
        .client_metadata_json()
        .map(Json)
        .map_err(ApiError::internal)
}

async fn oauth_jwks(State(state): State<WebState>) -> Json<serde_json::Value> {
    Json(state.teal.jwks_json())
}

#[derive(Deserialize)]
struct OAuthCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    iss: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn oauth_callback(
    State(state): State<WebState>,
    Query(query): Query<OAuthCallbackQuery>,
) -> Response {
    if let Some(err) = query.error {
        let desc = query.error_description.unwrap_or_default();
        return (
            StatusCode::BAD_REQUEST,
            Html(format!(
                "<html><body style='font-family:sans-serif;background:#1e1f22;color:#f2f3f5;padding:32px'>\
                 <h2>teal.fm link cancelled</h2><p>{err}: {desc}</p></body></html>"
            )),
        )
            .into_response();
    }
    let (Some(code), Some(oauth_state)) = (query.code, query.state) else {
        return (
            StatusCode::BAD_REQUEST,
            Html("<h2>Missing OAuth code or state</h2>".to_owned()),
        )
            .into_response();
    };
    match state.teal.finish_link(code, oauth_state, query.iss).await {
        Ok((_uid, did)) => Html(format!(
            "<html><body style='font-family:sans-serif;background:#1e1f22;color:#f2f3f5;padding:32px'>\
             <h2>Linked to teal.fm!</h2><p>Account: <code>{did}</code></p>\
             <p>You can close this tab and return to Discord.</p></body></html>"
        ))
        .into_response(),
        Err(e) => {
            tracing::warn!("teal.fm OAuth callback failed: {e:#}");
            (
                StatusCode::BAD_REQUEST,
                Html(format!(
                    "<html><body style='font-family:sans-serif;background:#1e1f22;color:#f2f3f5;padding:32px'>\
                     <h2>teal.fm link failed</h2><p>{e:#}</p></body></html>"
                )),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct TealUserQuery {
    user_id: String,
}

#[derive(Serialize)]
struct TealStatusResponse {
    configured: bool,
    linked: bool,
    did: Option<String>,
    enabled: bool,
}

fn parse_owned_user_id(raw: &str, session: &DiscordSession) -> Result<u64, ApiError> {
    let uid = raw
        .trim()
        .parse::<u64>()
        .map_err(|_| ApiError::bad_request("user_id must be a numeric Discord ID"))?;
    if uid != session.user_id {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "user_id does not match signed-in Discord user".into(),
        ));
    }
    Ok(uid)
}

async fn teal_status(
    AuthUser(session): AuthUser,
    State(state): State<WebState>,
    Query(query): Query<TealUserQuery>,
) -> Result<Json<TealStatusResponse>, ApiError> {
    let uid = parse_owned_user_id(&query.user_id, &session)?;
    let link = state.teal.db.get_teal_link(uid).map_err(ApiError::internal)?;
    Ok(Json(TealStatusResponse {
        configured: state.teal.is_configured(),
        linked: link.is_some(),
        did: link.as_ref().map(|l| l.did.clone()),
        enabled: link.as_ref().is_some_and(|l| l.enabled),
    }))
}

#[derive(Deserialize)]
struct TealLinkRequest {
    user_id: String,
    handle: String,
}

#[derive(Serialize)]
struct TealLinkResponse {
    url: String,
}

async fn teal_link(
    AuthUser(session): AuthUser,
    State(state): State<WebState>,
    Json(body): Json<TealLinkRequest>,
) -> Result<Json<TealLinkResponse>, ApiError> {
    let uid = parse_owned_user_id(&body.user_id, &session)?;
    if body.handle.trim().is_empty() {
        return Err(ApiError::bad_request("Please enter your Bluesky handle or PDS URL."));
    }
    let url = state
        .teal
        .start_link(uid, &body.handle)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    Ok(Json(TealLinkResponse { url }))
}

#[derive(Deserialize)]
struct TealToggleRequest {
    user_id: String,
    enabled: bool,
}

async fn teal_toggle(
    AuthUser(session): AuthUser,
    State(state): State<WebState>,
    Json(body): Json<TealToggleRequest>,
) -> Result<Json<TealStatusResponse>, ApiError> {
    let uid = parse_owned_user_id(&body.user_id, &session)?;
    state
        .teal
        .db
        .set_teal_enabled(uid, body.enabled)
        .map_err(ApiError::internal)?;
    let link = state.teal.db.get_teal_link(uid).map_err(ApiError::internal)?;
    Ok(Json(TealStatusResponse {
        configured: state.teal.is_configured(),
        linked: link.is_some(),
        did: link.as_ref().map(|l| l.did.clone()),
        enabled: link.as_ref().is_some_and(|l| l.enabled),
    }))
}

#[derive(Deserialize)]
struct TealUnlinkRequest {
    user_id: String,
}

async fn teal_unlink(
    AuthUser(session): AuthUser,
    State(state): State<WebState>,
    Json(body): Json<TealUnlinkRequest>,
) -> Result<Json<TealStatusResponse>, ApiError> {
    let uid = parse_owned_user_id(&body.user_id, &session)?;
    state.teal.unlink(uid).await.map_err(ApiError::internal)?;
    Ok(Json(TealStatusResponse {
        configured: state.teal.is_configured(),
        linked: false,
        did: None,
        enabled: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_store_round_trip_and_oauth_state() {
        let store = SessionStore::default();
        let token = store.create_session(12345, "alice".into());
        let session = store.get_session(&token).expect("session should exist");
        assert_eq!(session.user_id, 12345);
        assert_eq!(session.username, "alice");

        store.remove_session(&token);
        assert!(store.get_session(&token).is_none());

        let state = store.create_oauth_state();
        assert!(store.take_oauth_state(&state));
        assert!(!store.take_oauth_state(&state));
    }

    #[test]
    fn extract_session_token_reads_cookie_and_bearer() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            "other=1; navi_session=abc123; theme=dark".parse().unwrap(),
        );
        assert_eq!(extract_session_token(&headers).as_deref(), Some("abc123"));

        let mut bearer_headers = HeaderMap::new();
        bearer_headers.insert(header::AUTHORIZATION, "Bearer tok456".parse().unwrap());
        assert_eq!(
            extract_session_token(&bearer_headers).as_deref(),
            Some("tok456")
        );
        assert_eq!(
            extract_query_token(Some("guild_id=1&token=qtok789")).as_deref(),
            Some("qtok789")
        );
        assert_eq!(extract_query_token(Some("guild_id=1")), None);
    }
}
