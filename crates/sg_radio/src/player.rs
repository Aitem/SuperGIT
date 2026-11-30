//! `mpv` as the radio's player: one process, audio only, idle between
//! tracks, driven over its JSON IPC. The connection is a socket pair whose
//! other end is mpv's stdin (`--input-ipc-client=fd://0`): no socket file,
//! and mpv quits when the connection closes — when the player is dropped,
//! or SuperGIT exits or crashes.
//!
//! mpv opens each track through its yt-dlp hook (`ytdl://<url>`). It keeps
//! no playlist of its own: the caller plays one track at a time and picks
//! the next one when this one ends. On macOS mpv answers the media keys;
//! play/pause act on it directly (the `Paused` event follows), next and
//! previous come back as `Event::Key`.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};

/// What the player reports.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// mpv started opening a track (yt-dlp resolves its stream first).
    Loading,
    /// Audio is coming: the track opened, or a seek landed.
    Playing,
    Paused(bool),
    /// Waiting for the network in the middle of a track.
    Buffering(bool),
    /// The position in the track, in seconds: at most one a second.
    Position(f64),
    /// The track's length, in seconds, once mpv knows it.
    Duration(f64),
    Ended(End),
    Key(MediaKey),
    /// An error mpv logged: yt-dlp's reason when a track does not open.
    Error(String),
    /// mpv is gone; its last words, if it said any.
    Exited(Option<String>),
}

/// Why a track stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// It played to the end.
    Finished,
    /// Another track replaced it, or playback stopped.
    Stopped,
    /// It could not be opened or played; mpv's reason.
    Failed(String),
}

/// A media key mpv received (macOS) that is the caller's to act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKey {
    Next,
    Previous,
}

pub struct Options {
    pub mpv: PathBuf,
    /// yt-dlp for mpv's hook; none: the hook looks on PATH.
    pub ytdlp: Option<PathBuf>,
    /// The starting volume, 0–100.
    pub volume: f64,
}

/// A running mpv. Dropping it quits mpv.
pub struct Player {
    socket: Mutex<UnixStream>,
    child: Mutex<Option<Child>>,
    next_request: AtomicU64,
}

/// The `script-message` the media keys send (mpv's `client-message`).
const KEY_MESSAGE: &str = "supergit-radio";

impl Player {
    /// Starts mpv, idle; events arrive on the receiver until it exits.
    pub fn start(options: &Options) -> Result<(Self, UnboundedReceiver<Event>)> {
        let (ours, theirs) = UnixStream::pair().context("cannot open a socket pair")?;
        let mut args = vec![
            "--idle=yes".to_string(),
            "--no-video".to_string(),
            "--force-window=no".to_string(),
            // Not the user's mpv.conf, input.conf or scripts: they may turn
            // video on or rebind keys. The yt-dlp hook is built in.
            "--no-config".to_string(),
            "--input-terminal=no".to_string(),
            "--really-quiet".to_string(),
            "--input-ipc-client=fd://0".to_string(),
            "--ytdl-format=bestaudio/best".to_string(),
            format!("--volume={}", options.volume.clamp(0., 100.).round()),
        ];
        if let Some(ytdlp) = &options.ytdlp {
            args.push(format!(
                "--script-opts-append=ytdl_hook-ytdl_path={}",
                ytdlp.display()
            ));
        }
        let mut child = {
            let mut command = Command::new(&options.mpv);
            command
                .args(&args)
                .stdin(Stdio::from(OwnedFd::from(theirs)))
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            // `command` (and with it our copy of mpv's end) goes here, so
            // the reader sees the connection close when mpv exits.
            command
                .spawn()
                .with_context(|| format!("cannot start `{}`", options.mpv.display()))?
        };
        let last_words = Arc::new(Mutex::new(None));
        if let Some(stderr) = child.stderr.take() {
            let last_words = last_words.clone();
            std::thread::Builder::new()
                .name("radio-mpv-err".into())
                .spawn(move || keep_last_line(stderr, &last_words))?;
        }
        let (events, rx) = unbounded();
        let reader = ours.try_clone().context("cannot share the socket")?;
        std::thread::Builder::new()
            .name("radio-mpv".into())
            .spawn(move || read_events(reader, &events, &last_words))?;
        let player = Self {
            socket: Mutex::new(ours),
            child: Mutex::new(Some(child)),
            next_request: AtomicU64::new(1),
        };
        for name in OBSERVED {
            player.command(json!(["observe_property", 1, name]))?;
        }
        player.command(json!(["request_log_messages", "error"]))?;
        // Older mpv lacks `keybind`: an error answer, ignored.
        for (key, message) in [("NEXT", "next"), ("PREV", "previous")] {
            player.command(json!([
                "keybind",
                key,
                format!("script-message {KEY_MESSAGE} {message}")
            ]))?;
        }
        Ok((player, rx))
    }

