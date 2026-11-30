//! A link's tracks, read by `yt-dlp --flat-playlist --dump-single-json`: a
//! playlist or a mix (`watch?v=…&list=RD…`) lists its videos without
//! opening each one; a single video is one track.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A link's tracks stop here: a huge playlist would take minutes to list.
pub const MAX_TRACKS: usize = 300;

/// How long yt-dlp may take for one link.
pub const TIMEOUT: Duration = Duration::from_secs(90);

/// One video to play.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// The site's id for it (YouTube's video id).
    pub id: String,
    /// What mpv opens (through yt-dlp).
    pub url: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Seconds, when the listing says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
}

/// What a link holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Listing {
    /// The playlist's title (a mix's "Mix - …"), or the single video's.
    pub title: String,
    pub tracks: Vec<Track>,
}

/// Lists `link`'s tracks with `ytdlp`, giving up after `timeout`. YouTube
/// now and then answers in a shape yt-dlp trips over (`'NoneType' object
/// is not subscriptable`): a failure gets one more try, a timeout not.
/// Blocks.
pub fn expand(ytdlp: &Path, link: &str, timeout: Duration) -> Result<Listing> {
    match expand_once(ytdlp, link, timeout) {
        Err(error) if !error.is::<TimedOut>() => {
            std::thread::sleep(Duration::from_secs(1));
            expand_once(ytdlp, link, timeout)
        }
        done => done,
    }
}

/// yt-dlp did not answer in time.
#[derive(Debug)]
struct TimedOut(Duration);

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "yt-dlp took longer than {} s", self.0.as_secs())
    }
}

impl std::error::Error for TimedOut {}

fn expand_once(ytdlp: &Path, link: &str, timeout: Duration) -> Result<Listing> {
    let mut child = Command::new(ytdlp)
        .args([
            "--flat-playlist",
            "--dump-single-json",
            "--no-warnings",
            "--no-progress",
            "--playlist-end",
            &MAX_TRACKS.to_string(),
            "--",
            link,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot start `{}`", ytdlp.display()))?;
    let mut stdout = child.stdout.take().context("no stdout")?;
    let mut stderr = child.stderr.take().context("no stderr")?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("radio-yt-dlp".into())
        .spawn(move || {
            let mut out = String::new();
            let read = stdout.read_to_string(&mut out).map(|_| out);
            let _ = tx.send(read);
        })?;
    let errors = std::thread::Builder::new()
        .name("radio-yt-dlp-err".into())
        .spawn(move || {
            let mut err = String::new();
            let _ = stderr.read_to_string(&mut err);
            err
        })?;
    let out = match rx.recv_timeout(timeout) {
        Ok(out) => out,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(TimedOut(timeout).into());
        }
    };
    let status = child.wait()?;
    let err = errors.join().unwrap_or_default();
    let out = out?;
    if !status.success() || out.trim().is_empty() {
        bail!(
            "{}",
            error_line(&err).unwrap_or_else(|| format!("yt-dlp failed ({status})"))
        );
    }
    parse(&out)
}

/// Expands `links` (each with the caller's index) on up to `workers`
/// threads of their own, calling `done` as each one finishes. Returns at
/// once.
pub fn expand_all(
    ytdlp: PathBuf,
    links: Vec<(usize, String)>,
    workers: usize,
    done: impl Fn(usize, Result<Listing>) + Send + Sync + 'static,
) {
    let count = workers.clamp(1, links.len().max(1));
    let queue = Arc::new(Mutex::new(links.into_iter()));
    let done = Arc::new(done);
    let ytdlp = Arc::new(ytdlp);
    for _ in 0..count {
        let (jobs, report, program) = (queue.clone(), done.clone(), ytdlp.clone());
        let spawned = std::thread::Builder::new()
            .name("radio-playlist".into())
            .spawn(move || {
                loop {
                    let next = jobs.lock().unwrap_or_else(|e| e.into_inner()).next();
                    let Some((ix, link)) = next else { break };
                    report(ix, expand(&program, &link, TIMEOUT));
                }
            });
        if let Err(error) = spawned {
            // No thread: report what is left as failed rather than never.
            let left: Vec<_> = queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .by_ref()
                .collect();
            for (ix, _) in left {
                done(ix, Err(anyhow::anyhow!("cannot start a thread: {error}")));
            }
            break;
        }
    }
}

/// yt-dlp's reason, from its stderr: the last `ERROR:` line, without the
/// prefix.
fn error_line(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("ERROR:"))
        .map(|line| line.trim().to_string())
        .or_else(|| {
            stderr
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_string)
        })
}

/// yt-dlp's JSON for a link.
pub fn parse(json: &str) -> Result<Listing> {
    let value: Value = serde_json::from_str(json).context("yt-dlp's answer is not JSON")?;
    listing(&value)
}

fn listing(value: &Value) -> Result<Listing> {
    let (title, tracks) = match value.get("entries").and_then(Value::as_array) {
        Some(entries) => {
            let tracks: Vec<Track> = entries.iter().filter_map(track).take(MAX_TRACKS).collect();
            let title = text(value, "title").unwrap_or_else(|| "Playlist".to_string());
            (title, tracks)
        }
        None => {
            let track = track(value).context("yt-dlp found no video at this link")?;
            (track.title.clone(), vec![track])
        }
    };
    if tracks.is_empty() {
        bail!("No playable videos at this link");
    }
    Ok(Listing { title, tracks })
}

