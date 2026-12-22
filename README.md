# navi-rs

A Discord music bot that plays music from your [Navidrome](https://www.navidrome.org/) library, with an embedded Discord Activity for live queue management and library search, plus [teal.fm](https://teal.fm/) / ATProto scrobbling. It is written in Rust with [serenity](https://github.com/serenity-rs/serenity), [poise](https://github.com/serenity-rs/poise) for slash commands, [songbird](https://github.com/serenity-rs/songbird) for voice, and [axum](https://github.com/tokio-rs/axum) for the Activity and OAuth server.

The bot talks to Navidrome through the Subsonic API, so it should also work with other Subsonic-compatible servers (Gonic, Airsonic, ...). Only Navidrome has been tested.

## Commands

| Command | What it does |
| --- | --- |
| `/play <song> [next]` | Play a song, or add it to the queue (`next: true` queues it up next). Suggests matches as you type. |
| `/album <album> [shuffle] [next]` | Queue a whole album. |
| `/artist <artist> [shuffle] [next]` | Queue every album by an artist, oldest first. |
| `/playlist <playlist> [shuffle] [next]` | Queue one of the bot user's Navidrome playlists. |
| `/random [count] [next]` | Queue random songs (25 by default). |
| `/search <query>` | List matching artists, albums and songs. |
| `/queue [page]` | Show the queue. |
| `/nowplaying` | Show the current song with its cover and progress. |
| `/move [channel]` | Move "Now playing" announcements to the current (or chosen) channel. |
| `/skip [count]`, `/pause`, `/resume` | Playback controls. |
| `/stop` | Stop and clear the queue. |
| `/shuffle` | Shuffle the upcoming songs. |
| `/clear` | Clear upcoming songs from the queue without stopping playback. |
| `/remove <position>` | Remove a song from the queue. |
| `/volume [percent]` | Show or set the volume (0 to 200). |
| `/join`, `/leave` | Join your voice channel, or leave and clear the queue. |
| `/tealfm link <handle>` | Link your Bluesky / ATProto account for `teal.fm` scrobbling. |
| `/tealfm status` | Show your `teal.fm` link and whether scrobbling is enabled. |
| `/tealfm toggle` | Pause or resume `teal.fm` scrobbling without unlinking. |
| `/tealfm unlink` | Unlink your `teal.fm` / ATProto account. |

Anything that plays music joins your voice channel first, so you don't need `/join`. When a song starts, the bot posts a "Now playing" card in the channel where it was first used until moved with `/move` (turn this off with `ANNOUNCE_TRACKS=false`).

## Discord Activity

When served behind a public HTTPS URL (such as Tailscale Funnel), the bot hosts an embedded Discord Activity at `/` (`web/dist`) with:

- Live library search with `All`, `Songs`, `Albums`, and `Artists` filters and closeness ranking
- `Queue ▲` (play next) and `Queue ▼` (add to end) buttons
- Real-time queue and playback updates over WebSocket (`/api/ws`)
- Drag-and-drop queue reordering, track removal, and a `Join Voice` button
- Compact PiP mini-player showing progress and the next track

## teal.fm Scrobbling

Users in the bot's voice channel who have linked their ATProto account (via `/tealfm link <handle>` or the Activity's teal.fm panel) automatically scrobble tracks using the `fm.teal.actor.status` and `fm.teal.feed.play` lexicons, including MusicBrainz IDs (`mbid:<uuid>`) and ISRCs from Navidrome when available.

OAuth uses `private_key_jwt` with an ES256 P-256 keypair generated and persisted in SQLite (`DATABASE_PATH`). By default, deafened listeners in voice are skipped (`SCROBBLE_SKIP_DEAFENED=true`).

## Setup

