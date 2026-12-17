//! HTTP/API server for the Discord Activity frontend.

use std::{
    net::SocketAddr,
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use poise::serenity_prelude::{self as serenity, ChannelId, GuildId};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use songbird::{Songbird, tracks::PlayMode};
use tower_http::services::{ServeDir, ServeFile};

use crate::{
    GuildStates, Subsonic, TealClient,
    player::{self, song_of},
    subsonic::{SearchResult, Song},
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
        .route("/api/search", get(search))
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
}

async fn get_config(State(state): State<WebState>) -> Json<ConfigResponse> {
    Json(ConfigResponse {
        client_id: state.app_id.get().map(|id| id.to_string()),
        dev_guild_id: state.dev_guild_id.map(|id| id.to_string()),
    })
}

#[derive(Deserialize)]
struct TokenRequest {
    code: String,
}

#[derive(Serialize)]
struct TokenResponse {
    access_token: String,
}

async fn exchange_token(
    State(state): State<WebState>,
    Json(body): Json<TokenRequest>,
) -> Result<Json<TokenResponse>, ApiError> {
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

    let resp = state
        .http
        .post("https://discord.com/api/oauth2/token")
        .form(&[
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret),
            ("grant_type", "authorization_code"),
            ("code", body.code.as_str()),
        ])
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

    let access_token = json["access_token"]
        .as_str()
        .ok_or_else(|| ApiError(StatusCode::BAD_GATEWAY, "Missing access_token in response".into()))?
        .to_owned();

    Ok(Json(TokenResponse { access_token }))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

async fn search(
    State(state): State<WebState>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SearchResult>, ApiError> {
    let q = query.q.trim();
    if q.is_empty() {
        return Ok(Json(SearchResult::default()));
    }
    let result = state
        .subsonic
        .search(q, 15, 10, 5)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(result))
}

async fn cover(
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
    State(state): State<WebState>,
    Query(query): Query<GuildQuery>,
) -> Result<Json<QueueResponse>, ApiError> {
    let guild = parse_guild(&query.guild_id)?;
    Ok(Json(build_queue_response(&state, guild).await))
}

async fn ws_handler(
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

fn parse_user_id(raw: &str) -> Result<u64, ApiError> {
    raw.trim()
        .parse::<u64>()
        .map_err(|_| ApiError::bad_request("user_id must be a numeric Discord ID"))
}

async fn teal_status(
    State(state): State<WebState>,
    Query(query): Query<TealUserQuery>,
) -> Result<Json<TealStatusResponse>, ApiError> {
    let uid = parse_user_id(&query.user_id)?;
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
    State(state): State<WebState>,
    Json(body): Json<TealLinkRequest>,
) -> Result<Json<TealLinkResponse>, ApiError> {
    let uid = parse_user_id(&body.user_id)?;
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
    State(state): State<WebState>,
    Json(body): Json<TealToggleRequest>,
) -> Result<Json<TealStatusResponse>, ApiError> {
    let uid = parse_user_id(&body.user_id)?;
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
    State(state): State<WebState>,
    Json(body): Json<TealUnlinkRequest>,
) -> Result<Json<TealStatusResponse>, ApiError> {
    let uid = parse_user_id(&body.user_id)?;
    state.teal.unlink(uid).await.map_err(ApiError::internal)?;
    Ok(Json(TealStatusResponse {
        configured: state.teal.is_configured(),
        linked: false,
        did: None,
        enabled: false,
    }))
}
