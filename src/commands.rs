//! Slash commands.

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, anyhow, bail};
use poise::{
    CreateReply,
    serenity_prelude::{
        AutocompleteChoice, ChannelId, CreateAutocompleteResponse, CreateEmbed, CreateEmbedFooter,
        GuildId,
    },
};
use rand::seq::SliceRandom;
use songbird::{Call, tracks::TrackHandle};
use tokio::sync::Mutex;

use crate::{
    Context, Data, Error,
    format::{
        choice_value, duration, escape, parse_choice, progress_bar, song_label, song_line, truncate,
    },
    player::{self, EMBED_COLOUR, song_of},
    subsonic::{Album, Artist, Playlist, Song},
};

type CommandResult = Result<(), Error>;

pub fn all() -> Vec<poise::Command<Data, Error>> {
    vec![
        play(),
        album(),
        artist(),
        playlist(),
        random(),
        search(),
        queue(),
        nowplaying(),
        skip(),
        pause(),
        resume(),
        stop(),
        shuffle(),
        remove(),
        volume(),
        join(),
        leave(),
    ]
}

// ---------------------------------------------------------------------------
// Voice helpers

fn guild_id(ctx: Context<'_>) -> Result<GuildId, Error> {
    ctx.guild_id()
        .context("This command only works in a server.")
}

async fn songbird(ctx: Context<'_>) -> Result<Arc<songbird::Songbird>, Error> {
    songbird::get(ctx.serenity_context())
        .await
        .context("voice support isn't initialised")
}

fn author_voice_channel(ctx: Context<'_>) -> Option<ChannelId> {
    let guild = ctx.guild()?;
    guild.voice_states.get(&ctx.author().id)?.channel_id
}

/// The guild's call if the bot is in a voice channel.
async fn connected_call(ctx: Context<'_>) -> Result<Arc<Mutex<Call>>, Error> {
    let guild = guild_id(ctx)?;
    let manager = songbird(ctx).await?;
    if let Some(call) = manager.get(guild)
        && call.lock().await.current_channel().is_some()
    {
        ctx.data().guilds.set_text_channel(guild, ctx.channel_id());
        return Ok(call);
    }
    bail!("I'm not in a voice channel. Use `/play` or `/join` first.")
}

/// The guild's call, joining the author's voice channel if not connected.
async fn join_author(ctx: Context<'_>) -> Result<Arc<Mutex<Call>>, Error> {
    let guild = guild_id(ctx)?;
    let manager = songbird(ctx).await?;
    let data = ctx.data();
    data.guilds.set_text_channel(guild, ctx.channel_id());

    let existing = manager.get(guild);
    if let Some(call) = &existing
        && call.lock().await.current_channel().is_some()
    {
        return Ok(call.clone());
    }
    let channel = author_voice_channel(ctx).context("Join a voice channel first.")?;
    let call = manager
        .join(guild, channel)
        .await
        .context("couldn't join your voice channel")?;
    let mut handler = call.lock().await;
    if let Err(e) = handler.deafen(true).await {
        tracing::debug!("couldn't self-deafen: {e}");
    }
    if existing.is_none() {
        player::register_call_events(
            &mut handler,
            guild,
            ctx.serenity_context().http.clone(),
            data.guilds.clone(),
            data.subsonic.clone(),
        );
    }
    drop(handler);
    Ok(call)
}

