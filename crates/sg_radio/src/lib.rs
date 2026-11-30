//! SuperGIT's radio: a playlist of links (YouTube videos, playlists, mixes —
//! anything yt-dlp reads) played as audio. `yt-dlp` turns each link into
//! its tracks (`playlist`), `mpv` plays them one at a time, driven over its
//! JSON IPC (`player`). Both are external programs, found by `tools`.
//!
//! Synchronous and UI-agnostic: the app runs it off the main thread and
//! receives the player's events through a channel.
#![forbid(unsafe_code)]

pub mod player;
pub mod playlist;
pub mod tools;

pub use player::{End, Event, MediaKey, Player};
pub use playlist::{Listing, Track};
pub use tools::{Tool, Tools};

/// The links in a playlist's text: one per line, surrounding blanks
/// trimmed, empty lines skipped.
pub fn links(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// A link yt-dlp can be asked about: an http(s) URL.
pub fn is_link(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && !text.chars().any(char::is_whitespace)
}

/// `seconds` as a clock: `3:07`, `1:02:03`.
pub fn clock(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0. {
        seconds as u64
    } else {
        0
    };
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_trimmed_lines() {
        let text = "  https://www.youtube.com/watch?v=a \n\n\thttps://youtu.be/b\n   \n";
        assert_eq!(
            links(text),
            ["https://www.youtube.com/watch?v=a", "https://youtu.be/b"]
        );
        assert!(links("").is_empty());
    }

    #[test]
    fn only_http_urls_are_links() {
        assert!(is_link(
            "https://www.youtube.com/watch?v=vPZzYbSrgz8&list=RDvPZzYbSrgz8&start_radio=1"
        ));
        assert!(is_link("HTTP://example.com/a"));
        assert!(!is_link("youtube.com/watch?v=a"));
        assert!(!is_link("https://a b"));
        assert!(!is_link("ftp://example.com"));
    }

    #[test]
    fn clocks() {
        assert_eq!(clock(0.), "0:00");
        assert_eq!(clock(7.9), "0:07");
        assert_eq!(clock(187.), "3:07");
        assert_eq!(clock(3723.), "1:02:03");
        assert_eq!(clock(f64::NAN), "0:00");
        assert_eq!(clock(-5.), "0:00");
    }
}
