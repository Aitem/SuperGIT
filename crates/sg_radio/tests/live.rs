//! Against the real mpv and yt-dlp, opt-in (network, a few seconds of a
//! YouTube mix at volume 0):
//! `cargo test -p sg_radio --test live -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use futures::channel::mpsc::TryRecvError;
use sg_radio::player::Options;
use sg_radio::{Event, Player, Tools, playlist};

const MIX: &str = "https://www.youtube.com/watch?v=vPZzYbSrgz8&list=RDvPZzYbSrgz8&start_radio=1";

#[test]
#[ignore = "needs mpv, yt-dlp and the network"]
fn a_mix_lists_and_plays() {
    let tools = Tools::locate();
    println!("{tools:?}");
    let (mpv, ytdlp) = (tools.mpv.unwrap(), tools.ytdlp.unwrap());

    let listing = playlist::expand(&ytdlp.program, MIX, playlist::TIMEOUT).unwrap();
    println!("{}: {} tracks", listing.title, listing.tracks.len());
    assert!(listing.tracks.len() > 1, "a mix lists several videos");
    assert_eq!(listing.tracks[0].id, "vPZzYbSrgz8");

    let (player, mut events) = Player::start(&Options {
        mpv: mpv.program,
        ytdlp: Some(ytdlp.program),
        volume: 0.,
    })
    .unwrap();
    player.play(&listing.tracks[0].url).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut seen = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "no sound in time: {seen:?}");
        match events.try_recv() {
            Ok(event) => {
                println!("{event:?}");
                let done = matches!(event, Event::Position(seconds) if seconds >= 1.);
                assert!(
                    !matches!(event, Event::Ended(_) | Event::Exited(_)),
                    "stopped: {event:?} after {seen:?}"
                );
                seen.push(event);
                if done {
                    break;
                }
            }
            Err(TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(20)),
            Err(TryRecvError::Closed) => panic!("mpv went away: {seen:?}"),
        }
    }
    assert!(seen.contains(&Event::Playing));
}
