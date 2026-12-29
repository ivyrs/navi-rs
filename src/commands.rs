//! Slash commands.

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, anyhow, bail};
use poise::{
    CreateReply,
    serenity_prelude::{
        AutocompleteChoice, ChannelId, CreateAttachment, CreateAutocompleteResponse, CreateEmbed,
        CreateEmbedFooter, GuildId,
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
    subsonic::{Album, Artist, Song, Subsonic, matching_playlists, playlist_for_user, playlists_for_user},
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
        move_channel(),
        skip(),
        pause(),
        resume(),
        stop(),
        shuffle(),
        clear(),
        remove(),
        volume(),
        join(),
        leave(),
        tealfm(),
        navidrome(),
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
        ctx.data()
            .guilds
            .set_text_channel_if_unset(guild, ctx.channel_id());
        return Ok(call);
    }
    bail!("I'm not in a voice channel. Use `/play` or `/join` first.")
}

/// The guild's call, joining the author's voice channel if not connected.
async fn join_author(ctx: Context<'_>) -> Result<Arc<Mutex<Call>>, Error> {
    let guild = guild_id(ctx)?;
    let manager = songbird(ctx).await?;
    let data = ctx.data();
    data.guilds
        .set_text_channel_if_unset(guild, ctx.channel_id());

    let channel = author_voice_channel(ctx).context("Join a voice channel first.")?;
    player::join_channel(
        &manager,
        guild,
        channel,
        ctx.serenity_context().http.clone(),
        ctx.serenity_context().cache.clone(),
        data.guilds.clone(),
        data.subsonic.clone(),
        data.teal.clone(),
    )
    .await
}

