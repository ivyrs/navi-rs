//! Queueing songs into songbird and announcing what plays.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Context as _;
use async_trait::async_trait;
use poise::serenity_prelude::{
    self as serenity, ButtonStyle, ChannelId, CreateActionRow, CreateAttachment, CreateButton,
    CreateEmbed, CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage,
    EditAttachments, EditMessage, GuildId, Interaction, MessageId, VoiceState,
};
use songbird::{
    Call, Event, EventContext, EventHandler, TrackEvent,
    input::HttpRequest,
    tracks::{PlayMode, Track, TrackHandle},
};
use tokio::{
    sync::{Mutex, broadcast},
    task::AbortHandle,
};
use uuid::Uuid;

use crate::{
    db::{PersistedGuildQueue, SqliteStore},
    format::{duration, escape},
    subsonic::{Song, Subsonic},
    teal::{self, TealClient},
};

pub const EMBED_COLOUR: u32 = 0x3b82f6;

/// Per-guild settings that outlive a single command.
#[derive(Debug)]
struct GuildState {
    volume: f32,
    /// Where "now playing" messages go: set on the first command and moved via `/move`.
    text_channel: Option<ChannelId>,
    /// Persistent "Now playing" card message `(channel_id, message_id)` edited in-place.
    now_playing_message: Option<(ChannelId, MessageId)>,
    /// The last track announced, so pause/resume doesn't announce again.
    last_announced: Option<Uuid>,
    /// Whether playback was paused automatically because the channel emptied.
    paused_by_idle: bool,
    /// Pending auto-leave timer handle, aborted when someone rejoins or on leave.
    idle_task: Option<AbortHandle>,
    /// Pending teal.fm scrobble timer handle, aborted when the track changes or stops.
    scrobble_task: Option<AbortHandle>,
}

#[derive(Debug)]
pub struct GuildStates {
    inner: StdMutex<HashMap<GuildId, GuildState>>,
    default_volume: f32,
    pub announce: bool,
    updates: broadcast::Sender<GuildId>,
    shutting_down: AtomicBool,
}