/// Queues songs and replies with what happened.
async fn queue_songs(ctx: Context<'_>, songs: Vec<Song>, what: String) -> CommandResult {
    if songs.is_empty() {
        bail!("{what} has no songs.");
    }
    let guild = guild_id(ctx)?;
    let call = join_author(ctx).await?;
    let data = ctx.data();
    let queued_before = call.lock().await.queue().len();
    let count = songs.len();
    let first = songs[0].clone();
    let handles = player::enqueue(
        &call,
        songs,
        &data.subsonic,
        &data.http,
        data.guilds.volume(guild),
    )
    .await;

    // Starting from an empty queue: show the now-playing card as the reply,
    // unless the track's own announcement got there first.
    if queued_before == 0
        && data.guilds.announce
        && data.guilds.mark_announced(guild, handles[0].uuid())
    {
        let (embed, cover) = player::song_embed(&data.subsonic, &first, "Now playing").await;
        let embed = if count > 1 {
            embed.footer(CreateEmbedFooter::new(format!(
                "Queued {what} ({count} songs)"
            )))
        } else {
            embed
        };
        let mut reply = CreateReply::default().embed(embed);
        if let Some(cover) = cover {
            reply = reply.attachment(cover);
        }
        ctx.send(reply).await?;
        return Ok(());
    }

    let message = match (count, queued_before) {
        (1, 0) => format!("▶️ Playing {}", song_line(&first)),
        (1, n) => format!("➕ Queued {} at position {n}", song_line(&first)),
        (_, 0) => format!("▶️ Playing {what} ({count} songs)"),
        (_, _) => format!("➕ Queued {what} ({count} songs)"),
    };
    ctx.say(message).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Autocomplete

fn first_choices<T>(
    items: Vec<T>,
    label: impl Fn(&T) -> String,
    id: impl Fn(&T) -> &str,
) -> Vec<AutocompleteChoice> {
    items
        .iter()
        .take(25)
        .map(|item| AutocompleteChoice::new(truncate(&label(item), 100), choice_value(id(item))))
        .collect()
}

async fn song_choices(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    if partial.trim().is_empty() || parse_choice(partial).is_some() {
        return Vec::new();
    }
    match ctx.data().subsonic.search(partial, 25, 0, 0).await {
        Ok(found) => first_choices(found.song, song_label, |s| &s.id),
        Err(e) => {
            tracing::warn!("song autocomplete: {e:#}");
            Vec::new()
        }
    }
}

fn album_label(album: &Album) -> String {
    let mut label = album.name.clone();
    if let Some(artist) = &album.artist {
        label.push_str(&format!(" — {artist}"));
    }
    if let Some(year) = album.year.filter(|y| *y > 0) {
        label.push_str(&format!(" ({year})"));
    }
    label
}

async fn album_choices(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    if partial.trim().is_empty() || parse_choice(partial).is_some() {
        return Vec::new();
    }
    match ctx.data().subsonic.search(partial, 0, 25, 0).await {
        Ok(found) => first_choices(found.album, album_label, |a| &a.id),
        Err(e) => {
            tracing::warn!("album autocomplete: {e:#}");
            Vec::new()
        }
    }
}

async fn artist_choices(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    if partial.trim().is_empty() || parse_choice(partial).is_some() {
        return Vec::new();
    }
    match ctx.data().subsonic.search(partial, 0, 0, 25).await {
        Ok(found) => first_choices(found.artist, |a: &Artist| a.name.clone(), |a| &a.id),
        Err(e) => {
            tracing::warn!("artist autocomplete: {e:#}");
            Vec::new()
        }
    }
}

fn matching_playlists(playlists: Vec<Playlist>, partial: &str) -> Vec<Playlist> {
    let needle = partial.trim().to_lowercase();
    playlists
        .into_iter()
        .filter(|p| p.name.to_lowercase().contains(&needle))
        .collect()
}

async fn playlist_choices(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    if parse_choice(partial).is_some() {
        return Vec::new();
    }
    match ctx.data().subsonic.playlists().await {
        Ok(all) => first_choices(
            matching_playlists(all, partial),
            |p| match p.song_count {
                Some(n) => format!("{} ({n} songs)", p.name),
                None => p.name.clone(),
            },
            |p| &p.id,
        ),
        Err(e) => {
            tracing::warn!("playlist autocomplete: {e:#}");
            Vec::new()
        }
    }
}

async fn autocomplete_song(ctx: Context<'_>, partial: &str) -> CreateAutocompleteResponse {
    CreateAutocompleteResponse::new().set_choices(song_choices(ctx, partial).await)
}

async fn autocomplete_album(ctx: Context<'_>, partial: &str) -> CreateAutocompleteResponse {
    CreateAutocompleteResponse::new().set_choices(album_choices(ctx, partial).await)
}

async fn autocomplete_artist(ctx: Context<'_>, partial: &str) -> CreateAutocompleteResponse {
    CreateAutocompleteResponse::new().set_choices(artist_choices(ctx, partial).await)
}

async fn autocomplete_playlist(ctx: Context<'_>, partial: &str) -> CreateAutocompleteResponse {
    CreateAutocompleteResponse::new().set_choices(playlist_choices(ctx, partial).await)
}

// ---------------------------------------------------------------------------
// Library commands

/// Play a song from the library, or add it to the queue
#[poise::command(slash_command, guild_only)]
pub async fn play(
    ctx: Context<'_>,
    #[description = "Song title or artist"]
    #[autocomplete = "autocomplete_song"]
    song: String,
) -> CommandResult {
    ctx.defer().await?;
    let subsonic = &ctx.data().subsonic;
    let song = match parse_choice(&song) {
        Some(id) => subsonic.song(id).await?,
        None => subsonic
            .search(&song, 1, 0, 0)
            .await?
            .song
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("No songs match `{}`.", truncate(&song, 100)))?,
    };
    let what = format!("**{}**", escape(&song.title));
    queue_songs(ctx, vec![song], what).await
}

