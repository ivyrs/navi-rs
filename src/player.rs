//! Queueing songs into songbird and announcing what plays.

use std::{collections::HashMap, sync::Arc, sync::Mutex as StdMutex, time::Duration};

use async_trait::async_trait;
use poise::serenity_prelude::{
    self as serenity, ChannelId, CreateAttachment, CreateEmbed, CreateMessage, GuildId, VoiceState,
};
use songbird::{
    Call, Event, EventContext, EventHandler, TrackEvent,
    input::HttpRequest,
    tracks::{PlayMode, Track, TrackHandle},
};
use tokio::{sync::Mutex, task::AbortHandle};
use uuid::Uuid;

use crate::{
    format::{duration, escape},
    subsonic::{Song, Subsonic},
};

pub const EMBED_COLOUR: u32 = 0x3b82f6;

/// Per-guild settings that outlive a single command.
#[derive(Debug)]
struct GuildState {
    volume: f32,
    /// Where "now playing" messages go: the channel of the last command.
    text_channel: Option<ChannelId>,
    /// The last track announced, so pause/resume doesn't announce again.
    last_announced: Option<Uuid>,
    /// Whether playback was paused automatically because the channel emptied.
    paused_by_idle: bool,
    /// Pending auto-leave timer handle, aborted when someone rejoins or on leave.
    idle_task: Option<AbortHandle>,
}

#[derive(Debug)]
pub struct GuildStates {
    inner: StdMutex<HashMap<GuildId, GuildState>>,
    default_volume: f32,
    pub announce: bool,
}

impl GuildStates {
    pub fn new(default_volume: f32, announce: bool) -> Self {
        Self {
            inner: StdMutex::default(),
            default_volume,
            announce,
        }
    }

    fn with<R>(&self, guild: GuildId, f: impl FnOnce(&mut GuildState) -> R) -> R {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let state = map.entry(guild).or_insert_with(|| GuildState {
            volume: self.default_volume,
            text_channel: None,
            last_announced: None,
            paused_by_idle: false,
            idle_task: None,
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

    pub fn forget(&self, guild: GuildId) {
        self.with(guild, |s| {
            s.last_announced = None;
            s.paused_by_idle = false;
            if let Some(prev) = s.idle_task.take() {
                prev.abort();
            }
        });
    }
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
    Ok(true)
}

/// The song a queued track plays. Every track this bot queues carries one.
pub fn song_of(handle: &TrackHandle) -> Arc<Song> {
    handle.data::<Song>()
}

/// Adds `songs` to the end of the guild queue; playback starts by itself if
/// the queue was empty. Returns the new tracks' handles.
pub async fn enqueue(
    call: &Arc<Mutex<Call>>,
    songs: Vec<Song>,
    subsonic: &Subsonic,
    http: &reqwest::Client,
    volume: f32,
) -> Vec<TrackHandle> {
    let mut handler = call.lock().await;
    let mut handles = Vec::with_capacity(songs.len());
    for song in songs {
        let url = subsonic.stream_url(&song.id);
        // Lazy: nothing is fetched until the queue reaches this track.
        let input = HttpRequest::new(http.clone(), url.to_string());
        let track = Track::new_with_data(input.into(), Arc::new(song)).volume(volume);
        handles.push(handler.enqueue(track).await);
    }
    handles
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
    guilds: Arc<GuildStates>,
    subsonic: Subsonic,
) {
    let notifier = Notifier {
        guild,
        http,
        guilds,
        subsonic,
    };
    call.add_global_event(Event::Track(TrackEvent::Play), Announce(notifier.clone()));
    call.add_global_event(Event::Track(TrackEvent::Error), ReportError(notifier));
}

#[derive(Clone)]
struct Notifier {
    guild: GuildId,
    http: Arc<serenity::Http>,
    guilds: Arc<GuildStates>,
    subsonic: Subsonic,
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
            if !n.guilds.announce || !n.guilds.mark_announced(n.guild, handle.uuid()) {
                continue;
            }
            let song = song_of(handle);
            tracing::info!(guild = %n.guild, "now playing {} ({})", song.title, song.id);
            let (embed, cover) = song_embed(&n.subsonic, &song, "Now playing").await;
            let mut message = CreateMessage::new().embed(embed);
            if let Some(cover) = cover {
                message = message.add_file(cover);
            }
            n.send(message).await;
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
}
