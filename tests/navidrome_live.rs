//! Tests against a real Navidrome server. Ignored by default:
//!
//!     cargo test -- --ignored
//!
//! They use NAVIDROME_URL / NAVIDROME_USER / NAVIDROME_PASSWORD when set, and
//! otherwise Navidrome's public demo server (demo / demo).

use navi_rs::subsonic::{StreamOptions, Subsonic};
use songbird::input::{HttpRequest, Input, LiveInput, codecs};

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.into())
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(navi_rs::user_agent())
        .build()
        .unwrap()
}

fn client(format: &str) -> Subsonic {
    Subsonic::new(
        http(),
        &env_or("NAVIDROME_URL", "https://demo.navidrome.org"),
        env_or("NAVIDROME_USER", "demo"),
        env_or("NAVIDROME_PASSWORD", "demo"),
        StreamOptions {
            format: Some(format.into()),
            max_bitrate: (format != "raw").then_some(192),
        },
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "talks to a live Navidrome server"]
async fn library_endpoints_work() {
    let nd = client("mp3");
    nd.ping().await.expect("ping");

    let random = nd.random_songs(3).await.expect("random songs");
    assert!(!random.is_empty(), "library has songs");

    let artist_name = random[0].artist.clone().expect("song has an artist");
    let found = nd.search(&artist_name, 5, 5, 5).await.expect("search");
    assert!(!found.song.is_empty(), "songs for {artist_name}");
    assert!(!found.album.is_empty(), "albums for {artist_name}");
    assert!(!found.artist.is_empty(), "artists for {artist_name}");

    let song = nd.song(&found.song[0].id).await.expect("getSong");
    assert_eq!(song.id, found.song[0].id);

    let album = nd.album(&found.album[0].id).await.expect("getAlbum");
    assert!(!album.song.is_empty(), "album has songs");

    // Every artist the search finds has songs, including ones who only
    // appear as track artists and so have no albums of their own.
    for artist in &found.artist {
        let (artist, songs) = nd.artist_songs(&artist.id).await.expect("artist songs");
        assert!(!songs.is_empty(), "{} has songs", artist.name);
        assert!(
            songs
                .iter()
                .all(|s| s.is_by(&artist.id) || s.album_id.is_some())
        );
    }

    nd.playlists().await.expect("getPlaylists");

    let cover = album.cover_art.as_deref().expect("album has cover art id");
    let (bytes, ext) = nd.cover_art(cover, 300).await.expect("cover art");
    assert!(bytes.len() > 100, "cover has data ({ext})");
}

#[tokio::test]
#[ignore = "talks to a live Navidrome server"]
async fn wrong_password_is_reported() {
    let nd = Subsonic::new(
        http(),
        &env_or("NAVIDROME_URL", "https://demo.navidrome.org"),
        "demo",
        "definitely-not-the-password",
        StreamOptions::default(),
    )
    .unwrap();
    let err = nd.ping().await.unwrap_err();
    let api = err
        .downcast_ref::<navi_rs::subsonic::ApiError>()
        .expect("API error");
    assert_eq!(api.code, 40, "{err:#}");
}

/// Streams a song the way the bot does and decodes audio through songbird's
/// own codec registry, which is what would be sent to Discord.
async fn decodes(format: &str) {
    let nd = client(format);
    let song = nd.random_songs(1).await.unwrap().remove(0);
    let input: Input = HttpRequest::new(http(), nd.stream_url(&song.id).to_string()).into();
    let input = input
        .make_playable_async(codecs::get_codec_registry(), codecs::get_probe())
        .await
        .unwrap_or_else(|e| panic!("making {format} stream of {} playable: {e}", song.id));
    let Input::Live(LiveInput::Parsed(mut parsed), _) = input else {
        panic!("stream wasn't parsed");
    };
    let mut frames = 0;
    while frames < 48_000 {
        let packet = parsed.format.next_packet().expect("packet");
        if packet.track_id() != parsed.track_id {
            continue;
        }
        frames += parsed.decoder.decode(&packet).expect("decode").frames();
    }
    eprintln!(
        "{format}: decoded {frames} frames of {} — {:?}",
        song.title, song.artist
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "talks to a live Navidrome server"]
async fn mp3_stream_decodes() {
    decodes("mp3").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "talks to a live Navidrome server"]
async fn opus_stream_decodes() {
    decodes("opus").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "talks to a live Navidrome server"]
async fn raw_stream_decodes() {
    decodes("raw").await;
}