1. **Create the Discord bot.** In the [Developer Portal](https://discord.com/developers/applications), create an application, open **Bot**, and copy the token. No privileged intents are needed.
2. **Invite it.** Under **OAuth2 → URL Generator**, tick the `bot` and `applications.commands` scopes and the *View Channels*, *Send Messages*, *Embed Links*, *Attach Files*, *Connect* and *Speak* permissions. Open the generated URL.
3. **Enable the Activity & OAuth (optional).** If you want to use the Discord Activity or browser sign-in:
   - Under **OAuth2 → General**, copy the **Client Secret** into `DISCORD_OAUTH_SECRET` and add the browser OAuth **Redirect** URL: `https://your-bot-host.example.com/auth/discord/callback` (or `http://localhost:3000/auth/discord/callback` for local testing).
   - Under **Activities → Settings**, enable Activities, and under **Activities → URL Mappings**, map `/` to your public HTTPS URL (e.g. `your-bot-host.example.com`).
   - Opening the web URL outside Discord Activity shows a **Sign in with Discord** landing page; once signed in, the bot detects your current voice channel from Discord Gateway state and all `/api/*` endpoints require a valid Discord session.
4. **Make a Navidrome user for the bot.** A normal (non-admin) user is enough. `/playlist` sees that user's playlists and public ones.
5. **Configure.** Copy `.env.example` to `.env` and fill in `DISCORD_TOKEN`, `NAVIDROME_URL`, `NAVIDROME_USER` and `NAVIDROME_PASSWORD`. Set `GUILD_ID` while testing so commands appear right away; global commands can take a while to appear the first time. Set `DISCORD_OAUTH_SECRET` for the Activity and `PUBLIC_URL` for `teal.fm` ATProto OAuth.
6. **Build the Activity UI and run it.**

   ```sh
   cd web && npm install && npm run build && cd ..
   cargo run --release
   ```

   On Nix there is a flake: `nix develop` gives a shell with the Rust toolchain, `nodejs`, and `libopus`, and `nix build` builds the bot.

   Without Nix, you need a Rust toolchain (1.85 or newer), Node.js (for `web/`), and either libopus with `pkg-config`, or `cmake` so libopus can be built from source.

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
| `HTTP_BIND` | `127.0.0.1:3000` | Bind address for the Activity HTTP/WebSocket and ATProto OAuth server. |
| `DISCORD_OAUTH_SECRET` | unset | Discord OAuth2 client secret, required for authenticating users in the Activity and browser sign-in. |
| `PUBLIC_URL` | unset | Public HTTPS base URL used for Discord browser OAuth callback and ATProto/teal.fm OAuth client metadata/callback. |
| `DATABASE_PATH` | `navi-bot.db` | SQLite database path for ATProto OAuth keys, sessions, and `teal.fm` user links. |
| `SCROBBLE_SKIP_DEAFENED` | `true` | Skip deafened voice-channel listeners when scrobbling to `teal.fm`. |
| `RUST_LOG` | `info,navi_rs=debug` | Log filter. |

The password is never sent to Navidrome directly; requests use the Subsonic salted-token login. Cover art is uploaded to Discord as an attachment instead of linked, because a Navidrome cover URL would contain a login token.

## Tests

```sh
cargo test                  # unit tests, offline
cargo test -- --ignored     # live tests against a Navidrome server
```

The live tests use `NAVIDROME_URL`, `NAVIDROME_USER` and `NAVIDROME_PASSWORD` when they are set, and Navidrome's public demo server otherwise. They check the library endpoints, and stream songs in mp3, opus and raw form through songbird's decoder, which is the same path audio takes to Discord.

## Layout

- `src/config.rs`: environment configuration loading (`Config::from_env`).
- `src/subsonic.rs`: the Navidrome/Subsonic API client.
- `src/player.rs`: queueing songs into songbird, per-server settings, "now playing" and error messages.
- `src/commands.rs`: the slash commands and their autocomplete.
- `src/db.rs`: SQLite storage (`navi-bot.db`) for ATProto OAuth keys, sessions, and `teal.fm` links.
- `src/teal.rs`: ATProto OAuth and `teal.fm` (`fm.teal.actor.status` / `fm.teal.feed.play`) scrobbling client.
- `src/web.rs`: `axum` HTTP/WebSocket server for the Activity API, OAuth endpoints, and `web/dist`.
- `src/format.rs`: text helpers for messages.
- `src/main.rs`: startup, configuration, HTTP server launch, and command registration.
- `web/`: Vite + `@discord/embedded-app-sdk` frontend for the Discord Activity.
