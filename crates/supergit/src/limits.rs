//! The agents' accounts and their plans' usage limits, one reading per
//! provider, for the sidebar's foot (`app/limits.rs` draws the one of the
//! conversation on screen). Each is read through the agent's own CLI
//! (`sg_claude::limits`, `sg_codex::limits`: no model call) on the
//! background executor: when it shows and is older than `STALE` or one of
//! its windows has started over since, soon after a turn of that agent
//! ends, and on Reload. A tick a minute redraws the reset times and reads
//! again what went stale.

use std::time::{Duration, Instant, SystemTime};

use gpui_kit::*;
use sg_agents::Provider;
use sg_agents::limits::Limits;

/// A reading on screen this old is read again.
const STALE: Duration = Duration::from_secs(5 * 60);
/// After a turn, a reading at least this old is read again (turns end often).
const AFTER_TURN: Duration = Duration::from_secs(30);
/// How long `claude` may take to say its limits.
const CLAUDE_TIMEOUT: Duration = Duration::from_secs(20);
/// The redraw tick: reset times say minutes.
const TICK: Duration = Duration::from_secs(60);

/// One provider's limits as read last.
#[derive(Default)]
pub struct Reading {
    /// The last answer; kept while it is read again or a read fails.
    pub limits: Option<Limits>,
    /// Why the last read failed.
    pub error: Option<String>,
    read_at: Option<Instant>,
    pub reading: bool,
}

impl Reading {
    /// Read longer ago than `age`, or a window started over since.
    fn older_than(&self, age: Duration) -> bool {
        let Some(read_at) = self.read_at else {
            return true;
        };
        let now = SystemTime::now();
        read_at.elapsed() >= age
            || self.limits.as_ref().is_some_and(|limits| {
                limits
                    .windows
                    .iter()
                    .any(|w| w.resets_at.is_some_and(|at| at <= now))
            })
    }
}

/// The limits of both agents (one for the app).
pub struct AgentLimits {
    claude: Reading,
    codex: Reading,
    /// Screenshot builds with `SUPERGIT_DEBUG_LIMITS`: readings are made
    /// up, never read.
    faked: bool,
    _tick: Task<()>,
}

impl AgentLimits {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        Self {
            claude: Reading::default(),
            codex: Reading::default(),
            faked: false,
            _tick: tick,
        }
    }

    pub fn reading(&self, provider: Provider) -> &Reading {
        match provider {
            Provider::Claude => &self.claude,
            Provider::Codex => &self.codex,
        }
    }

    fn reading_mut(&mut self, provider: Provider) -> &mut Reading {
        match provider {
            Provider::Claude => &mut self.claude,
            Provider::Codex => &mut self.codex,
        }
    }

    /// `provider`'s limits are on screen: read them unless fresh. Called
    /// from `render`: the drawing that follows shows the read under way.
    pub fn want(&mut self, provider: Provider, cx: &mut Context<Self>) {
        self.read_if_older(provider, STALE, cx);
    }

    /// A turn of `provider` ended: its windows moved.
    pub fn turn_ended(&mut self, provider: Provider, cx: &mut Context<Self>) {
        if self.reading(provider).read_at.is_some() {
            self.read_if_older(provider, AFTER_TURN, cx);
        }
    }

    /// Reload: read `provider`'s limits now.
    pub fn reload(&mut self, provider: Provider, cx: &mut Context<Self>) {
        self.read_if_older(provider, Duration::ZERO, cx);
        cx.notify();
    }

    fn read_if_older(&mut self, provider: Provider, age: Duration, cx: &mut Context<Self>) {
        let faked = self.faked;
        let reading = self.reading_mut(provider);
        if faked || reading.reading || !reading.older_than(age) {
            return;
        }
        reading.reading = true;
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    match provider {
                        Provider::Claude => sg_claude::limits::read(None, CLAUDE_TIMEOUT),
                        Provider::Codex => sg_codex::limits::read(None),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                let reading = this.reading_mut(provider);
                reading.reading = false;
                reading.read_at = Some(Instant::now());
                match read {
                    Ok(limits) => {
                        reading.limits = Some(limits);
                        reading.error = None;
                    }
                    Err(e) => reading.error = Some(format!("{e:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Screenshot builds, `SUPERGIT_DEBUG_LIMITS=normal|warning|reading|
    /// failed|none`: both agents' readings in that state, made up (no CLI
    /// runs).
    #[cfg(feature = "screenshot")]
    pub fn debug(&mut self, state: &str) {
        use sg_agents::limits::{Limit, Severity};
        let hours = |h: u64| SystemTime::now() + Duration::from_secs(h * 3600 + 12 * 60);
        let limit = |label: &str, percent: f64, resets_in: u64| Limit {
            label: label.into(),
            percent,
            resets_at: Some(hours(resets_in)),
            severity: Severity::of_percent(percent),
        };
        let (session, week) = if state == "warning" {
            (93., 78.)
        } else {
            (12., 37.)
        };
        self.faked = true;
        for provider in Provider::ALL {
            let windows = match provider {
                Provider::Claude => vec![
                    limit("Current session", session, 3),
                    limit("Current week", week, 40),
                ],
                Provider::Codex => vec![
                    limit("5h limit", session, 3),
                    limit("Weekly limit", week, 100),
                ],
            };
            let reading = self.reading_mut(provider);
            reading.read_at = Some(Instant::now());
            match state {
                "reading" => reading.reading = true,
                "failed" => {
                    reading.error = Some(
                        "cannot start `claude`: No such file or directory (os error 2)".into(),
                    );
                }
                _ => {
                    reading.limits = Some(Limits {
                        email: Some("dev@example.com".into()),
                        windows: if state == "none" { Vec::new() } else { windows },
                    });
                }
            }
        }
    }
}
