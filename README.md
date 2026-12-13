# navi-rs

A Discord music bot that plays music from your [Navidrome](https://www.navidrome.org/) library. It is written in Rust with [serenity](https://github.com/serenity-rs/serenity), [poise](https://github.com/serenity-rs/poise) for slash commands and [songbird](https://github.com/serenity-rs/songbird) for voice.

The bot talks to Navidrome through the Subsonic API, so it should also work with other Subsonic-compatible servers (Gonic, Airsonic, ...). Only Navidrome has been tested.

## Commands

| Command | What it does |
| --- | --- |
| `/play <song>` | Play a song, or add it to the queue. Suggests matches as you type. |
| `/album <album> [shuffle]` | Queue a whole album. |
| `/artist <artist> [shuffle]` | Queue every album by an artist, oldest first. |
| `/playlist <playlist> [shuffle]` | Queue one of the bot user's Navidrome playlists. |
| `/random [count]` | Queue random songs (25 by default). |
| `/search <query>` | List matching artists, albums and songs. |
| `/queue [page]` | Show the queue. |
| `/nowplaying` | Show the current song with its cover and progress. |
| `/skip [count]`, `/pause`, `/resume` | Playback controls. |
| `/stop` | Stop and clear the queue. |
| `/shuffle` | Shuffle the upcoming songs. |
| `/remove <position>` | Remove a song from the queue. |
| `/volume [percent]` | Show or set the volume (0 to 200). |
| `/join`, `/leave` | Join your voice channel, or leave and clear the queue. |

Anything that plays music joins your voice channel first, so you don't need `/join`. When a song starts, the bot posts a "Now playing" card in the channel where it was last used (turn this off with `ANNOUNCE_TRACKS=false`).

## Setup

1. **Create the Discord bot.** In the [Developer Portal](https://discord.com/developers/applications), create an application, open **Bot**, and copy the token. No privileged intents are needed.
2. **Invite it.** Under **OAuth2 → URL Generator**, tick the `bot` and `applications.commands` scopes and the *View Channels*, *Send Messages*, *Embed Links*, *Attach Files*, *Connect* and *Speak* permissions. Open the generated URL.
3. **Make a Navidrome user for the bot.** A normal (non-admin) user is enough. `/playlist` sees that user's playlists and public ones.
4. **Configure.** Copy `.env.example` to `.env` and fill in `DISCORD_TOKEN`, `NAVIDROME_URL`, `NAVIDROME_USER` and `NAVIDROME_PASSWORD`. Set `GUILD_ID` while testing so commands appear right away; global commands can take a while to appear the first time.
5. **Run it.**

   ```sh
   cargo run --release
   ```

   On Nix there is a flake: `nix develop` gives a shell with the toolchain and libopus, and `nix build` builds the bot.

   Without Nix, you need a Rust toolchain (1.85 or newer) and either libopus with `pkg-config`, or `cmake` so libopus can be built from source.

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `DISCORD_TOKEN` | required | Bot token. |
| `NAVIDROME_URL` | required | Server address, e.g. `https://music.example.com`. A subpath works too. |
| `NAVIDROME_USER`, `NAVIDROME_PASSWORD` | required | The account the bot logs in as. |
| `GUILD_ID` | unset | Register commands in this server only. |
| `STREAM_FORMAT` | `mp3` | What Navidrome sends: `mp3`, `opus`, or `raw` for the original files. |
| `STREAM_MAX_BITRATE` | `320` (none for `raw`) | Transcoding bitrate cap in kbps. |
| `DEFAULT_VOLUME` | `100` | Starting volume in percent. |
| `ANNOUNCE_TRACKS` | `true` | Post a card when each song starts. |
| `IDLE_LEAVE_MINUTES` | `5` | Pause when alone in voice, then leave and clear the queue after this many minutes (`0` disables). |
| `RUST_LOG` | `info,navi_rs=debug` | Log filter. |

The password is never sent to Navidrome directly; requests use the Subsonic salted-token login. Cover art is uploaded to Discord as an attachment instead of linked, because a Navidrome cover URL would contain a login token.

## Tests

```sh
cargo test                  # unit tests, offline
cargo test -- --ignored     # live tests against a Navidrome server
```

The live tests use `NAVIDROME_URL`, `NAVIDROME_USER` and `NAVIDROME_PASSWORD` when they are set, and Navidrome's public demo server otherwise. They check the library endpoints, and stream songs in mp3, opus and raw form through songbird's decoder, which is the same path audio takes to Discord.

## Layout

- `src/subsonic.rs`: the Navidrome/Subsonic API client.
- `src/player.rs`: queueing songs into songbird, per-server settings, "now playing" and error messages.
- `src/commands.rs`: the slash commands and their autocomplete.
- `src/format.rs`: text helpers for messages.
- `src/main.rs`: startup, configuration and command registration.