/// A video in yt-dlp's JSON (a flat playlist's entry or a single video's
/// full info). Not videos: nested playlists (a channel's tabs) and the
/// placeholders of private or deleted videos.
fn track(value: &Value) -> Option<Track> {
    let id = text(value, "id")?;
    if value.get("_type").and_then(Value::as_str) == Some("playlist")
        || value
            .get("ie_key")
            .and_then(Value::as_str)
            .is_some_and(|key| key.ends_with("Tab"))
    {
        return None;
    }
    let title = text(value, "title").unwrap_or_else(|| id.clone());
    if matches!(title.as_str(), "[Private video]" | "[Deleted video]") {
        return None;
    }
    let youtube = value
        .get("ie_key")
        .or_else(|| value.get("extractor_key"))
        .and_then(Value::as_str)
        == Some("Youtube");
    let url = ["webpage_url", "url", "original_url"]
        .into_iter()
        .filter_map(|key| text(value, key))
        .find(|url| url.starts_with("http"))
        .or_else(|| youtube.then(|| format!("https://www.youtube.com/watch?v={id}")))?;
    Some(Track {
        id,
        url,
        title,
        channel: text(value, "channel").or_else(|| text(value, "uploader")),
        duration: value
            .get("duration")
            .and_then(Value::as_f64)
            .filter(|seconds| seconds.is_finite() && *seconds > 0.),
    })
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `yt-dlp --flat-playlist -J` for a mix, cut down.
    const MIX: &str = r#"{
        "id": "RDvPZzYbSrgz8", "title": "Mix - Song", "_type": "playlist",
        "webpage_url": "https://www.youtube.com/watch?v=vPZzYbSrgz8&list=RDvPZzYbSrgz8",
        "entries": [
            {"_type": "url", "ie_key": "Youtube", "id": "vPZzYbSrgz8",
             "url": "https://www.youtube.com/watch?v=vPZzYbSrgz8",
             "title": "Песня", "duration": 245.0, "channel": "Артист"},
            {"_type": "url", "ie_key": "Youtube", "id": "abc", "url": "abc",
             "title": "Second", "duration": null, "uploader": "Someone"},
            {"_type": "url", "ie_key": "Youtube", "id": "gone",
             "url": "https://www.youtube.com/watch?v=gone", "title": "[Private video]"},
            null
        ]
    }"#;

    #[test]
    fn a_mix_lists_its_videos() {
        let listing = parse(MIX).unwrap();
        assert_eq!(listing.title, "Mix - Song");
        assert_eq!(listing.tracks.len(), 2);
        let first = &listing.tracks[0];
        assert_eq!(first.id, "vPZzYbSrgz8");
        assert_eq!(first.title, "Песня");
        assert_eq!(first.channel.as_deref(), Some("Артист"));
        assert_eq!(first.duration, Some(245.0));
        // No URL of its own: a YouTube id makes one.
        let second = &listing.tracks[1];
        assert_eq!(second.url, "https://www.youtube.com/watch?v=abc");
        assert_eq!(second.channel.as_deref(), Some("Someone"));
        assert_eq!(second.duration, None);
    }

    #[test]
    fn a_single_video_is_one_track() {
        let json = r#"{"id": "x1", "title": "Live set", "_type": "video",
            "webpage_url": "https://www.youtube.com/watch?v=x1",
            "extractor_key": "Youtube", "channel": "DJ", "duration": 3600}"#;
        let listing = parse(json).unwrap();
        assert_eq!(listing.title, "Live set");
        assert_eq!(listing.tracks.len(), 1);
        assert_eq!(listing.tracks[0].duration, Some(3600.0));
    }

    #[test]
    fn channels_tabs_and_empty_playlists_are_not_tracks() {
        let json = r#"{"id": "UC1", "title": "Channel", "_type": "playlist", "entries": [
            {"_type": "url", "ie_key": "YoutubeTab", "id": "UC1-videos",
             "url": "https://www.youtube.com/channel/UC1/videos", "title": "Videos"}]}"#;
        assert!(parse(json).is_err());
        assert!(parse("not json").is_err());
        assert!(parse(r#"{"title": "no id"}"#).is_err());
    }

    #[test]
    fn errors_come_from_the_last_error_line() {
        let stderr = "[youtube] Extracting URL\nERROR: [youtube] x: Video unavailable\n";
        assert_eq!(
            error_line(stderr).as_deref(),
            Some("[youtube] x: Video unavailable")
        );
        assert_eq!(error_line("boom\n\n").as_deref(), Some("boom"));
        assert_eq!(error_line(""), None);
    }

    #[test]
    fn tracks_survive_a_round_trip() {
        let listing = parse(MIX).unwrap();
        let json = serde_json::to_string(&listing).unwrap();
        assert_eq!(serde_json::from_str::<Listing>(&json).unwrap(), listing);
    }
}