/// Queues songs and replies with what happened.
async fn queue_songs(
    ctx: Context<'_>,
    songs: Vec<Song>,
    what: String,
    next: bool,
) -> CommandResult {
    if songs.is_empty() {
        bail!("{what} has no songs.");
    }
    let guild = guild_id(ctx)?;
    let call = join_author(ctx).await?;
    let data = ctx.data();
    let queued_before = call.lock().await.queue().len();
    let count = songs.len();
    let first = songs[0].clone();
    player::enqueue(
        &call,
        songs,
        &data.subsonic,
        &data.http,
        data.guilds.volume(guild),
        next,
    )
    .await;
    data.guilds.notify(guild);

    let message = match (count, queued_before, next) {
        (1, 0, _) => format!("▶️ Playing {}", song_line(&first)),
        (1, _, true) => format!("⏭️ Queued {} next", song_line(&first)),
        (1, n, false) => format!("➕ Queued {} at position {n}", song_line(&first)),
        (_, 0, _) => format!("▶️ Playing {what} ({count} songs)"),
        (_, _, true) => format!("⏭️ Queued {what} next ({count} songs)"),
        (_, _, false) => format!("➕ Queued {what} ({count} songs)"),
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

fn user_subsonic(ctx: Context<'_>) -> Option<Subsonic> {
    let uid = ctx.author().id.get();
    match ctx.data().teal.db.get_navidrome_link(uid) {
        Ok(Some(link)) => Some(ctx.data().subsonic.with_api_key(link.api_key)),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(user_id = uid, "failed to look up Navidrome link: {e:#}");
            None
        }
    }
}

async fn playlist_choices(ctx: Context<'_>, partial: &str) -> Vec<AutocompleteChoice> {
    if parse_choice(partial).is_some() {
        return Vec::new();
    }
    let user_client = user_subsonic(ctx);
    match playlists_for_user(user_client.as_ref(), &ctx.data().subsonic).await {
        Ok(all) => first_choices(
            matching_playlists(all, partial),
            |p| match (&p.owner, p.song_count) {
                (Some(owner), Some(n)) => format!("{} — {owner} ({n} songs)", p.name),
                (Some(owner), None) => format!("{} — {owner}", p.name),
                (None, Some(n)) => format!("{} ({n} songs)", p.name),
                (None, None) => p.name.clone(),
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
    #[description = "Queue next (right after the current song)"] next: Option<bool>,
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
    queue_songs(ctx, vec![song], what, next.unwrap_or(false)).await
}

/// Queue a whole album
#[poise::command(slash_command, guild_only)]
pub async fn album(
    ctx: Context<'_>,
    #[description = "Album name"]
    #[autocomplete = "autocomplete_album"]
    album: String,
    #[description = "Shuffle the album's songs"] shuffle: Option<bool>,
    #[description = "Queue next (right after the current song)"] next: Option<bool>,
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
    queue_songs(ctx, album.song, what, next.unwrap_or(false)).await
}

/// Queue every album by an artist
#[poise::command(slash_command, guild_only)]
pub async fn artist(
    ctx: Context<'_>,
    #[description = "Artist name"]
    #[autocomplete = "autocomplete_artist"]
    artist: String,
    #[description = "Shuffle the songs"] shuffle: Option<bool>,
    #[description = "Queue next (right after the current song)"] next: Option<bool>,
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
    queue_songs(ctx, songs, what, next.unwrap_or(false)).await
}

/// Queue one of your Navidrome playlists
#[poise::command(slash_command, guild_only)]
pub async fn playlist(
    ctx: Context<'_>,
    #[description = "Playlist name"]
    #[autocomplete = "autocomplete_playlist"]
    playlist: String,
    #[description = "Shuffle the playlist"] shuffle: Option<bool>,
    #[description = "Queue next (right after the current song)"] next: Option<bool>,
) -> CommandResult {
    ctx.defer().await?;
    let subsonic = &ctx.data().subsonic;
    let user_client = user_subsonic(ctx);
    let id = match parse_choice(&playlist) {
        Some(id) => id.to_owned(),
        None => {
            matching_playlists(
                playlists_for_user(user_client.as_ref(), subsonic).await?,
                &playlist,
            )
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("No playlists match `{}`.", truncate(&playlist, 100)))?
            .id
        }
    };
    let mut playlist = playlist_for_user(&id, user_client.as_ref(), subsonic).await?;
    if shuffle.unwrap_or(false) {
        playlist.entry.shuffle(&mut rand::rng());
    }
    let what = format!("the playlist **{}**", escape(&playlist.name));
    queue_songs(ctx, playlist.entry, what, next.unwrap_or(false)).await
}

/// Queue random songs from the library
#[poise::command(slash_command, guild_only)]
pub async fn random(
    ctx: Context<'_>,
    #[description = "How many songs (default 25)"]
    #[min = 1]
    #[max = 200]
    count: Option<u32>,
    #[description = "Queue next (right after the current song)"] next: Option<bool>,
) -> CommandResult {
    ctx.defer().await?;
    let songs = ctx
        .data()
        .subsonic
        .random_songs(count.unwrap_or(25))
        .await?;
    queue_songs(ctx, songs, "random songs".into(), next.unwrap_or(false)).await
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

/// Builds the "Now playing" (or "Paused") embed and cover attachment for a track.
async fn nowplaying_embed(
    subsonic: &crate::subsonic::Subsonic,
    track: &TrackHandle,
) -> (CreateEmbed, Option<CreateAttachment>) {
    let song = song_of(track);
    let info = track.get_info().await.ok();
    let position = info
        .as_ref()
        .map(|i| i.position)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let paused = info.is_some_and(|i| i.playing == songbird::tracks::PlayMode::Pause);

    let (mut embed, cover) = player::song_embed(
        subsonic,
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
    (embed, cover)
}

/// Show the song that's playing
#[poise::command(slash_command, guild_only, rename = "nowplaying")]
pub async fn nowplaying(ctx: Context<'_>) -> CommandResult {
    let call = connected_call(ctx).await?;
    let track = current_track(&call).await?;
    let (embed, cover) = nowplaying_embed(&ctx.data().subsonic, &track).await;
    let mut reply = CreateReply::default().embed(embed);
    if let Some(cover) = cover {
        reply = reply.attachment(cover);
    }
    ctx.send(reply).await?;
    Ok(())
}

/// Move "now playing" announcements to this channel (or another channel)
#[poise::command(slash_command, guild_only, rename = "move")]
pub async fn move_channel(
    ctx: Context<'_>,
    #[description = "Channel to move announcements to (defaults to this channel)"]
    #[channel_types("Text", "Voice", "PublicThread", "PrivateThread", "News")]
    channel: Option<ChannelId>,
) -> CommandResult {
    let guild = guild_id(ctx)?;
    let call = connected_call(ctx).await?;
    let target = channel.unwrap_or_else(|| ctx.channel_id());
    ctx.data().guilds.set_text_channel(guild, target);

    ctx.say(format!("📌 Moved now-playing announcements to <#{target}>."))
        .await?;

    let current = call.lock().await.queue().current();
    if let Some(track) = current {
        let paused = track
            .get_info()
            .await
            .is_ok_and(|i| i.playing == songbird::tracks::PlayMode::Pause);
        let song = song_of(&track);
        player::upsert_now_playing_card(
            &ctx.serenity_context().http,
            &ctx.data().guilds,
            &ctx.data().subsonic,
            guild,
            &song,
            paused,
        )
        .await;
    }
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
    let guild = guild_id(ctx)?;
    let call = connected_call(ctx).await?;
    let track = current_track(&call).await?;
    call.lock().await.queue().pause()?;
    ctx.data().guilds.set_paused_by_idle(guild, false);
    ctx.data().guilds.notify(guild);
    let song = song_of(&track);
    player::upsert_now_playing_card(
        &ctx.serenity_context().http,
        &ctx.data().guilds,
        &ctx.data().subsonic,
        guild,
        &song,
        true,
    )
    .await;
    ctx.say("⏸️ Paused.").await?;
    Ok(())
}

/// Resume playback
#[poise::command(slash_command, guild_only)]
pub async fn resume(ctx: Context<'_>) -> CommandResult {
    let guild = guild_id(ctx)?;
    let call = connected_call(ctx).await?;
    let track = current_track(&call).await?;
    call.lock().await.queue().resume()?;
    ctx.data().guilds.set_paused_by_idle(guild, false);
    ctx.data().guilds.notify(guild);
    let song = song_of(&track);
    player::upsert_now_playing_card(
        &ctx.serenity_context().http,
        &ctx.data().guilds,
        &ctx.data().subsonic,
        guild,
        &song,
        false,
    )
    .await;
    ctx.say("▶️ Resumed.").await?;
    Ok(())
}

/// Stop playback and clear the queue
#[poise::command(slash_command, guild_only)]
pub async fn stop(ctx: Context<'_>) -> CommandResult {
    let guild = guild_id(ctx)?;
    let call = connected_call(ctx).await?;
    call.lock().await.queue().stop();
    player::clear_now_playing_buttons(&ctx.serenity_context().http, &ctx.data().guilds, guild)
        .await;
    ctx.data().guilds.forget(guild);
    ctx.data().guilds.notify(guild);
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

/// Clear upcoming songs from the queue
#[poise::command(slash_command, guild_only)]
pub async fn clear(ctx: Context<'_>) -> CommandResult {
    let guild = guild_id(ctx)?;
    let call = connected_call(ctx).await?;
    let removed = {
        let handler = call.lock().await;
        handler.queue().modify_queue(|queue| {
            if queue.len() <= 1 {
                return Vec::new();
            }
            queue.split_off(1).into_iter().collect()
        })
    };
    let count = removed.len();
    for track in removed {
        let _ = track.handle().stop();
    }
    if count > 0 {
        ctx.data().guilds.notify(guild);
    }
    let message = match count {
        0 => "The queue has no upcoming songs to clear.".to_owned(),
        1 => "🧹 Cleared 1 upcoming song.".to_owned(),
        n => format!("🧹 Cleared {n} upcoming songs."),
    };
    ctx.say(message).await?;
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
    player::clear_now_playing_buttons(&ctx.serenity_context().http, &ctx.data().guilds, guild)
        .await;
    if !player::leave_guild(&manager, &ctx.data().guilds, guild)
        .await
        .context("couldn't leave the voice channel")?
    {
        bail!("I'm not in a voice channel.");
    }
    ctx.say("👋 Left the voice channel.").await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// teal.fm / ATProto scrobbling

/// Link or manage your Bluesky / teal.fm scrobbling
#[poise::command(
    slash_command,
    subcommands("tealfm_link", "tealfm_status", "tealfm_toggle", "tealfm_unlink"),
    subcommand_required
)]
pub async fn tealfm(_ctx: Context<'_>) -> CommandResult {
    Ok(())
}

/// Link your Bluesky / ATProto account for teal.fm scrobbling
#[poise::command(slash_command, rename = "link", ephemeral)]
pub async fn tealfm_link(
    ctx: Context<'_>,
    #[description = "Your Bluesky handle (e.g. alice.bsky.social) or PDS URL"] handle: String,
) -> CommandResult {
    ctx.defer_ephemeral().await?;
    let url = ctx
        .data()
        .teal
        .start_link(ctx.author().id.get(), &handle)
        .await?;
    ctx.say(format!(
        "Open this link to authorize **navi-rs** with your Bluesky / ATProto account:\n{url}"
    ))
    .await?;
    Ok(())
}

/// Check your teal.fm link and scrobbling status
#[poise::command(slash_command, rename = "status", ephemeral)]
pub async fn tealfm_status(ctx: Context<'_>) -> CommandResult {
    let link = ctx.data().teal.db.get_teal_link(ctx.author().id.get())?;
    let msg = match link {
        Some(l) => format!(
            "Linked to `{}` — scrobbling is **{}**.",
            l.did,
            if l.enabled { "enabled" } else { "paused" }
        ),
        None => "Not linked yet. Use `/tealfm link <handle>` to connect your Bluesky account."
            .to_owned(),
    };
    ctx.say(msg).await?;
    Ok(())
}

/// Enable or pause teal.fm scrobbling without unlinking
#[poise::command(slash_command, rename = "toggle", ephemeral)]
pub async fn tealfm_toggle(ctx: Context<'_>) -> CommandResult {
    let uid = ctx.author().id.get();
    let Some(link) = ctx.data().teal.db.get_teal_link(uid)? else {
        bail!("Not linked yet. Use `/tealfm link <handle>` first.");
    };
    let next = !link.enabled;
    ctx.data().teal.db.set_teal_enabled(uid, next)?;
    ctx.say(format!(
        "teal.fm scrobbling is now **{}**.",
        if next { "enabled" } else { "paused" }
    ))
    .await?;
    Ok(())
}

/// Unlink your Bluesky / teal.fm account
#[poise::command(slash_command, rename = "unlink", ephemeral)]
pub async fn tealfm_unlink(ctx: Context<'_>) -> CommandResult {
    if ctx.data().teal.unlink(ctx.author().id.get()).await? {
        ctx.say("Unlinked your teal.fm / ATProto account.").await?;
    } else {
        ctx.say("You don't have a linked teal.fm account.").await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Per-user Navidrome scrobbling

/// Link or manage your personal Navidrome account for scrobbling
#[poise::command(
    slash_command,
    subcommands(
        "navidrome_link",
        "navidrome_status",
        "navidrome_toggle",
        "navidrome_unlink"
    ),
    subcommand_required
)]
pub async fn navidrome(_ctx: Context<'_>) -> CommandResult {
    Ok(())
}

/// Masks an API key for display (e.g. `nds_1THi…IY31`).
fn mask_api_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 10 {
        return "***".to_owned();
    }
    let head: String = chars[..8].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

/// Link your Navidrome API key so bot plays scrobble to your library (and Teal plugin)
#[poise::command(slash_command, rename = "link", ephemeral)]
pub async fn navidrome_link(
    ctx: Context<'_>,
    #[description = "Your Navidrome API key (e.g. nds_...)"] api_key: String,
) -> CommandResult {
    ctx.defer_ephemeral().await?;
    let api_key = api_key.trim();
    if api_key.is_empty() {
        bail!("API key cannot be empty.");
    }
    ctx.data()
        .subsonic
        .with_api_key(api_key)
        .ping()
        .await
        .context("Couldn't authenticate to Navidrome with that API key")?;
    ctx.data()
        .teal
        .db
        .upsert_navidrome_link(ctx.author().id.get(), api_key)?;
    ctx.say(format!(
        "Linked Navidrome API key `{}`. Tracks played while you're in voice chat will scrobble to Navidrome directly (skipping direct teal.fm scrobbling to avoid duplicates).",
        mask_api_key(api_key)
    ))
    .await?;
    Ok(())
}

/// Check your Navidrome link and scrobbling status
#[poise::command(slash_command, rename = "status", ephemeral)]
pub async fn navidrome_status(ctx: Context<'_>) -> CommandResult {
    let link = ctx
        .data()
        .teal
        .db
        .get_navidrome_link(ctx.author().id.get())?;
    let msg = match link {
        Some(l) => format!(
            "Linked with API key `{}` — scrobbling is **{}**.",
            mask_api_key(&l.api_key),
            if l.enabled { "enabled" } else { "paused" }
        ),
        None => {
            "Not linked yet. Use `/navidrome link <api_key>` to connect your Navidrome account."
                .to_owned()
        }
    };
    ctx.say(msg).await?;
    Ok(())
}

/// Enable or pause Navidrome scrobbling without unlinking
#[poise::command(slash_command, rename = "toggle", ephemeral)]
pub async fn navidrome_toggle(ctx: Context<'_>) -> CommandResult {
    let uid = ctx.author().id.get();
    let Some(link) = ctx.data().teal.db.get_navidrome_link(uid)? else {
        bail!("Not linked yet. Use `/navidrome link <api_key>` first.");
    };
    let next = !link.enabled;
    ctx.data().teal.db.set_navidrome_enabled(uid, next)?;
    ctx.say(format!(
        "Navidrome scrobbling is now **{}**.",
        if next { "enabled" } else { "paused" }
    ))
    .await?;
    Ok(())
}

/// Unlink your Navidrome account
#[poise::command(slash_command, rename = "unlink", ephemeral)]
pub async fn navidrome_unlink(ctx: Context<'_>) -> CommandResult {
    if ctx
        .data()
        .teal
        .db
        .delete_navidrome_link(ctx.author().id.get())?
        .is_some()
    {
        ctx.say("Unlinked your Navidrome account.").await?;
    } else {
        ctx.say("You don't have a linked Navidrome account.").await?;
    }
    Ok(())
}