impl GuildStates {
    pub fn new(default_volume: f32, announce: bool) -> Self {
        let (updates, _) = broadcast::channel(64);
        Self {
            inner: StdMutex::default(),
            default_volume,
            announce,
            updates,
            shutting_down: AtomicBool::new(false),
        }
    }

    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    pub fn guild_ids(&self) -> Vec<GuildId> {
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.keys().copied().collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<GuildId> {
        self.updates.subscribe()
    }

    pub fn notify(&self, guild: GuildId) {
        let _ = self.updates.send(guild);
    }

    fn with<R>(&self, guild: GuildId, f: impl FnOnce(&mut GuildState) -> R) -> R {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let state = map.entry(guild).or_insert_with(|| GuildState {
            volume: self.default_volume,
            text_channel: None,
            now_playing_message: None,
            last_announced: None,
            paused_by_idle: false,
            idle_task: None,
            scrobble_task: None,
        });
        f(state)
    }

    pub fn volume(&self, guild: GuildId) -> f32 {
        self.with(guild, |s| s.volume)
    }

    pub fn set_volume(&self, guild: GuildId, volume: f32) {
        self.with(guild, |s| s.volume = volume);
    }

    pub fn text_channel(&self, guild: GuildId) -> Option<ChannelId> {
        self.with(guild, |s| s.text_channel)
    }

    pub fn set_text_channel(&self, guild: GuildId, channel: ChannelId) {
        self.with(guild, |s| s.text_channel = Some(channel));
    }

    pub fn set_text_channel_if_unset(&self, guild: GuildId, channel: ChannelId) {
        self.with(guild, |s| {
            s.text_channel.get_or_insert(channel);
        });
    }

    pub fn now_playing_message(&self, guild: GuildId) -> Option<(ChannelId, MessageId)> {
        self.with(guild, |s| s.now_playing_message)
    }

    pub fn set_now_playing_message(
        &self,
        guild: GuildId,
        message: Option<(ChannelId, MessageId)>,
    ) {
        self.with(guild, |s| s.now_playing_message = message);
    }

    pub fn take_now_playing_message(&self, guild: GuildId) -> Option<(ChannelId, MessageId)> {
        self.with(guild, |s| s.now_playing_message.take())
    }

    /// Records `track` as announced; false if it already was.
    pub fn mark_announced(&self, guild: GuildId, track: Uuid) -> bool {
        self.with(guild, |s| s.last_announced.replace(track) != Some(track))
    }

    pub fn set_paused_by_idle(&self, guild: GuildId, paused: bool) {
        self.with(guild, |s| s.paused_by_idle = paused);
    }

    /// Returns whether playback was paused by idle-leave and clears the flag.
    pub fn take_paused_by_idle(&self, guild: GuildId) -> bool {
        self.with(guild, |s| std::mem::take(&mut s.paused_by_idle))
    }

    pub fn has_idle_task(&self, guild: GuildId) -> bool {
        self.with(guild, |s| {
            s.idle_task.as_ref().is_some_and(|h| !h.is_finished())
        })
    }

    pub fn set_idle_task(&self, guild: GuildId, task: AbortHandle) {
        self.with(guild, |s| {
            if let Some(prev) = s.idle_task.replace(task) {
                prev.abort();
            }
        });
    }

    pub fn cancel_idle_task(&self, guild: GuildId) -> bool {
        self.with(guild, |s| {
            let Some(prev) = s.idle_task.take() else {
                return false;
            };
            prev.abort();
            true
        })
    }

    pub fn set_scrobble_task(&self, guild: GuildId, task: AbortHandle) {
        self.with(guild, |s| {
            if let Some(prev) = s.scrobble_task.replace(task) {
                prev.abort();
            }
        });
    }

    pub fn forget(&self, guild: GuildId) {
        self.with(guild, |s| {
            s.text_channel = None;
            s.now_playing_message = None;
            s.last_announced = None;
            s.paused_by_idle = false;
            if let Some(prev) = s.idle_task.take() {
                prev.abort();
            }
            if let Some(prev) = s.scrobble_task.take() {
                prev.abort();
            }
        });
    }
}

/// Joins `channel` in `guild` (or returns the existing connected call) and
/// registers track announcement / error handlers.
pub async fn join_channel(
    manager: &songbird::Songbird,
    guild: GuildId,
    channel: ChannelId,
    http: Arc<serenity::Http>,
    cache: Arc<serenity::Cache>,
    guilds: Arc<GuildStates>,
    subsonic: Subsonic,
    teal: Arc<TealClient>,
) -> anyhow::Result<Arc<Mutex<Call>>> {
    let existing = manager.get(guild);
    if let Some(call) = &existing
        && call.lock().await.current_channel().is_some()
    {
        return Ok(call.clone());
    }
    let call = manager
        .join(guild, channel)
        .await
        .context("couldn't join voice channel")?;
    let mut handler = call.lock().await;
    if let Err(e) = handler.deafen(true).await {
        tracing::debug!("couldn't self-deafen: {e}");
    }
    if existing.is_none() {
        register_call_events(&mut handler, guild, http, cache, guilds.clone(), subsonic, teal);
    }
    drop(handler);
    guilds.notify(guild);
    Ok(call)
}

/// Stops playback, disconnects from voice, and clears per-guild playback state.
pub async fn leave_guild(
    manager: &songbird::Songbird,
    guilds: &GuildStates,
    guild: GuildId,
) -> anyhow::Result<bool> {
    let Some(call) = manager.get(guild) else {
        guilds.forget(guild);
        return Ok(false);
    };
    call.lock().await.queue().stop();
    manager.remove(guild).await?;
    guilds.forget(guild);
    guilds.notify(guild);
    Ok(true)
}

/// The song a queued track plays. Every track this bot queues carries one.
pub fn song_of(handle: &TrackHandle) -> Arc<Song> {
    handle.data::<Song>()
}

/// Adds `songs` to the guild queue (at the end, or right after the current
/// song when `next` is true); playback starts by itself if the queue was empty.
/// Returns the new tracks' handles.
pub async fn enqueue(
    call: &Arc<Mutex<Call>>,
    songs: Vec<Song>,
    subsonic: &Subsonic,
    http: &reqwest::Client,
    volume: f32,
    next: bool,
) -> Vec<TrackHandle> {
    let mut handler = call.lock().await;
    let queued_before = handler.queue().len();
    let mut handles = Vec::with_capacity(songs.len());
    for song in songs {
        let url = subsonic.stream_url(&song.id);
        // Lazy: nothing is fetched until the queue reaches this track.
        let input = HttpRequest::new(http.clone(), url.to_string());
        let track = Track::new_with_data(input.into(), Arc::new(song)).volume(volume);
        handles.push(handler.enqueue(track).await);
    }
    let count = handles.len();
    if next && queued_before > 1 && count > 0 {
        handler.queue().modify_queue(|queue| {
            if queue.len() > count + 1 {
                queue.make_contiguous()[1..].rotate_right(count);
            }
        });
    }
    handles
}

/// Captures a guild's current voice channel, queue, and playback position if connected.
pub async fn snapshot_guild_queue(
    songbird: &songbird::Songbird,
    guilds: &GuildStates,
    guild: GuildId,
) -> Option<PersistedGuildQueue> {
    let call = songbird.get(guild)?;
    let (vc_id, tracks) = {
        let handler = call.lock().await;
        let vc = handler.current_channel()?;
        (vc.0.get(), handler.queue().current_queue())
    };
    let songs: Vec<Song> = tracks.iter().map(|h| (*song_of(h)).clone()).collect();
    let (position_secs, paused) = if let Some(first) = tracks.first() {
        let info = first.get_info().await.ok();
        let pos = info
            .as_ref()
            .map(|i| i.position.as_secs())
            .unwrap_or(0);
        let paused = info.is_some_and(|i| i.playing == PlayMode::Pause);
        (pos, paused)
    } else {
        (0, false)
    };
    Some(PersistedGuildQueue {
        voice_channel_id: vc_id,
        text_channel_id: guilds.text_channel(guild).map(|c| c.get()),
        now_playing_message: guilds
            .now_playing_message(guild)
            .map(|(ch, msg)| (ch.get(), msg.get())),
        volume: guilds.volume(guild),
        paused,
        position_secs,
        songs,
    })
}

/// Saves all currently connected guild queues to SQLite (used on graceful shutdown).
pub async fn persist_active_queues(
    songbird: &songbird::Songbird,
    guilds: &GuildStates,
    db: &SqliteStore,
) {
    for guild in guilds.guild_ids() {
        if let Some(snapshot) = snapshot_guild_queue(songbird, guilds, guild).await
            && let Err(e) = db.save_guild_queue(guild.get(), &snapshot)
        {
            tracing::warn!(guild = %guild, "failed to save guild queue: {e:#}");
        }
    }
}

/// Keeps SQLite in sync with queue updates and periodic playback position ticks.
pub fn spawn_persistence_loop(
    songbird: Arc<songbird::Songbird>,
    guilds: Arc<GuildStates>,
    db: SqliteStore,
) {
    tokio::spawn(async move {
        let mut rx = guilds.subscribe();
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                msg = rx.recv() => {
                    if guilds.is_shutting_down() {
                        break;
                    }
                    match msg {
                        Ok(guild) => {
                            match snapshot_guild_queue(&songbird, &guilds, guild).await {
                                Some(snapshot) => {
                                    if let Err(e) = db.save_guild_queue(guild.get(), &snapshot) {
                                        tracing::warn!(guild = %guild, "failed to persist queue: {e:#}");
                                    }
                                }
                                None => {
                                    if let Err(e) = db.delete_guild_queue(guild.get()) {
                                        tracing::warn!(guild = %guild, "failed to clear persisted queue: {e:#}");
                                    }
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            persist_active_queues(&songbird, &guilds, &db).await;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = tick.tick() => {
                    if guilds.is_shutting_down() {
                        break;
                    }
                    persist_active_queues(&songbird, &guilds, &db).await;
                }
            }
        }
    });
}

/// Restores saved guild queues after Gateway caches finish populating.
pub async fn restore_guild_queues(
    ctx: serenity::Context,
    songbird: Arc<songbird::Songbird>,
    guilds: Arc<GuildStates>,
    subsonic: Subsonic,
    http: reqwest::Client,
    teal: Arc<TealClient>,
    db: SqliteStore,
) {
    let saved = match db.load_all_guild_queues() {
        Ok(list) => list,
        Err(e) => {
            tracing::warn!("failed to load persisted queues: {e:#}");
            return;
        }
    };
    if saved.is_empty() {
        return;
    }

    // Wait briefly for GUILD_CREATE events to populate voice states in the cache.
    for _ in 0..20 {
        if saved
            .iter()
            .all(|(gid, _)| ctx.cache.guild(GuildId::new(*gid)).is_some())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    for (raw_gid, entry) in saved {
        let guild = GuildId::new(raw_gid);
        let vc = ChannelId::new(entry.voice_channel_id);
        let listeners = non_bot_listeners(&ctx, guild, vc).unwrap_or(0);
        if listeners == 0 {
            let _ = db.delete_guild_queue(raw_gid);
            continue;
        }

        guilds.set_volume(guild, entry.volume);
        if let Some(tc) = entry.text_channel_id {
            guilds.set_text_channel(guild, ChannelId::new(tc));
        }
        if let Some((ch, msg)) = entry.now_playing_message {
            guilds.set_now_playing_message(guild, Some((ChannelId::new(ch), MessageId::new(msg))));
        }

        let call = match join_channel(
            &songbird,
            guild,
            vc,
            ctx.http.clone(),
            ctx.cache.clone(),
            guilds.clone(),
            subsonic.clone(),
            teal.clone(),
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(guild = %guild, "couldn't rejoin saved VC {vc}: {e:#}");
                continue;
            }
        };

        if !entry.songs.is_empty() {
            let count = entry.songs.len();
            let handles = enqueue(&call, entry.songs, &subsonic, &http, entry.volume, false).await;
            if let Some(first) = handles.first() {
                guilds.mark_announced(guild, first.uuid());
                if entry.position_secs > 0
                    && let Err(e) = first.seek(Duration::from_secs(entry.position_secs)).result()
                {
                    tracing::debug!(guild = %guild, "couldn't seek restored track: {e:?}");
                }
            }
            if entry.paused {
                let _ = call.lock().await.queue().pause();
            }
            tracing::info!(
                guild = %guild,
                vc = %vc,
                songs = count,
                pos = entry.position_secs,
                paused = entry.paused,
                "restored persisted queue"
            );
        }
        guilds.notify(guild);
    }
}

pub const BTN_PAUSE: &str = "np:pause";
pub const BTN_SKIP: &str = "np:skip";
pub const BTN_RESTART: &str = "np:restart";

pub fn now_playing_components(paused: bool) -> Vec<CreateActionRow> {
    let pause_btn = CreateButton::new(BTN_PAUSE)
        .label(if paused { "Resume" } else { "Pause" })
        .style(if paused {
            ButtonStyle::Primary
        } else {
            ButtonStyle::Secondary
        });
    let skip_btn = CreateButton::new(BTN_SKIP)
        .label("Skip")
        .style(ButtonStyle::Secondary);
    let restart_btn = CreateButton::new(BTN_RESTART)
        .label("Restart")
        .style(ButtonStyle::Secondary);
    vec![CreateActionRow::Buttons(vec![
        pause_btn,
        skip_btn,
        restart_btn,
    ])]
}

/// Creates or edits the persistent "Now playing" card in the guild's sticky text channel.
pub async fn upsert_now_playing_card(
    http: &serenity::Http,
    guilds: &GuildStates,
    subsonic: &Subsonic,
    guild: GuildId,
    song: &Song,
    paused: bool,
) {
    let Some(channel) = guilds.text_channel(guild) else {
        return;
    };
    let heading = if paused { "Paused" } else { "Now playing" };
    let (embed, cover) = song_embed(subsonic, song, heading).await;
    let components = now_playing_components(paused);

    if let Some((old_ch, old_msg)) = guilds.now_playing_message(guild) {
        if old_ch == channel {
            let mut attachments = EditAttachments::new();
            if let Some(c) = cover.clone() {
                attachments = attachments.add(c);
            }
            let edit = EditMessage::new()
                .embed(embed.clone())
                .components(components.clone())
                .attachments(attachments);
            match channel.edit_message(http, old_msg, edit).await {
                Ok(_) => return,
                Err(e) => tracing::debug!(guild = %guild, "couldn't edit now-playing card, sending new: {e}"),
            }
        } else {
            let _ = old_ch.delete_message(http, old_msg).await;
            guilds.set_now_playing_message(guild, None);
        }
    }

    let mut message = CreateMessage::new().embed(embed).components(components);
    if let Some(c) = cover {
        message = message.add_file(c);
    }
    match channel.send_message(http, message).await {
        Ok(sent) => guilds.set_now_playing_message(guild, Some((channel, sent.id))),
        Err(e) => tracing::warn!("couldn't post now-playing card to {channel}: {e}"),
    }
}

/// Removes action buttons from the persistent "Now playing" card when playback stops.
pub async fn clear_now_playing_buttons(
    http: &serenity::Http,
    guilds: &GuildStates,
    guild: GuildId,
) {
    let Some((ch, msg_id)) = guilds.take_now_playing_message(guild) else {
        return;
    };
    let edit = EditMessage::new().components(Vec::new());
    if let Err(e) = ch.edit_message(http, msg_id, edit).await {
        tracing::debug!(guild = %guild, "couldn't clear now-playing buttons: {e}");
    }
}

/// Builds the embed for one song, with its cover attached when available.
pub async fn song_embed(
    subsonic: &Subsonic,
    song: &Song,
    heading: &str,
) -> (CreateEmbed, Option<CreateAttachment>) {
    let mut description = format!("**{}**", escape(&song.title));
    if let Some(artist) = &song.artist {
        description.push_str(&format!("\nby {}", escape(artist)));
    }
    if let Some(album) = &song.album {
        description.push_str(&format!("\non *{}*", escape(album)));
        if let Some(year) = song.year.filter(|y| *y > 0) {
            description.push_str(&format!(" ({year})"));
        }
    }
    let mut embed = CreateEmbed::new()
        .author(serenity::CreateEmbedAuthor::new(heading))
        .description(description)
        .colour(EMBED_COLOUR);
    if let Some(secs) = song.duration {
        embed = embed.field("Length", duration(secs), true);
    }
    // Attach the image rather than linking to it: a getCoverArt URL holds a
    // login token and would be visible to everyone in the channel.
    let mut attachment = None;
    if let Some(cover) = &song.cover_art {
        match subsonic.cover_art(cover, 300).await {
            Ok((bytes, ext)) => {
                let name = format!("cover.{ext}");
                embed = embed.thumbnail(format!("attachment://{name}"));
                attachment = Some(CreateAttachment::bytes(bytes, name));
            }
            Err(e) => tracing::debug!("cover art for {}: {e:#}", song.id),
        }
    }
    (embed, attachment)
}

/// Registers the call-wide handlers that announce tracks and report failures.
/// Call once per `Call`, right after it is created.
pub fn register_call_events(
    call: &mut Call,
    guild: GuildId,
    http: Arc<serenity::Http>,
    cache: Arc<serenity::Cache>,
    guilds: Arc<GuildStates>,
    subsonic: Subsonic,
    teal: Arc<TealClient>,
) {
    let notifier = Notifier {
        guild,
        http,
        cache,
        guilds,
        subsonic,
        teal,
    };
    call.add_global_event(Event::Track(TrackEvent::Play), Announce(notifier.clone()));
    call.add_global_event(Event::Track(TrackEvent::Error), ReportError(notifier));
}

#[derive(Clone)]
struct Notifier {
    guild: GuildId,
    http: Arc<serenity::Http>,
    cache: Arc<serenity::Cache>,
    guilds: Arc<GuildStates>,
    subsonic: Subsonic,
    teal: Arc<TealClient>,
}

impl Notifier {
    async fn send(&self, message: CreateMessage) {
        let Some(channel) = self.guilds.text_channel(self.guild) else {
            return;
        };
        if let Err(e) = channel.send_message(&self.http, message).await {
            tracing::warn!("couldn't post to {channel}: {e}");
        }
    }
}

struct Announce(Notifier);

#[async_trait]
impl EventHandler for Announce {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let EventContext::Track(tracks) = ctx else {
            return None;
        };
        let n = &self.0;
        for (_, handle) in tracks.iter() {
            n.guilds.notify(n.guild);
            let song = song_of(handle);
            let played_at = chrono::Utc::now();

            // Update now-playing status and schedule scrobble after 30s / 50%.
            // Listeners with an enabled Navidrome link scrobble through Navidrome
            // (so its Teal plugin forwards them without double-scrobbling).
            let bot_vc = n.cache.guild(n.guild).and_then(|g| {
                g.voice_states
                    .get(&n.cache.current_user().id)
                    .and_then(|vs| vs.channel_id)
            });
            if let Some(vc_id) = bot_vc {
                let listeners = teal::vc_listener_ids(
                    &n.cache,
                    n.guild,
                    vc_id,
                    n.teal.skip_deafened,
                );
                let teal = n.teal.clone();
                let subsonic = n.subsonic.clone();
                let status_song = (*song).clone();
                let status_listeners = listeners.clone();
                tokio::spawn(async move {
                    let nd_links = teal
                        .db
                        .enabled_navidrome_links_for_users(&status_listeners)
                        .unwrap_or_default();
                    let nd_user_ids: std::collections::HashSet<u64> =
                        nd_links.iter().map(|l| l.discord_user_id).collect();
                    for link in &nd_links {
                        let client = subsonic.with_api_key(&link.api_key);
                        if let Err(e) = client.scrobble(&status_song.id, false, None).await {
                            tracing::warn!(
                                discord_user_id = link.discord_user_id,
                                "Navidrome now-playing update failed: {e:#}"
                            );
                        }
                    }
                    let direct_teal_listeners: Vec<u64> = status_listeners
                        .into_iter()
                        .filter(|uid| !nd_user_ids.contains(uid))
                        .collect();
                    teal.update_status_for_listeners(&direct_teal_listeners, &status_song)
                        .await;
                });

                let teal = n.teal.clone();
                let subsonic = n.subsonic.clone();
                let cache = n.cache.clone();
                let scrobble_song = (*song).clone();
                let guild_id = n.guild;
                let delay = teal::scrobble_delay(song.duration);
                let task = tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let listeners =
                        teal::vc_listener_ids(&cache, guild_id, vc_id, teal.skip_deafened);
                    let nd_links = teal
                        .db
                        .enabled_navidrome_links_for_users(&listeners)
                        .unwrap_or_default();
                    let nd_user_ids: std::collections::HashSet<u64> =
                        nd_links.iter().map(|l| l.discord_user_id).collect();
                    let played_ms = played_at.timestamp_millis();
                    for link in &nd_links {
                        let client = subsonic.with_api_key(&link.api_key);
                        match client
                            .scrobble(&scrobble_song.id, true, Some(played_ms))
                            .await
                        {
                            Ok(()) => {
                                tracing::info!(
                                    discord_user_id = link.discord_user_id,
                                    track = %scrobble_song.title,
                                    "scrobbled to Navidrome"
                                );
                            }
                            Err(e) => {
                                tracing::warn!(
                                    discord_user_id = link.discord_user_id,
                                    "Navidrome scrobble failed: {e:#}"
                                );
                            }
                        }
                    }
                    let direct_teal_listeners: Vec<u64> = listeners
                        .into_iter()
                        .filter(|uid| !nd_user_ids.contains(uid))
                        .collect();
                    teal.scrobble_for_listeners(&direct_teal_listeners, &scrobble_song, played_at)
                        .await;
                });
                n.guilds.set_scrobble_task(n.guild, task.abort_handle());
            }

            if !n.guilds.announce || !n.guilds.mark_announced(n.guild, handle.uuid()) {
                continue;
            }
            tracing::info!(guild = %n.guild, "now playing {} ({})", song.title, song.id);
            upsert_now_playing_card(&n.http, &n.guilds, &n.subsonic, n.guild, &song, false).await;
        }
        None
    }
}

struct ReportError(Notifier);

#[async_trait]
impl EventHandler for ReportError {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let EventContext::Track(tracks) = ctx else {
            return None;
        };
        for (state, handle) in tracks.iter() {
            let song = song_of(handle);
            tracing::warn!("track {} failed: {:?}", song.id, state.playing);
            self.0
                .send(CreateMessage::new().content(format!(
                    "⚠️ Couldn't play **{}**, skipping it.",
                    escape(&song.title)
                )))
                .await;
        }
        None
    }
}