    /// Plays `url` from its start (unpausing), replacing the current track.
    pub fn play(&self, url: &str) -> Result<()> {
        let target = if url.starts_with("http://") || url.starts_with("https://") {
            format!("ytdl://{url}")
        } else {
            url.to_string()
        };
        self.command(json!(["set_property", "pause", false]))?;
        self.command(json!(["loadfile", target, "replace"]))
    }

    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.command(json!(["set_property", "pause", paused]))
    }

    /// Jumps to `seconds` into the track.
    pub fn seek(&self, seconds: f64) -> Result<()> {
        self.command(json!(["seek", seconds.max(0.), "absolute"]))
    }

    /// 0–100.
    pub fn set_volume(&self, volume: f64) -> Result<()> {
        self.command(json!(["set_property", "volume", volume.clamp(0., 100.)]))
    }

    /// Stops the track; mpv stays, idle.
    pub fn stop(&self) -> Result<()> {
        self.command(json!(["stop"]))
    }

    fn command(&self, command: Value) -> Result<()> {
        let id = self.next_request.fetch_add(1, Ordering::Relaxed);
        let mut line = json!({ "command": command, "request_id": id }).to_string();
        line.push('\n');
        let mut socket = self.socket.lock().unwrap_or_else(|e| e.into_inner());
        socket
            .write_all(line.as_bytes())
            .context("mpv is not running")
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.command(json!(["quit"]));
        let _ = self
            .socket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shutdown(Shutdown::Both);
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut child) = child {
            // mpv quits on its own once the connection closes; reap it, or
            // end it if it hangs.
            let _ = std::thread::Builder::new()
                .name("radio-mpv-reap".into())
                .spawn(move || {
                    for _ in 0..40 {
                        if !matches!(child.try_wait(), Ok(None)) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                });
        }
    }
}

/// The properties the player follows.
const OBSERVED: [&str; 4] = ["pause", "time-pos", "duration", "paused-for-cache"];

fn read_events(
    socket: UnixStream,
    events: &UnboundedSender<Event>,
    last_words: &Mutex<Option<String>>,
) {
    let mut decoder = Decoder::default();
    for line in BufReader::new(socket).lines() {
        let Ok(line) = line else { break };
        if let Some(event) = decoder.decode(&line)
            && events.unbounded_send(event).is_err()
        {
            return;
        }
    }
    // Let stderr's last line arrive.
    std::thread::sleep(Duration::from_millis(100));
    let words = last_words.lock().unwrap_or_else(|e| e.into_inner()).take();
    let _ = events.unbounded_send(Event::Exited(words));
}

fn keep_last_line(stderr: impl std::io::Read, last: &Mutex<Option<String>>) {
    let mut reader = BufReader::new(stderr);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.by_ref().take(64 * 1024).read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = line.trim();
                if !text.is_empty() {
                    *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.to_string());
                }
            }
        }
    }
}

/// mpv's JSON lines → events.
#[derive(Default)]
pub struct Decoder {
    /// The whole second last reported: positions come once a second.
    second: Option<i64>,
}