/// Queue a whole album
#[poise::command(slash_command, guild_only)]
pub async fn album(
    ctx: Context<'_>,
    #[description = "Album name"]
    #[autocomplete = "autocomplete_album"]
    album: String,
    #[description = "Shuffle the album's songs"] shuffle: Option<bool>,
) -> CommandResult {
    ctx.defer().await?;
    let subsonic = &ctx.data().subsonic;
    let id = match parse_choice(&album) {
        Some(id) => id.to_owned(),
        None => {
            subsonic
                .search(&album, 0, 1, 0)
                .await?
                .album
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("No albums match `{}`.", truncate(&album, 100)))?
                .id
        }
    };
    let mut album = subsonic.album(&id).await?;
    if shuffle.unwrap_or(false) {
        album.song.shuffle(&mut rand::rng());
    }
    let what = format!("the album **{}**", escape(&album.name));
    queue_songs(ctx, album.song, what).await
}

/// Queue every album by an artist
#[poise::command(slash_command, guild_only)]
pub async fn artist(
    ctx: Context<'_>,
    #[description = "Artist name"]
    #[autocomplete = "autocomplete_artist"]
    artist: String,
    #[description = "Shuffle the songs"] shuffle: Option<bool>,
) -> CommandResult {
    ctx.defer().await?;
    let subsonic = &ctx.data().subsonic;
    let id = match parse_choice(&artist) {
        Some(id) => id.to_owned(),
        None => {
            subsonic
                .search(&artist, 0, 0, 1)
                .await?
                .artist
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("No artists match `{}`.", truncate(&artist, 100)))?
                .id
        }
    };
    let (artist, mut songs) = subsonic.artist_songs(&id).await?;
    if shuffle.unwrap_or(false) {
        songs.shuffle(&mut rand::rng());
    }
    let what = format!("everything by **{}**", escape(&artist.name));
    queue_songs(ctx, songs, what).await
}

/// Queue one of your Navidrome playlists
#[poise::command(slash_command, guild_only)]
pub async fn playlist(
    ctx: Context<'_>,
    #[description = "Playlist name"]
    #[autocomplete = "autocomplete_playlist"]
    playlist: String,
    #[description = "Shuffle the playlist"] shuffle: Option<bool>,
) -> CommandResult {
    ctx.defer().await?;
    let subsonic = &ctx.data().subsonic;
    let id = match parse_choice(&playlist) {
        Some(id) => id.to_owned(),
        None => {
            matching_playlists(subsonic.playlists().await?, &playlist)
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("No playlists match `{}`.", truncate(&playlist, 100)))?
                .id
        }
    };
    let mut playlist = subsonic.playlist(&id).await?;
    if shuffle.unwrap_or(false) {
        playlist.entry.shuffle(&mut rand::rng());
    }
    let what = format!("the playlist **{}**", escape(&playlist.name));
    queue_songs(ctx, playlist.entry, what).await
}

/// Queue random songs from the library
#[poise::command(slash_command, guild_only)]
pub async fn random(
    ctx: Context<'_>,
    #[description = "How many songs (default 25)"]
    #[min = 1]
    #[max = 200]
    count: Option<u32>,
) -> CommandResult {
    ctx.defer().await?;
    let songs = ctx
        .data()
        .subsonic
        .random_songs(count.unwrap_or(25))
        .await?;
    queue_songs(ctx, songs, "random songs".into()).await
}

