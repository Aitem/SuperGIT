//! `Player` and `playlist::expand` against fake `mpv` and `yt-dlp` (shell
//! scripts that speak just enough of their protocols). Nothing plays.
#![expect(clippy::unwrap_used, reason = "tests")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{TryRecvError, UnboundedReceiver};
use sg_radio::player::Options;
use sg_radio::{End, Event, Player, playlist};

/// Answers on its stdin, which is the IPC socket (`fd://0`).
const FAKE_MPV: &str = r#"#!/bin/sh
DIR="$(dirname "$0")"
printf '%s\n' "$@" > "$DIR/args.log"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$DIR/received.log"
  case "$line" in
    *'"loadfile"'*)
      echo '{"event":"start-file","playlist_entry_id":1}' >&0
      echo '{"event":"property-change","id":1,"name":"duration","data":12.5}' >&0
      case "$line" in
        *broken*)
          echo '{"event":"log-message","prefix":"ytdl_hook","level":"error","text":"ERROR: Video unavailable"}' >&0
          echo '{"event":"end-file","reason":"error","file_error":"loading failed"}' >&0 ;;
        *)
          echo '{"event":"playback-restart"}' >&0
          echo '{"event":"property-change","id":1,"name":"time-pos","data":3.2}' >&0
          echo '{"event":"end-file","reason":"eof"}' >&0 ;;
      esac ;;
    *'"pause",true'*)
      echo '{"event":"property-change","id":1,"name":"pause","data":true}' >&0 ;;
    *'"quit"'*) exit 0 ;;
  esac
done
echo closed > "$DIR/closed.log"
"#;

const FAKE_YTDLP: &str = r#"#!/bin/sh
for link; do :; done
case "$link" in
  *fail*) echo "[youtube] fail: Downloading webpage" >&2
          echo "ERROR: [youtube] fail: Video unavailable" >&2; exit 1 ;;
  *slow*) sleep 5 ;;
  *flaky*) # Fails the first time only.
          if [ ! -e "$(dirname "$0")/tried" ]; then
            touch "$(dirname "$0")/tried"
            echo "ERROR: 'NoneType' object is not subscriptable" >&2; exit 1
          fi
          echo '{"id":"v","title":"Once more","_type":"video","webpage_url":"https://www.youtube.com/watch?v=v"}' ;;
  *) echo '{"id":"PL1","title":"Focus","_type":"playlist","entries":[{"_type":"url","ie_key":"Youtube","id":"a","url":"https://www.youtube.com/watch?v=a","title":"A","duration":61}]}' ;;
esac
"#;

/// These tests take turns. On Linux a script cannot start while any process
/// has it open for writing (ETXTBSY), and a child another test forks holds a
/// copy of every descriptor until its exec, a script being written included.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Fake {
    dir: PathBuf,
}

