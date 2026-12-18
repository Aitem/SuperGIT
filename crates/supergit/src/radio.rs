//! The radio: the links of Settings ▸ Radio (YouTube videos, playlists,
//! mixes), their tracks listed by yt-dlp and played by mpv (`sg_radio`).
//! One for the app: it keeps playing whatever project or worktree is on
//! screen. The right rail's square opens its player (`app/radio.rs`).
//!
//! The player on screen reads the listings saved before (`radio.json`:
//! the tracks and the one played last, so it names what Play plays); the
//! rest waits until the radio is wanted (Play, the playlist): then it looks
//! for mpv and yt-dlp and lists the links it has none for (saved ones again
//! after a week). mpv starts with the first track.
//! A track that ends moves on to the next one, the last back to the first;
//! one that fails is skipped (and again on later passes), until several fail
//! in a row.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt as _;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use sg_radio::player::Options;
use sg_radio::{End, Event, Listing, MediaKey, Player, Tools, Track};

/// The volume until the user picks one.
pub const DEFAULT_VOLUME: f64 = 70.;
/// Saved listings older than this are listed again (in the background).
const STALE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Failed tracks in a row that stop the radio (yt-dlp broken, offline).
const FAILURES_TO_STOP: usize = 3;
/// Previous restarts the track once it has played this long (seconds).
const RESTART_AFTER: f64 = 3.;
/// yt-dlp processes listing links at once.
const LISTING_WORKERS: usize = 4;

/// What the radio is doing, as the rail and the panel show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Off,
    /// Starting mpv or opening a track.
    Loading,
    Playing,
    Paused,
    /// Waiting for the network mid-track.
    Buffering,
    /// Stopped by an error (`Radio::error`).
    Failed,
}

/// A link of the playlist and what it holds.
pub struct Source {
    pub link: String,
    pub listing: Option<Listing>,
    /// yt-dlp is listing it (`listing` may be the previous one).
    pub loading: bool,
    pub error: Option<String>,
}

impl Source {
    fn new(link: String) -> Self {
        let error = (!sg_radio::is_link(&link)).then(|| "Not a link (http or https)".to_string());
        Self {
            link,
            listing: None,
            loading: false,
            error,
        }
    }
}

/// The track on (or last on) the radio.
#[derive(Clone, Debug, PartialEq)]
pub struct Now {
    /// The link it came from.
    pub link: String,
    pub track: Track,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Stopped,
    /// mpv is starting or opening `now`.
    Loading,
    Playing,
}

pub struct Radio {
    links: Vec<String>,
    sources: Vec<Source>,
    /// Asked for (Play, the playlist): look for the tools, list the links.
    active: bool,
    /// mpv and yt-dlp, once looked for.
    tools: Option<Tools>,
    looking: bool,
    /// `radio.json`, once read.
    saved: Option<Saved>,
    reading: bool,
    player: Option<Player>,
    starting: bool,
    /// Events of an older player are ignored.
    generation: u64,
    events: Option<Task<()>>,
    now: Option<Now>,
    phase: Phase,
    paused: bool,
    buffering: bool,
    /// Seconds into `now`.
    position: f64,
    duration: Option<f64>,
    volume: f64,
    /// Why the radio stopped.
    error: Option<String>,
    /// Tracks (by URL) that did not play this session, and why.
    failures: HashMap<String, String>,
    failed_in_a_row: usize,
    /// mpv's last error since the track started: yt-dlp's reason.
    last_log: Option<String>,
    /// Play as soon as the tools are known and a track is listed.
    play_when_ready: bool,
    /// Changes but the clock's (the settings window follows those).
    revision: u64,
}

impl Radio {
    pub fn new(links: Vec<String>, volume: f64) -> Self {
        let sources = links.iter().cloned().map(Source::new).collect();
        Self {
            links,
            sources,
            active: false,
            tools: None,
            looking: false,
            saved: None,
            reading: false,
            player: None,
            starting: false,
            generation: 0,
            events: None,
            now: None,
            phase: Phase::Stopped,
            paused: false,
            buffering: false,
            position: 0.,
            duration: None,
            volume: volume.clamp(0., 100.),
            error: None,
            failures: HashMap::new(),
            failed_in_a_row: 0,
            last_log: None,
            play_when_ready: false,
            revision: 0,
        }
    }

    // ---- reading ------------------------------------------------------------