impl Decoder {
    pub fn decode(&mut self, line: &str) -> Option<Event> {
        let value: Value = serde_json::from_str(line).ok()?;
        match value.get("event").and_then(Value::as_str)? {
            "property-change" => {
                let data = value.get("data");
                match value.get("name").and_then(Value::as_str)? {
                    "pause" => Some(Event::Paused(data?.as_bool()?)),
                    "paused-for-cache" => Some(Event::Buffering(data?.as_bool()?)),
                    "time-pos" => {
                        let seconds = data?.as_f64()?;
                        let second = seconds.floor() as i64;
                        if self.second == Some(second) {
                            return None;
                        }
                        self.second = Some(second);
                        Some(Event::Position(seconds))
                    }
                    "duration" => Some(Event::Duration(data?.as_f64()?)),
                    _ => None,
                }
            }
            "start-file" => {
                self.second = None;
                Some(Event::Loading)
            }
            "playback-restart" => Some(Event::Playing),
            "end-file" => Some(Event::Ended(
                match value.get("reason").and_then(Value::as_str) {
                    Some("eof") => End::Finished,
                    Some("error") => End::Failed(
                        value
                            .get("file_error")
                            .and_then(Value::as_str)
                            .unwrap_or("it could not be played")
                            .to_string(),
                    ),
                    _ => End::Stopped,
                },
            )),
            "client-message" => {
                let args = value.get("args")?.as_array()?;
                if args.first()?.as_str()? != KEY_MESSAGE {
                    return None;
                }
                match args.get(1)?.as_str()? {
                    "next" => Some(Event::Key(MediaKey::Next)),
                    "previous" => Some(Event::Key(MediaKey::Previous)),
                    _ => None,
                }
            }
            "log-message" => {
                if value.get("level").and_then(Value::as_str) != Some("error") {
                    return None;
                }
                let text = value.get("text").and_then(Value::as_str)?.trim();
                let text = text.strip_prefix("ERROR:").unwrap_or(text).trim();
                (!text.is_empty()).then(|| Event::Error(text.to_string()))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_all(lines: &[&str]) -> Vec<Event> {
        let mut decoder = Decoder::default();
        lines
            .iter()
            .filter_map(|line| decoder.decode(line))
            .collect()
    }

    #[test]
    fn decodes_a_track_from_start_to_end() {
        let events = decode_all(&[
            r#"{"request_id":1,"error":"success"}"#,
            r#"{"event":"start-file","playlist_entry_id":1}"#,
            r#"{"event":"property-change","id":1,"name":"pause","data":false}"#,
            r#"{"event":"property-change","id":1,"name":"duration","data":245.3}"#,
            r#"{"event":"file-loaded"}"#,
            r#"{"event":"playback-restart"}"#,
            r#"{"event":"property-change","id":1,"name":"time-pos","data":0.02}"#,
            r#"{"event":"property-change","id":1,"name":"time-pos","data":0.5}"#,
            r#"{"event":"property-change","id":1,"name":"time-pos","data":1.01}"#,
            r#"{"event":"property-change","id":1,"name":"time-pos","data":null}"#,
            r#"{"event":"property-change","id":1,"name":"paused-for-cache","data":true}"#,
            r#"{"event":"end-file","reason":"eof","playlist_entry_id":1}"#,
            r#"{"event":"idle"}"#,
        ]);
        assert_eq!(
            events,
            [
                Event::Loading,
                Event::Paused(false),
                Event::Duration(245.3),
                Event::Playing,
                Event::Position(0.02),
                Event::Position(1.01),
                Event::Buffering(true),
                Event::Ended(End::Finished),
            ]
        );
    }

    #[test]
    fn a_new_track_reports_its_first_second_again() {
        let events = decode_all(&[
            r#"{"event":"property-change","name":"time-pos","data":0.4}"#,
            r#"{"event":"end-file","reason":"stop"}"#,
            r#"{"event":"start-file"}"#,
            r#"{"event":"property-change","name":"time-pos","data":0.1}"#,
        ]);
        assert_eq!(
            events,
            [
                Event::Position(0.4),
                Event::Ended(End::Stopped),
                Event::Loading,
                Event::Position(0.1),
            ]
        );
    }

    #[test]
    fn failures_keys_and_errors() {
        let events = decode_all(&[
            r#"{"event":"log-message","prefix":"ytdl_hook","level":"error","text":"ERROR: [youtube] x: Video unavailable\n"}"#,
            r#"{"event":"log-message","prefix":"cplayer","level":"warn","text":"ignored"}"#,
            r#"{"event":"end-file","reason":"error","file_error":"loading failed"}"#,
            r#"{"event":"client-message","args":["supergit-radio","next"]}"#,
            r#"{"event":"client-message","args":["supergit-radio","previous"]}"#,
            r#"{"event":"client-message","args":["someone-else","next"]}"#,
            r#"not json"#,
        ]);
        assert_eq!(
            events,
            [
                Event::Error("[youtube] x: Video unavailable".into()),
                Event::Ended(End::Failed("loading failed".into())),
                Event::Key(MediaKey::Next),
                Event::Key(MediaKey::Previous),
            ]
        );
    }
}
