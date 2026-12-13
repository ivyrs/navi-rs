//! Queueing songs into songbird and announcing what plays.

use std::{collections::HashMap, sync::Arc, sync::Mutex as StdMutex};

use async_trait::async_trait;
use poise::serenity_prelude::{
    self as serenity, ChannelId, CreateAttachment, CreateEmbed, CreateMessage, GuildId,
};
use songbird::{
    Call, Event, EventContext, EventHandler, TrackEvent,
    input::HttpRequest,
    tracks::{Track, TrackHandle},
};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    format::{duration, escape},
    subsonic::{Song, Subsonic},
};

pub const EMBED_COLOUR: u32 = 0x3b82f6;

/// Per-guild settings that outlive a single command.
#[derive(Debug, Clone)]
struct GuildState {
    volume: f32,
    /// Where "now playing" messages go: the channel of the last command.
    text_channel: Option<ChannelId>,
    /// The last track announced, so pause/resume doesn't announce again.
    last_announced: Option<Uuid>,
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

    pub fn forget(&self, guild: GuildId) {
        self.with(guild, |s| s.last_announced = None);
    }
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