    pub fn status(&self) -> Status {
        match self.phase {
            // Play waits for the tools or for a listing.
            Phase::Stopped if self.play_when_ready => Status::Loading,
            Phase::Stopped if self.error.is_some() => Status::Failed,
            Phase::Stopped => Status::Off,
            Phase::Loading => Status::Loading,
            Phase::Playing if self.paused => Status::Paused,
            Phase::Playing if self.buffering => Status::Buffering,
            Phase::Playing => Status::Playing,
        }
    }

    pub fn now(&self) -> Option<&Now> {
        self.now.as_ref()
    }

    pub fn sources(&self) -> &[Source] {
        &self.sources
    }

    pub fn links(&self) -> &[String] {
        &self.links
    }

    pub fn tools(&self) -> Option<&Tools> {
        self.tools.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Why `track` did not play this session.
    pub fn failure(&self, track: &Track) -> Option<&str> {
        self.failures.get(&track.url).map(String::as_str)
    }

    pub fn position(&self) -> f64 {
        self.position
    }

    pub fn duration(&self) -> Option<f64> {
        self.duration
    }

    pub fn volume(&self) -> f64 {
        self.volume
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Some link is being listed.
    pub fn listing(&self) -> bool {
        self.sources.iter().any(|source| source.loading)
    }

    /// The title of the playlist a track came from.
    pub fn source_title(&self, link: &str) -> Option<&str> {
        self.sources
            .iter()
            .find(|source| source.link == link)
            .and_then(|source| source.listing.as_ref())
            .map(|listing| listing.title.as_str())
    }

    /// Every listed track in playlist order, with its link.
    fn tracks(&self) -> impl Iterator<Item = (&str, &Track)> {
        self.sources.iter().flat_map(|source| {
            source
                .listing
                .iter()
                .flat_map(|listing| listing.tracks.iter())
                .map(|track| (source.link.as_str(), track))
        })
    }

    fn index_of(&self, now: &Now) -> Option<usize> {
        self.tracks()
            .position(|(link, track)| link == now.link && track.id == now.track.id)
    }

    /// The tracks listed, across every link.
    pub fn track_count(&self) -> usize {
        self.tracks().count()
    }

    /// Play has something to start from: a track, or a link to list.
    pub fn can_play(&self) -> bool {
        self.now.is_some()
            || self.tracks().next().is_some()
            || self.links.iter().any(|link| sg_radio::is_link(link))
    }

    /// `now` is this track.
    pub fn is_now(&self, link: &str, track: &Track) -> bool {
        self.now
            .as_ref()
            .is_some_and(|now| now.link == link && now.track.id == track.id)
    }

    // ---- getting ready ------------------------------------------------------

    /// The player shows: read the saved listings and the last track, so
    /// it names what Play plays. Nothing else runs until the radio is
    /// wanted. Cheap once done (called from `render`).
    pub fn show(&mut self, cx: &mut Context<Self>) {
        if self.saved.is_none() && !self.reading {
            self.reading = true;
            cx.spawn(async move |this, cx| {
                let saved = cx.background_spawn(async { Saved::read() }).await;
                this.update(cx, |radio, cx| radio.restore(saved, cx)).ok();
            })
            .detach();
        }
    }

    /// The radio is wanted: look for the tools, read the saved listings and
    /// list the rest. Cheap once done (called from `render`).
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            self.active = true;
            // Links added while it was idle.
            self.list_missing(false, cx);
        }
        self.know_tools(cx);
        self.show(cx);
    }

    /// Looks for mpv and yt-dlp, unless they are known.
    fn know_tools(&mut self, cx: &mut Context<Self>) {
        if self.tools.is_none() && !self.looking {
            self.look_for_tools(cx);
        }
    }

    /// Looks for mpv and yt-dlp unless both were found (the settings
    /// window opens: Settings ▸ Radio says whether they are there, also
    /// once they were installed).
    pub fn find_missing_tools(&mut self, cx: &mut Context<Self>) {
        if !self.looking && !self.tools.as_ref().is_some_and(Tools::ready) {
            self.look_for_tools(cx);
        }
    }