/// Search the library without playing anything
#[poise::command(slash_command, guild_only)]
pub async fn search(
    ctx: Context<'_>,
    #[description = "What to look for"] query: String,
) -> CommandResult {
    ctx.defer().await?;
    let found = ctx.data().subsonic.search(&query, 10, 5, 5).await?;
    let mut embed = CreateEmbed::new()
        .title(format!("Results for “{}”", truncate(&query, 100)))
        .colour(EMBED_COLOUR);
    if found.song.is_empty() && found.album.is_empty() && found.artist.is_empty() {
        embed = embed.description("Nothing found.");
    }
    let list = |lines: Vec<String>| truncate(&lines.join("\n"), 1024);
    if !found.artist.is_empty() {
        embed = embed.field(
            "Artists",
            list(found.artist.iter().map(|a| escape(&a.name)).collect()),
            false,
        );
    }
    if !found.album.is_empty() {
        embed = embed.field(
            "Albums",
            list(
                found
                    .album
                    .iter()
                    .map(|a| escape(&album_label(a)))
                    .collect(),
            ),
            false,
        );
    }
    if !found.song.is_empty() {
        let lines = found
            .song
            .iter()
            .map(|s| match s.duration {
                Some(d) => format!("{} `{}`", song_line(s), duration(d)),
                None => song_line(s),
            })
            .collect();
        embed = embed.field("Songs", list(lines), false);
    }
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Playback commands

async fn current_track(call: &Arc<Mutex<Call>>) -> Result<TrackHandle, Error> {
    call.lock()
        .await
        .queue()
        .current()
        .context("Nothing is playing.")
}

/// Show the queue
#[poise::command(slash_command, guild_only)]
pub async fn queue(
    ctx: Context<'_>,
    #[description = "Page number"]
    #[min = 1]
    page: Option<usize>,
) -> CommandResult {
    const PER_PAGE: usize = 10;
    let call = connected_call(ctx).await?;
    let tracks = call.lock().await.queue().current_queue();
    let Some((current, upcoming)) = tracks.split_first() else {
        ctx.say("The queue is empty.").await?;
        return Ok(());
    };

    let song = song_of(current);
    let position = current
        .get_info()
        .await
        .map(|i| i.position)
        .unwrap_or_default();
    let mut description = format!(
        "**Now playing:** {} `{}/{}`\n\n",
        song_line(&song),
        duration(position.as_secs()),
        song.duration.map(duration).unwrap_or_else(|| "?".into()),
    );

    let pages = upcoming.len().div_ceil(PER_PAGE).max(1);
    let page = page.unwrap_or(1).clamp(1, pages);
    if upcoming.is_empty() {
        description.push_str("_Nothing queued after this._");
    }
    for (index, track) in upcoming
        .iter()
        .enumerate()
        .skip((page - 1) * PER_PAGE)
        .take(PER_PAGE)
    {
        let song = song_of(track);
        let length = song.duration.map(duration).unwrap_or_else(|| "?".into());
        description.push_str(&format!(
            "`{}.` {} `{length}`\n",
            index + 1,
            song_line(&song)
        ));
    }

    let remaining: u64 = upcoming
        .iter()
        .filter_map(|t| song_of(t).duration)
        .sum::<u64>()
        + song
            .duration
            .unwrap_or(0)
            .saturating_sub(position.as_secs());
    let footer = format!(
        "Page {page}/{pages} • {} upcoming • {} left",
        upcoming.len(),
        duration(remaining)
    );
    let embed = CreateEmbed::new()
        .title("Queue")
        .description(description)
        .footer(CreateEmbedFooter::new(footer))
        .colour(EMBED_COLOUR);
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Show the song that's playing
#[poise::command(slash_command, guild_only, rename = "nowplaying")]
pub async fn nowplaying(ctx: Context<'_>) -> CommandResult {
    let call = connected_call(ctx).await?;
    let track = current_track(&call).await?;
    let song = song_of(&track);
    let info = track.get_info().await.ok();
    let position = info
        .as_ref()
        .map(|i| i.position)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let paused = info.is_some_and(|i| i.playing == songbird::tracks::PlayMode::Pause);

    let (mut embed, cover) = player::song_embed(
        &ctx.data().subsonic,
        &song,
        if paused { "Paused" } else { "Now playing" },
    )
    .await;
    if let Some(total) = song.duration {
        embed = embed.field(
            "Progress",
            format!(
                "{} `{}/{}`",
                progress_bar(position, total, 16),
                duration(position),
                duration(total)
            ),
            false,
        );
    }
    let mut reply = CreateReply::default().embed(embed);
    if let Some(cover) = cover {
        reply = reply.attachment(cover);
    }
    ctx.send(reply).await?;
    Ok(())
}

/// Skip the current song (or several)
#[poise::command(slash_command, guild_only)]
pub async fn skip(
    ctx: Context<'_>,
    #[description = "How many songs to skip (default 1)"]
    #[min = 1]
    count: Option<usize>,
) -> CommandResult {
    let call = connected_call(ctx).await?;
    let handler = call.lock().await;
    let queue = handler.queue();
    let current = queue.current().context("Nothing is playing.")?;
    let count = count.unwrap_or(1).min(queue.len());
    // Drop the songs right after the current one, then skip the current one.
    for _ in 1..count {
        if let Some(track) = queue.dequeue(1) {
            let _ = track.handle().stop();
        }
    }
    queue.skip()?;
    drop(handler);
    let message = match count {
        1 => format!("⏭️ Skipped {}", song_line(&song_of(&current))),
        n => format!("⏭️ Skipped {n} songs"),
    };
    ctx.say(message).await?;
    Ok(())
}

/// Pause playback
#[poise::command(slash_command, guild_only)]
pub async fn pause(ctx: Context<'_>) -> CommandResult {
    let call = connected_call(ctx).await?;
    current_track(&call).await?;
    call.lock().await.queue().pause()?;
    ctx.data().guilds.set_paused_by_idle(guild_id(ctx)?, false);
    ctx.say("⏸️ Paused.").await?;
    Ok(())
}

/// Resume playback
#[poise::command(slash_command, guild_only)]
pub async fn resume(ctx: Context<'_>) -> CommandResult {
    let call = connected_call(ctx).await?;
    current_track(&call).await?;
    call.lock().await.queue().resume()?;
    ctx.data().guilds.set_paused_by_idle(guild_id(ctx)?, false);
    ctx.say("▶️ Resumed.").await?;
    Ok(())
}

/// Stop playback and clear the queue
#[poise::command(slash_command, guild_only)]
pub async fn stop(ctx: Context<'_>) -> CommandResult {
    let call = connected_call(ctx).await?;
    call.lock().await.queue().stop();
    ctx.data().guilds.forget(guild_id(ctx)?);
    ctx.say("⏹️ Stopped and cleared the queue.").await?;
    Ok(())
}

/// Shuffle the upcoming songs
#[poise::command(slash_command, guild_only)]
pub async fn shuffle(ctx: Context<'_>) -> CommandResult {
    let call = connected_call(ctx).await?;
    let upcoming = {
        let handler = call.lock().await;
        handler.queue().modify_queue(|queue| {
            if queue.len() > 2 {
                queue.make_contiguous()[1..].shuffle(&mut rand::rng());
            }
            queue.len().saturating_sub(1)
        })
    };
    ctx.say(format!("🔀 Shuffled {upcoming} upcoming songs."))
        .await?;
    Ok(())
}

/// Remove a song from the queue
#[poise::command(slash_command, guild_only)]
pub async fn remove(
    ctx: Context<'_>,
    #[description = "Its number in /queue"]
    #[min = 1]
    position: usize,
) -> CommandResult {
    let call = connected_call(ctx).await?;
    let removed = call.lock().await.queue().dequeue(position);
    let track = removed.with_context(|| format!("There's no song at position {position}."))?;
    let song = song_of(&track.handle());
    let _ = track.handle().stop();
    ctx.say(format!("🗑️ Removed {}", song_line(&song))).await?;
    Ok(())
}

/// Show or set the volume
#[poise::command(slash_command, guild_only)]
pub async fn volume(
    ctx: Context<'_>,
    #[description = "Volume in percent (0–200)"]
    #[min = 0]
    #[max = 200]
    percent: Option<u32>,
) -> CommandResult {
    let guild = guild_id(ctx)?;
    let guilds = &ctx.data().guilds;
    let Some(percent) = percent else {
        let current = (guilds.volume(guild) * 100.0).round();
        ctx.say(format!("🔊 Volume is {current}%.")).await?;
        return Ok(());
    };
    let volume = percent.min(200) as f32 / 100.0;
    guilds.set_volume(guild, volume);
    if let Some(call) = songbird(ctx).await?.get(guild) {
        for track in call.lock().await.queue().current_queue() {
            let _ = track.set_volume(volume);
        }
    }
    ctx.say(format!("🔊 Volume set to {percent}%.")).await?;
    Ok(())
}

/// Join your voice channel
#[poise::command(slash_command, guild_only)]
pub async fn join(ctx: Context<'_>) -> CommandResult {
    let call = join_author(ctx).await?;
    let channel = call.lock().await.current_channel();
    match channel {
        Some(channel) => ctx.say(format!("👋 Joined <#{}>.", channel.0)).await?,
        None => ctx.say("👋 Joined.").await?,
    };
    Ok(())
}

/// Leave the voice channel and clear the queue
#[poise::command(slash_command, guild_only)]
pub async fn leave(ctx: Context<'_>) -> CommandResult {
    let guild = guild_id(ctx)?;
    let manager = songbird(ctx).await?;
    if !player::leave_guild(&manager, &ctx.data().guilds, guild)
        .await
        .context("couldn't leave the voice channel")?
    {
        bail!("I'm not in a voice channel.");
    }
    ctx.say("👋 Left the voice channel.").await?;
    Ok(())
}