impl Fake {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("sg_radio_fake_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = self.dir.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Events until `stop` matches one (included), or 5 s pass.
fn events_until(rx: &mut UnboundedReceiver<Event>, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut out = Vec::new();
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(event) => {
                let done = stop(&event);
                out.push(event);
                if done {
                    return out;
                }
            }
            Err(TryRecvError::Closed) => return out,
            Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    panic!("no matching event in time; got {out:?}");
}

fn wait_for(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_player_drives_mpv_over_its_stdin_socket() {
    let _serial = serial();
    let fake = Fake::new("player");
    let mpv = fake.script("mpv", FAKE_MPV);
    let (player, mut events) = Player::start(&Options {
        mpv,
        ytdlp: Some("/opt/yt-dlp".into()),
        volume: 40.,
    })
    .unwrap();

    player.play("https://www.youtube.com/watch?v=a").unwrap();
    let played = events_until(&mut events, |e| matches!(e, Event::Ended(_)));
    assert_eq!(
        played,
        [
            Event::Loading,
            Event::Duration(12.5),
            Event::Playing,
            Event::Position(3.2),
            Event::Ended(End::Finished),
        ]
    );

    player
        .play("https://www.youtube.com/watch?v=broken")
        .unwrap();
    let failed = events_until(&mut events, |e| matches!(e, Event::Ended(_)));
    assert_eq!(
        failed[failed.len() - 2..],
        [
            Event::Error("Video unavailable".into()),
            Event::Ended(End::Failed("loading failed".into())),
        ]
    );

    player.set_paused(true).unwrap();
    assert_eq!(
        events_until(&mut events, |e| matches!(e, Event::Paused(_))),
        [Event::Paused(true)]
    );

    let args = fake.read("args.log");
    for arg in [
        "--input-ipc-client=fd://0",
        "--idle=yes",
        "--no-video",
        "--no-config",
        "--volume=40",
        "--script-opts-append=ytdl_hook-ytdl_path=/opt/yt-dlp",
    ] {
        assert!(args.lines().any(|line| line == arg), "{arg} in {args}");
    }
    let received = fake.read("received.log");
    assert!(received.contains(r#"["observe_property",1,"time-pos"]"#));
    assert!(
        received.contains(r#"["loadfile","ytdl://https://www.youtube.com/watch?v=a","replace"]"#)
    );
    assert!(received.contains(r#"["keybind","NEXT","script-message supergit-radio next"]"#));

    // Dropping the player ends mpv: it is told to quit, and the connection
    // closes.
    drop(player);
    let rest = events_until(&mut events, |e| matches!(e, Event::Exited(_)));
    assert!(matches!(rest.last(), Some(Event::Exited(_))));
}

#[test]
fn mpv_quits_when_the_connection_closes() {
    let _serial = serial();
    // Without a `quit` command: only the closed socket tells mpv.
    let fake = Fake::new("closing");
    let script = FAKE_MPV.replace(r#"*'"quit"'*) exit 0 ;;"#, "");
    let mpv = fake.script("mpv", &script);
    let (player, _events) = Player::start(&Options {
        mpv,
        ytdlp: None,
        volume: 100.,
    })
    .unwrap();
    drop(player);
    wait_for(&fake.dir.join("closed.log"));
}

#[test]
fn a_missing_mpv_is_an_error() {
    let _serial = serial();
    let started = Player::start(&Options {
        mpv: "/nonexistent/mpv".into(),
        ytdlp: None,
        volume: 50.,
    });
    assert!(started.is_err());
}

#[test]
fn yt_dlp_lists_tracks_or_says_why_not() {
    let _serial = serial();
    let fake = Fake::new("ytdlp");
    let ytdlp = fake.script("yt-dlp", FAKE_YTDLP);
    let listing = playlist::expand(
        &ytdlp,
        "https://www.youtube.com/playlist?list=PL1",
        playlist::TIMEOUT,
    )
    .unwrap();
    assert_eq!(listing.title, "Focus");
    assert_eq!(listing.tracks[0].title, "A");

    let error = playlist::expand(&ytdlp, "https://x/fail", playlist::TIMEOUT).unwrap_err();
    assert_eq!(error.to_string(), "[youtube] fail: Video unavailable");

    // A failure gets a second try.
    let listing = playlist::expand(&ytdlp, "https://x/flaky", playlist::TIMEOUT).unwrap();
    assert_eq!(listing.title, "Once more");

    let error = playlist::expand(&ytdlp, "https://x/slow", Duration::from_millis(300)).unwrap_err();
    assert!(error.to_string().contains("took longer"), "{error}");
}

#[test]
fn links_expand_side_by_side() {
    let _serial = serial();
    let fake = Fake::new("all");
    let ytdlp = fake.script("yt-dlp", FAKE_YTDLP);
    let results = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = std::sync::mpsc::channel();
    let collected = results.clone();
    playlist::expand_all(
        ytdlp,
        vec![
            (0, "https://x/a".into()),
            (1, "https://x/fail".into()),
            (2, "https://x/b".into()),
        ],
        2,
        move |ix, result| {
            collected.lock().unwrap().push((ix, result.is_ok()));
            let _ = tx.send(());
        },
    );
    for _ in 0..3 {
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }
    let mut results = results.lock().unwrap().clone();
    results.sort();
    assert_eq!(results, [(0, true), (1, false), (2, true)]);
}