    /// Looks for mpv and yt-dlp again (after installing them).
    pub fn look_for_tools(&mut self, cx: &mut Context<Self>) {
        self.looking = true;
        self.changed(cx);
        cx.spawn(async move |this, cx| {
            let tools = cx.background_spawn(async { Tools::locate() }).await;
            this.update(cx, |radio, cx| {
                radio.looking = false;
                radio.tools = Some(tools);
                radio.list_missing(false, cx);
                radio.play_if_wanted(cx);
                radio.changed(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn looking_for_tools(&self) -> bool {
        self.looking
    }

    fn restore(&mut self, saved: Saved, cx: &mut Context<Self>) {
        self.reading = false;
        for source in &mut self.sources {
            if source.listing.is_none()
                && let Some(entry) = saved.listings.get(&source.link)
            {
                source.listing = Some(entry.listing.clone());
            }
        }
        // Play picks up where the last session was.
        if self.now.is_none()
            && let Some(last) = &saved.last
        {
            let last = self
                .tracks()
                .find(|(link, track)| *link == last.link && track.id == last.track)
                .map(|(link, track)| Now {
                    link: link.to_string(),
                    track: track.clone(),
                });
            self.now = last;
        }
        self.saved = Some(saved);
        self.list_missing(false, cx);
        self.play_if_wanted(cx);
        self.changed(cx);
    }

    /// The links of Settings ▸ Radio changed: keep what the remaining ones
    /// hold, list the new ones.
    pub fn set_links(&mut self, links: Vec<String>, cx: &mut Context<Self>) {
        if links == self.links {
            return;
        }
        let mut old = std::mem::take(&mut self.sources);
        self.sources = links
            .iter()
            .map(
                |link| match old.iter().position(|source| &source.link == link) {
                    Some(ix) => old.swap_remove(ix),
                    None => {
                        let mut source = Source::new(link.clone());
                        if let Some(entry) = self
                            .saved
                            .as_ref()
                            .and_then(|saved| saved.listings.get(link))
                        {
                            source.listing = Some(entry.listing.clone());
                        }
                        source
                    }
                },
            )
            .collect();
        self.links = links;
        if self.active {
            self.list_missing(false, cx);
        }
        self.save(cx);
        self.changed(cx);
    }

    /// Lists every link again (the panel's Reload).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.failures.clear();
        self.list_missing(true, cx);
        self.changed(cx);
    }

    /// Lists the links without a listing (`all`: every link) once the tools
    /// and the saved listings are known; stale saved ones too.
    fn list_missing(&mut self, all: bool, cx: &mut Context<Self>) {
        let Some(saved) = &self.saved else { return };
        let Some(Ok(ytdlp)) = self.tools.as_ref().map(|tools| tools.ytdlp.clone()) else {
            return;
        };
        let now = unix_now();
        let mut links = Vec::new();
        for source in &mut self.sources {
            if source.loading || !sg_radio::is_link(&source.link) {
                continue;
            }
            let stale = saved
                .listings
                .get(&source.link)
                .is_some_and(|entry| now.saturating_sub(entry.fetched) > STALE.as_secs());
            if all || source.listing.is_none() && source.error.is_none() || stale {
                source.loading = true;
                source.error = None;
                links.push(source.link.clone());
            }
        }
        if links.is_empty() {
            return;
        }
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let numbered = links.iter().cloned().enumerate().collect();
        sg_radio::playlist::expand_all(
            ytdlp.program,
            numbered,
            LISTING_WORKERS,
            move |ix, result| {
                let _ = tx.unbounded_send((links[ix].clone(), result));
            },
        );
        cx.spawn(async move |this, cx| {
            while let Some((link, result)) = rx.next().await {
                if this
                    .update(cx, |radio, cx| radio.listed(link, result, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn listed(&mut self, link: String, result: anyhow::Result<Listing>, cx: &mut Context<Self>) {
        let Some(source) = self.sources.iter_mut().find(|source| source.link == link) else {
            return;
        };
        source.loading = false;
        match result {
            Ok(listing) => {
                source.error = None;
                if let Some(saved) = &mut self.saved {
                    saved.listings.insert(
                        link.clone(),
                        SavedListing {
                            listing: listing.clone(),
                            fetched: unix_now(),
                        },
                    );
                }
                source.listing = Some(listing);
                self.save(cx);
            }
            // A previous listing still plays.
            Err(error) => source.error = Some(format!("{error:#}")),
        }
        self.play_if_wanted(cx);
        self.changed(cx);
    }

    /// Play was asked for before there was a track or the tools were known:
    /// play once both are there, or say why it cannot.
    fn play_if_wanted(&mut self, cx: &mut Context<Self>) {
        if !self.play_when_ready || self.phase != Phase::Stopped || self.saved.is_none() {
            return;
        }
        let Some(tools) = &self.tools else { return };
        if !tools.ready() {
            self.play_when_ready = false;
            self.error = Some(format!("The radio needs {}", tools.missing().join(" and ")));
            return;
        }
        if let Some(next) = self.next_up() {
            self.play_when_ready = false;
            self.play(next, cx);
        } else if !self.listing() {
            self.play_when_ready = false;
            self.error = Some("No link of the playlist lists a track".to_string());
        }
    }

    /// What Play plays: the track on last, else the first.
    fn next_up(&self) -> Option<Now> {
        self.now.clone().or_else(|| {
            self.tracks().next().map(|(link, track)| Now {
                link: link.to_string(),
                track: track.clone(),
            })
        })
    }

    // ---- playing ------------------------------------------------------------

    /// Play, or pause (the player's big button, the rail's, the menu).
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Loading | Phase::Playing => {
                let paused = !self.paused;
                self.set_paused(paused, cx);
            }
            // Waiting to play: not any more.
            Phase::Stopped if self.play_when_ready => {
                self.play_when_ready = false;
                self.changed(cx);
            }
            Phase::Stopped => match self.next_up() {
                Some(now) => self.play(now, cx),
                None => {
                    self.error = None;
                    self.play_when_ready = true;
                    self.activate(cx);
                    self.play_if_wanted(cx);
                    self.changed(cx);
                }
            },
        }
    }

    fn set_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        if let Some(player) = &self.player {
            match player.set_paused(paused) {
                Ok(()) => self.paused = paused,
                Err(error) => self.player_failed(error, cx),
            }
            self.changed(cx);
        }
    }

    /// Plays `link`'s `track` from its start.
    pub fn play_track(&mut self, link: &str, track: &Track, cx: &mut Context<Self>) {
        // Picked by hand: a track that failed before gets another try.
        self.failures.remove(&track.url);
        self.failed_in_a_row = 0;
        self.play(
            Now {
                link: link.to_string(),
                track: track.clone(),
            },
            cx,
        );
    }

    fn play(&mut self, now: Now, cx: &mut Context<Self>) {
        self.activate(cx);
        self.play_when_ready = false;
        self.error = None;
        self.position = 0.;
        self.duration = now.track.duration;
        self.paused = false;
        self.buffering = false;
        self.last_log = None;
        self.phase = Phase::Loading;
        let url = now.track.url.clone();
        if let Some(saved) = &mut self.saved {
            saved.last = Some(Last {
                link: now.link.clone(),
                track: now.track.id.clone(),
            });
        }
        self.now = Some(now);
        self.save(cx);
        match &self.player {
            Some(player) => {
                if let Err(error) = player.play(&url) {
                    self.player_failed(error, cx);
                }
            }
            None => self.start_player(cx),
        }
        self.changed(cx);
    }

    /// Starts mpv off the main thread, then plays `now`.
    fn start_player(&mut self, cx: &mut Context<Self>) {
        if self.starting {
            return;
        }
        let options = match self.tools.as_ref() {
            Some(Tools {
                mpv: Ok(mpv),
                ytdlp,
            }) => Options {
                mpv: mpv.program.clone(),
                ytdlp: ytdlp.as_ref().ok().map(|tool| tool.program.clone()),
                volume: self.volume,
            },
            Some(tools) => {
                self.phase = Phase::Stopped;
                self.error = Some(match &tools.mpv {
                    Err(why) => why.clone(),
                    Ok(_) => "mpv is not ready".to_string(),
                });
                return;
            }
            None => {
                // Still looking: try again once the tools are known.
                self.phase = Phase::Stopped;
                self.play_when_ready = true;
                return;
            }
        };
        self.starting = true;
        cx.spawn(async move |this, cx| {
            let started = cx
                .background_spawn(async move { Player::start(&options) })
                .await;
            this.update(cx, |radio, cx| radio.started(started, cx)).ok();
        })
        .detach();
    }

    fn started(
        &mut self,
        started: anyhow::Result<(Player, futures::channel::mpsc::UnboundedReceiver<Event>)>,
        cx: &mut Context<Self>,
    ) {
        self.starting = false;
        let (player, mut events) = match started {
            Ok(started) => started,
            Err(error) => {
                self.phase = Phase::Stopped;
                self.error = Some(format!("mpv did not start: {error:#}"));
                self.changed(cx);
                return;
            }
        };
        self.generation += 1;
        let generation = self.generation;
        self.events = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this
                    .update(cx, |radio, cx| radio.handle(generation, event, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
        let url = (self.phase == Phase::Loading)
            .then(|| self.now.as_ref().map(|now| now.track.url.clone()))
            .flatten();
        if let Some(url) = url
            && let Err(error) = player.play(&url)
        {
            self.player = Some(player);
            self.player_failed(error, cx);
            return;
        }
        self.player = Some(player);
        self.changed(cx);
    }

    fn player_failed(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.player = None;
        self.events = None;
        self.phase = Phase::Stopped;
        self.error = Some(format!("{error:#}"));
        self.changed(cx);
    }

    fn handle(&mut self, generation: u64, event: Event, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        match event {
            Event::Position(seconds) => {
                self.position = seconds;
                // The clock alone: no new revision.
                cx.notify();
                return;
            }
            Event::Loading => {
                self.phase = Phase::Loading;
                self.last_log = None;
            }
            Event::Playing => {
                self.phase = Phase::Playing;
                self.buffering = false;
                self.failed_in_a_row = 0;
            }
            Event::Paused(paused) => self.paused = paused,
            Event::Buffering(buffering) => self.buffering = buffering,
            Event::Duration(seconds) => self.duration = Some(seconds),
            Event::Error(text) => self.last_log = Some(text),
            Event::Ended(End::Finished) => {
                self.phase = Phase::Stopped;
                self.step(true, cx);
            }
            // Replaced by the next track, or stopped by us.
            Event::Ended(End::Stopped) => {}
            Event::Ended(End::Failed(reason)) => self.track_failed(reason, cx),
            Event::Key(MediaKey::Next) => self.next(cx),
            Event::Key(MediaKey::Previous) => self.previous(cx),
            Event::Exited(words) => {
                self.player = None;
                self.events = None;
                if self.phase != Phase::Stopped {
                    self.error = Some(match words {
                        Some(words) => format!("mpv stopped: {words}"),
                        None => "mpv stopped".to_string(),
                    });
                }
                self.phase = Phase::Stopped;
                self.paused = false;
            }
        }
        self.changed(cx);
    }

    fn track_failed(&mut self, reason: String, cx: &mut Context<Self>) {
        let why = self.last_log.take().unwrap_or(reason);
        if let Some(now) = &self.now {
            self.failures.insert(now.track.url.clone(), why.clone());
        }
        self.failed_in_a_row += 1;
        let count = self.tracks().count();
        if self.failed_in_a_row >= FAILURES_TO_STOP.min(count.max(1)) {
            self.failed_in_a_row = 0;
            self.phase = Phase::Stopped;
            self.error = Some(format!("Tracks do not play: {why}"));
            return;
        }
        self.phase = Phase::Stopped;
        self.step(true, cx);
    }

    /// The next track that has not failed, wrapping around.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let tracks: Vec<(String, Track)> = self
            .tracks()
            .map(|(link, track)| (link.to_string(), track.clone()))
            .collect();
        let count = tracks.len();
        if count == 0 {
            return;
        }
        let current = self.now.as_ref().and_then(|now| self.index_of(now));
        let start = match (current, forward) {
            (Some(ix), true) => ix + 1,
            (Some(ix), false) => ix + count - 1,
            (None, true) => 0,
            (None, false) => count - 1,
        };
        let next = (0..count)
            .map(|offset| {
                if forward {
                    (start + offset) % count
                } else {
                    (start + count - offset) % count
                }
            })
            .find(|&ix| !self.failures.contains_key(&tracks[ix].1.url));
        match next {
            Some(ix) => {
                let (link, track) = tracks[ix].clone();
                self.play(Now { link, track }, cx);
            }
            None => {
                self.phase = Phase::Stopped;
                self.error = Some("No track of the playlist plays".to_string());
                self.changed(cx);
            }
        }
    }

    pub fn next(&mut self, cx: &mut Context<Self>) {
        self.step(true, cx);
    }

    /// The previous track, or this one from its start once it has played
    /// a few seconds.
    pub fn previous(&mut self, cx: &mut Context<Self>) {
        if self.phase == Phase::Playing && self.position > RESTART_AFTER {
            self.seek(0., cx);
        } else {
            self.step(false, cx);
        }
    }

    /// Jumps to `fraction` (0–1) of the track.
    pub fn seek_to(&mut self, fraction: f64, cx: &mut Context<Self>) {
        if let Some(duration) = self.duration {
            self.seek(fraction.clamp(0., 1.) * duration, cx);
        }
    }

    fn seek(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if self.phase != Phase::Playing {
            return;
        }
        if let Some(player) = &self.player {
            match player.seek(seconds) {
                Ok(()) => {
                    self.position = seconds;
                    cx.notify();
                }
                Err(error) => self.player_failed(error, cx),
            }
        }
    }

    /// 0–100, at once; saved by `save_volume`.
    pub fn set_volume(&mut self, volume: f64, cx: &mut Context<Self>) {
        self.volume = volume.clamp(0., 100.);
        if let Some(player) = &self.player
            && let Err(error) = player.set_volume(self.volume)
        {
            self.player_failed(error, cx);
        }
        cx.notify();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.revision += 1;
        cx.notify();
    }

    /// Writes `radio.json` (the current links' listings and the last
    /// track), off the main thread.
    fn save(&self, cx: &mut Context<Self>) {
        let Some(saved) = &self.saved else { return };
        let mut saved = saved.clone();
        saved
            .listings
            .retain(|link, _| self.links.iter().any(|kept| kept == link));
        cx.background_spawn(async move { saved.write() }).detach();
    }

    /// Screenshot builds, `SUPERGIT_DEBUG_RADIO=playing|paused|loading|
    /// failed|missing`: a radio in that state without mpv or yt-dlp
    /// (`missing`: as if they were not installed).
    #[cfg(feature = "screenshot")]
    pub fn debug(&mut self, state: &str, cx: &mut Context<Self>) {
        use sg_radio::Tool;
        let tool = |name: &str| Tool {
            program: format!("/opt/homebrew/bin/{name}").into(),
            version: "1.0".into(),
        };
        self.tools = Some(if state == "missing" {
            Tools {
                mpv: Err("mpv was not found".into()),
                ytdlp: Err("yt-dlp was not found".into()),
            }
        } else {
            Tools {
                mpv: Ok(tool("mpv")),
                ytdlp: Ok(tool("yt-dlp")),
            }
        });
        self.saved = Some(Saved::default());
        self.active = true;
        let track = |id: &str, title: &str, channel: &str, duration: Option<f64>| Track {
            id: id.into(),
            url: format!("https://www.youtube.com/watch?v={id}"),
            title: title.into(),
            channel: Some(channel.into()),
            duration,
        };
        let links = vec![
            "https://www.youtube.com/watch?v=vPZzYbSrgz8&list=RDvPZzYbSrgz8&start_radio=1"
                .to_string(),
            "https://www.youtube.com/watch?v=jfKfPfyJRdk".to_string(),
            "https://www.youtube.com/playlist?list=PLbroken".to_string(),
        ];
        self.links = links.clone();
        self.sources = links.into_iter().map(Source::new).collect();
        self.sources[0].listing = Some(Listing {
            title: "Mix – Nils Frahm: Says".into(),
            tracks: vec![
                track(
                    "vPZzYbSrgz8",
                    "Nils Frahm – Says (Live)",
                    "Nils Frahm",
                    Some(523.),
                ),
                track("a1", "Ólafur Arnalds – Saman", "Ólafur Arnalds", Some(214.)),
                track(
                    "a2",
                    "Max Richter – On the Nature of Daylight (Entropy), a very long title that \
                     will not fit",
                    "Max Richter",
                    Some(370.),
                ),
                track("a3", "Kiasmos – Blurred EP", "Erased Tapes", Some(1203.)),
                track(
                    "a4",
                    "Jon Hopkins – Abandon Window",
                    "Jon Hopkins",
                    Some(239.),
                ),
            ],
        });
        self.sources[1].listing = Some(Listing {
            title: "lofi hip hop radio – beats to relax/study to".into(),
            tracks: vec![track(
                "jfKfPfyJRdk",
                "lofi hip hop radio 📚 beats to relax/study to",
                "Lofi Girl",
                None,
            )],
        });
        self.sources[2].error = Some("[youtube:tab] PLbroken: The playlist does not exist".into());
        let tracks = self.sources[0]
            .listing
            .as_ref()
            .map(|listing| listing.tracks.clone())
            .unwrap_or_default();
        self.failures.insert(
            tracks[3].url.clone(),
            "[youtube] a3: Video unavailable".into(),
        );
        self.now = Some(Now {
            link: self.links[0].clone(),
            track: tracks[1].clone(),
        });
        self.duration = Some(214.);
        self.position = 83.;
        match state {
            "paused" => {
                self.phase = Phase::Playing;
                self.paused = true;
            }
            "failed" => {
                self.error = Some("mpv stopped: Error opening audio output".into());
            }
            "loading" => self.phase = Phase::Loading,
            _ => self.phase = Phase::Playing,
        }
        self.changed(cx);
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// `radio.json` in the support directory.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// By link.
    listings: HashMap<String, SavedListing>,
    last: Option<Last>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SavedListing {
    listing: Listing,
    /// Unix seconds.
    fetched: u64,
}

/// The track played last.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Last {
    link: String,
    /// `Track::id`.
    track: String,
}

impl Saved {
    fn file() -> Option<std::path::PathBuf> {
        Some(crate::settings::support_dir()?.join("radio.json"))
    }

    fn read() -> Self {
        Self::file()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn write(&self) {
        let Some(file) = Self::file() else { return };
        if let Ok(json) = serde_json::to_string(self)
            && let Err(error) = crate::settings::atomic_write(&file, json.as_bytes())
        {
            eprintln!("cannot save the radio's playlist: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob import brings its own `test` attribute.
    use super::{Last, Listing, Now, Radio, Saved, SavedListing, Source, Status, Track};

    fn track(id: &str) -> Track {
        Track {
            id: id.into(),
            url: format!("https://www.youtube.com/watch?v={id}"),
            title: id.to_uppercase(),
            channel: None,
            duration: Some(60.),
        }
    }

    #[test]
    fn sources_check_their_links() {
        assert_eq!(Source::new("https://youtu.be/a".into()).error, None);
        assert!(Source::new("youtu.be/a".into()).error.is_some());
    }

    #[test]
    fn tracks_run_across_links_in_order() {
        let mut radio = Radio::new(vec!["https://a".into(), "https://b".into()], 50.);
        radio.sources[0].listing = Some(Listing {
            title: "A".into(),
            tracks: vec![track("a1"), track("a2")],
        });
        radio.sources[1].listing = Some(Listing {
            title: "B".into(),
            tracks: vec![track("b1")],
        });
        let order: Vec<String> = radio
            .tracks()
            .map(|(link, track)| format!("{link} {}", track.id))
            .collect();
        assert_eq!(order, ["https://a a1", "https://a a2", "https://b b1"]);
        let now = Now {
            link: "https://b".into(),
            track: track("b1"),
        };
        assert_eq!(radio.index_of(&now), Some(2));
        assert_eq!(radio.source_title("https://b"), Some("B"));
        assert_eq!(radio.status(), Status::Off);
    }

    #[test]
    fn a_play_that_waits_reads_as_loading() {
        // Nothing listed yet: Play lists the link first.
        let mut radio = Radio::new(vec!["https://a".into()], 50.);
        assert!(radio.can_play());
        assert_eq!(radio.status(), Status::Off);
        radio.error = Some("an earlier failure".into());
        radio.play_when_ready = true;
        assert_eq!(radio.status(), Status::Loading);
        // Not a link: nothing to list, nothing to play.
        assert!(!Radio::new(vec!["youtu.be/a".into()], 50.).can_play());
    }

    #[test]
    fn saved_listings_survive_a_round_trip() {
        let mut saved = Saved::default();
        saved.listings.insert(
            "https://a".into(),
            SavedListing {
                listing: Listing {
                    title: "A".into(),
                    tracks: vec![track("a1")],
                },
                fetched: 5,
            },
        );
        saved.last = Some(Last {
            link: "https://a".into(),
            track: "a1".into(),
        });
        let json = serde_json::to_string(&saved).unwrap();
        let back: Saved = serde_json::from_str(&json).unwrap();
        assert_eq!(back.listings["https://a"].listing.tracks[0].id, "a1");
        assert_eq!(back.last.unwrap().track, "a1");
        let empty: Saved = serde_json::from_str("{}").unwrap();
        assert!(empty.listings.is_empty() && empty.last.is_none());
    }
}
