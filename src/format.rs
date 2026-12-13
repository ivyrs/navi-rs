//! Text helpers for Discord messages.

use crate::subsonic::Song;

/// Prefix marking an autocomplete value as an exact Navidrome id rather than
/// free text the user typed.
pub const ID_PREFIX: &str = "id:";

/// The autocomplete value for an item id.
pub fn choice_value(id: &str) -> String {
    format!("{ID_PREFIX}{id}")
}

/// The id inside an autocomplete value, or `None` for free text.
pub fn parse_choice(value: &str) -> Option<&str> {
    value
        .trim()
        .strip_prefix(ID_PREFIX)
        .filter(|id| !id.is_empty())
}

/// `m:ss`, or `h:mm:ss` for an hour or more.
pub fn duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Shortens to at most `max` characters, ending in `…` when cut.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Escapes Discord markdown so titles like `*NSYNC` render literally.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Plain `Title — Artist`, for autocomplete choices.
pub fn song_label(song: &Song) -> String {
    match &song.artist {
        Some(artist) => format!("{} — {artist}", song.title),
        None => song.title.clone(),
    }
}

/// Markdown `**Title** — Artist`, shortened for list lines.
pub fn song_line(song: &Song) -> String {
    let title = escape(&truncate(&song.title, 60));
    match &song.artist {
        Some(artist) => format!("**{title}** — {}", escape(&truncate(artist, 40))),
        None => format!("**{title}**"),
    }
}

/// A text progress bar such as `━━━━●─────`.
pub fn progress_bar(position: u64, total: u64, width: usize) -> String {
    let filled = if total == 0 {
        0
    } else {
        ((position.min(total) as f64 / total as f64) * width as f64).round() as usize
    };
    let filled = filled.min(width.saturating_sub(1));
    format!("{}●{}", "━".repeat(filled), "─".repeat(width - filled - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_round_trip() {
        assert_eq!(parse_choice(&choice_value("abc123")), Some("abc123"));
        assert_eq!(parse_choice("daft punk"), None);
        assert_eq!(parse_choice("id:"), None);
    }

    #[test]
    fn durations() {
        assert_eq!(duration(0), "0:00");
        assert_eq!(duration(65), "1:05");
        assert_eq!(duration(3600), "1:00:00");
        assert_eq!(duration(3725), "1:02:05");
    }

    #[test]
    fn truncation_counts_chars() {
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("ééééé", 3).chars().count(), 3);
    }

    #[test]
    fn escapes_markdown() {
        assert_eq!(escape("*NSYNC_live`"), r"\*NSYNC\_live\`");
    }

    #[test]
    fn progress_bar_stays_in_width() {
        for (pos, total) in [(0, 100), (50, 100), (100, 100), (500, 100), (10, 0)] {
            assert_eq!(
                progress_bar(pos, total, 12).chars().count(),
                12,
                "{pos}/{total}"
            );
        }
        assert!(progress_bar(0, 100, 10).starts_with('●'));
        assert!(progress_bar(100, 100, 10).ends_with('●'));
    }
}