/// Counts non-bot users currently connected to `channel_id` in `guild_id`.
pub fn non_bot_listeners(
    ctx: &serenity::Context,
    guild_id: GuildId,
    channel_id: ChannelId,
) -> Option<usize> {
    let bot_id = ctx.cache.current_user().id;
    let guild = ctx.cache.guild(guild_id)?;
    let count = guild
        .voice_states
        .values()
        .filter(|vs| vs.channel_id == Some(channel_id) && vs.user_id != bot_id)
        .filter(|vs| {
            let is_bot = vs
                .member
                .as_ref()
                .map(|m| m.user.bot)
                .or_else(|| guild.members.get(&vs.user_id).map(|m| m.user.bot))
                .unwrap_or(false);
            !is_bot
        })
        .count();
    Some(count)
}

/// Serenity event handler that auto-pauses when everyone leaves the bot's
/// voice channel, resumes if someone rejoins before the timeout, and leaves
/// (clearing the queue) once the timeout elapses.
pub struct IdleWatcher {
    guilds: Arc<GuildStates>,
    timeout: Option<Duration>,
}

impl IdleWatcher {
    pub fn new(guilds: Arc<GuildStates>, timeout: Option<Duration>) -> Self {
        Self { guilds, timeout }
    }
}

#[async_trait]
impl serenity::EventHandler for IdleWatcher {
    async fn voice_state_update(
        &self,
        ctx: serenity::Context,
        old: Option<VoiceState>,
        new: VoiceState,
    ) {
        let Some(guild_id) = new
            .guild_id
            .or_else(|| old.as_ref().and_then(|s| s.guild_id))
        else {
            return;
        };
        let bot_id = ctx.cache.current_user().id;
        if new.user_id == bot_id && new.channel_id.is_none() {
            self.guilds.forget(guild_id);
            return;
        }
        let Some(timeout) = self.timeout else {
            return;
        };
        let Some(manager) = songbird::get(&ctx).await else {
            return;
        };
        let Some(call) = manager.get(guild_id) else {
            return;
        };
        let Some(songbird_channel) = call.lock().await.current_channel() else {
            return;
        };
        let channel = ChannelId::new(songbird_channel.0.get());
        let Some(listeners) = non_bot_listeners(&ctx, guild_id, channel) else {
            return;
        };

        if listeners > 0 {
            self.guilds.cancel_idle_task(guild_id);
            if self.guilds.take_paused_by_idle(guild_id) {
                let handler = call.lock().await;
                if let Err(e) = handler.queue().resume() {
                    tracing::debug!(guild = %guild_id, "couldn't resume after rejoin: {e}");
                } else {
                    tracing::info!(guild = %guild_id, "resumed playback after listener rejoined");
                }
            }
            return;
        }

        // Already waiting to leave this empty channel.
        if self.guilds.has_idle_task(guild_id) {
            return;
        }

        // Pause immediately if a track is currently playing.
        let current = call.lock().await.queue().current();
        if let Some(track) = current
            && let Ok(info) = track.get_info().await
            && info.playing == PlayMode::Play
        {
            if let Err(e) = call.lock().await.queue().pause() {
                tracing::debug!(guild = %guild_id, "couldn't pause on idle: {e}");
            } else {
                self.guilds.set_paused_by_idle(guild_id, true);
                tracing::info!(guild = %guild_id, "paused playback because voice channel is empty");
            }
        }

        let guilds = self.guilds.clone();
        let http = ctx.http.clone();
        let ctx_clone = ctx.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            let Some(manager) = songbird::get(&ctx_clone).await else {
                return;
            };
            let Some(call) = manager.get(guild_id) else {
                guilds.forget(guild_id);
                return;
            };
            let Some(songbird_channel) = call.lock().await.current_channel() else {
                guilds.forget(guild_id);
                return;
            };
            let channel = ChannelId::new(songbird_channel.0.get());
            if non_bot_listeners(&ctx_clone, guild_id, channel) != Some(0) {
                return;
            }
            let text_channel = guilds.text_channel(guild_id);
            clear_now_playing_buttons(&http, &guilds, guild_id).await;
            match leave_guild(&manager, &guilds, guild_id).await {
                Ok(true) => {
                    tracing::info!(guild = %guild_id, "left voice channel due to inactivity");
                    if let Some(ch) = text_channel {
                        let msg = CreateMessage::new()
                            .content("👋 Left the voice channel due to inactivity.");
                        if let Err(e) = ch.send_message(&http, msg).await {
                            tracing::warn!("couldn't post idle-leave message to {ch}: {e}");
                        }
                    }
                }
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(guild = %guild_id, "couldn't leave voice channel on idle: {e:#}");
                }
            }
        });
        self.guilds.set_idle_task(guild_id, task.abort_handle());
    }
}

/// Handles button interactions (`Pause`/`Resume`, `Skip`, `Restart`) on the persistent card.
pub struct InteractionHandler {
    guilds: Arc<GuildStates>,
    subsonic: Subsonic,
}

impl InteractionHandler {
    pub fn new(guilds: Arc<GuildStates>, subsonic: Subsonic) -> Self {
        Self { guilds, subsonic }
    }
}

#[async_trait]
impl serenity::EventHandler for InteractionHandler {
    async fn interaction_create(&self, ctx: serenity::Context, interaction: Interaction) {
        let Interaction::Component(mci) = interaction else {
            return;
        };
        let id = mci.data.custom_id.as_str();
        if !matches!(id, BTN_PAUSE | BTN_SKIP | BTN_RESTART) {
            return;
        }
        let Some(guild) = mci.guild_id else {
            return;
        };

        let Some(manager) = songbird::get(&ctx).await else {
            return;
        };
        let Some(call) = manager.get(guild) else {
            let _ = mci
                .create_response(
                    &ctx.http,
                    CreateInteractionResponse::Message(
                        CreateInteractionResponseMessage::new()
                            .content("Nothing is playing right now.")
                            .ephemeral(true),
                    ),
                )
                .await;
            return;
        };

        let bot_vc = call.lock().await.current_channel().map(|c| ChannelId::new(c.0.get()));
        let user_vc = ctx.cache.guild(guild).and_then(|g| {
            g.voice_states
                .get(&mci.user.id)
                .and_then(|vs| vs.channel_id)
        });
        if bot_vc.is_none() || bot_vc != user_vc {
            let _ = mci
                .create_response(
                    &ctx.http,
                    CreateInteractionResponse::Message(
                        CreateInteractionResponseMessage::new()
                            .content("Join my voice channel to use playback controls.")
                            .ephemeral(true),
                    ),
                )
                .await;
            return;
        }

        let _ = mci.defer(&ctx.http).await;

        match id {
            BTN_PAUSE => {
                let current = call.lock().await.queue().current();
                if let Some(track) = current {
                    let was_paused = track
                        .get_info()
                        .await
                        .is_ok_and(|i| i.playing == PlayMode::Pause);
                    let res = if was_paused {
                        call.lock().await.queue().resume()
                    } else {
                        call.lock().await.queue().pause()
                    };
                    if res.is_ok() {
                        self.guilds.set_paused_by_idle(guild, false);
                        self.guilds.notify(guild);
                        let song = song_of(&track);
                        upsert_now_playing_card(
                            &ctx.http,
                            &self.guilds,
                            &self.subsonic,
                            guild,
                            &song,
                            !was_paused,
                        )
                        .await;
                    }
                }
            }
            BTN_SKIP => {
                if call.lock().await.queue().skip().is_ok() {
                    self.guilds.notify(guild);
                }
            }
            BTN_RESTART => {
                let current = call.lock().await.queue().current();
                if let Some(track) = current {
                    let _ = track.seek(Duration::ZERO).result();
                    self.guilds.notify(guild);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_pause_flag_round_trips() {
        let states = GuildStates::new(1.0, true);
        let guild = GuildId::new(42);
        assert!(!states.take_paused_by_idle(guild));
        states.set_paused_by_idle(guild, true);
        assert!(states.take_paused_by_idle(guild));
        assert!(!states.take_paused_by_idle(guild));
    }

    #[tokio::test]
    async fn forget_cancels_idle_task_and_clears_flag() {
        let states = GuildStates::new(1.0, true);
        let guild = GuildId::new(7);
        states.set_paused_by_idle(guild, true);
        let handle = tokio::spawn(std::future::pending::<()>()).abort_handle();
        states.set_idle_task(guild, handle);
        assert!(states.has_idle_task(guild));
        states.forget(guild);
        assert!(!states.take_paused_by_idle(guild));
        assert!(!states.has_idle_task(guild));
    }

    #[test]
    fn text_channel_is_sticky_until_moved_or_forgotten() {
        let states = GuildStates::new(1.0, true);
        let guild = GuildId::new(9);
        let ch1 = ChannelId::new(100);
        let ch2 = ChannelId::new(200);
        let ch3 = ChannelId::new(300);

        states.set_text_channel_if_unset(guild, ch1);
        assert_eq!(states.text_channel(guild), Some(ch1));

        // Subsequent commands do not overwrite the sticky channel.
        states.set_text_channel_if_unset(guild, ch2);
        assert_eq!(states.text_channel(guild), Some(ch1));

        // Explicit /move updates it.
        states.set_text_channel(guild, ch3);
        assert_eq!(states.text_channel(guild), Some(ch3));

        // Leaving clears it for the next session.
        states.forget(guild);
        assert_eq!(states.text_channel(guild), None);
    }

    #[test]
    fn now_playing_message_round_trips_and_forgets() {
        let states = GuildStates::new(1.0, true);
        let guild = GuildId::new(11);
        let pair = (ChannelId::new(10), MessageId::new(20));

        assert_eq!(states.now_playing_message(guild), None);
        states.set_now_playing_message(guild, Some(pair));
        assert_eq!(states.now_playing_message(guild), Some(pair));
        assert_eq!(states.take_now_playing_message(guild), Some(pair));
        assert_eq!(states.now_playing_message(guild), None);

        states.set_now_playing_message(guild, Some(pair));
        states.forget(guild);
        assert_eq!(states.now_playing_message(guild), None);
    }

    #[test]
    fn now_playing_components_reflect_paused_state() {
        let playing = serde_json::to_value(now_playing_components(false)).unwrap();
        let paused = serde_json::to_value(now_playing_components(true)).unwrap();

        assert_eq!(playing[0]["components"][0]["custom_id"], BTN_PAUSE);
        assert_eq!(playing[0]["components"][0]["label"], "Pause");
        assert_eq!(playing[0]["components"][1]["custom_id"], BTN_SKIP);
        assert_eq!(playing[0]["components"][2]["custom_id"], BTN_RESTART);

        assert_eq!(paused[0]["components"][0]["custom_id"], BTN_PAUSE);
        assert_eq!(paused[0]["components"][0]["label"], "Resume");
    }
}
