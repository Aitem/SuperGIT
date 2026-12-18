//! User settings, stored as JSON in `support_dir()`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// `~/Library/Application Support/SuperGIT` on macOS,
/// `$XDG_CONFIG_HOME/supergit` (`~/.config/supergit`) elsewhere.
pub fn support_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SUPERGIT_STATE_DIR") {
        return Some(PathBuf::from(dir));
    }
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME")?;
        return Some(PathBuf::from(home).join("Library/Application Support/SuperGIT"));
    }
    Some(xdg_dir("XDG_CONFIG_HOME", ".config")?.join("supergit"))
}

/// An XDG base directory: the variable when it holds an absolute path
/// (as the spec requires), else `~/<fallback>`.
pub fn xdg_dir(var: &str, fallback: &str) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(var).map(PathBuf::from)
        && dir.is_absolute()
    {
        return Some(dir);
    }
    Some(PathBuf::from(std::env::var_os("HOME")?).join(fallback))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// Follow macOS (light/dark), including live changes.
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// How a diff shows the two sides of a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffLayout {
    /// One column: removed lines above added ones.
    #[default]
    Unified,
    /// Old and new side by side.
    Split,
}

/// How the agent panel shows a conversation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentView {
    /// SuperGIT's native chat (stream-json / app-server).
    #[default]
    Chat,
    /// The agent's own TUI (`claude`, `codex`) in an embedded terminal.
    Terminal,
}

impl AgentView {
    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Terminal => "Terminal",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub appearance: Appearance,
    /// Banners (system notifications) when an agent needs approval or an
    /// answer, and when it finishes or fails.
    pub notify_approvals: bool,
    pub notify_completions: bool,
    /// The sound when an agent needs approval or an answer (`sound::SOUNDS`);
    /// none: the default (`sound::default`), empty: silent.
    pub sound_approvals: Option<String>,
    /// The sound when an agent finishes or fails; as `sound_approvals`.
    pub sound_completions: Option<String>,
    /// The agent new conversations start with (`claude`, `codex`): the one
    /// picked last.
    pub agent: String,
    pub diff_layout: DiffLayout,
    /// Show Changes and History diffs through difftastic (`difft`), when it
    /// is installed.
    pub difftastic: bool,
    /// What New / Resume open: the native chat or the agent's TUI.
    pub agent_view: AgentView,
    /// The chat's text box height in pixels, dragged by the composer's top
    /// edge; none: it grows with the text.
    pub composer_height: Option<f32>,
    /// Vim keys in the chat's text box (`chat/vim_keys.rs`).
    pub vim_mode: bool,
    /// The embedded terminal's font size in points, picked with `cmd-+` /
    /// `cmd--`; none: Ghostty's (`cmd-0`).
    pub terminal_font_size: Option<f32>,
    /// Lines each embedded terminal (agent TUIs, the terminal panel) keeps
    /// above its screen; none: `sg_terminal::DEFAULT_SCROLLBACK`.
    pub terminal_scrollback: Option<usize>,
    /// The whole app's zoom, picked with `cmd-+` / `cmd--` (1 = actual
    /// size); none: actual size (`cmd-0`).
    pub zoom: Option<f32>,
    /// The template of the text added to every agent's system prompt
    /// (`initial_prompt`); none: the default, empty: no text.
    pub initial_prompt: Option<String>,
    /// The radio's playlist: links to YouTube videos, playlists and mixes
    /// (anything yt-dlp reads), played in this order.
    pub radio_links: Vec<String>,
    /// The radio's volume, 0–100; none: `radio::DEFAULT_VOLUME`.
    pub radio_volume: Option<f64>,
}

impl Settings {
    /// The sound in effect for approvals and questions (`needs_you`), else
    /// for finished and failed turns; none when silent.
    pub fn sound(&self, needs_you: bool) -> Option<&str> {
        let picked = if needs_you {
            &self.sound_approvals
        } else {
            &self.sound_completions
        };
        match picked.as_deref() {
            None => Some(crate::sound::default(needs_you)).filter(|name| !name.is_empty()),
            Some("") => None,
            Some(name) => Some(name),
        }
    }

    /// Pick a sound (`None`: silent). The default is stored as none, so a
    /// later default reaches it.
    pub fn set_sound(&mut self, needs_you: bool, name: Option<&str>) {
        let stored = match name {
            None => Some(String::new()),
            Some(name) if name == crate::sound::default(needs_you) => None,
            Some(name) => Some(name.to_owned()),
        };
        if needs_you {
            self.sound_approvals = stored;
        } else {
            self.sound_completions = stored;
        }
    }

    /// The radio's volume in effect.
    pub fn radio_volume(&self) -> f64 {
        self.radio_volume
            .filter(|volume| volume.is_finite())
            .map_or(crate::radio::DEFAULT_VOLUME, |volume| {
                volume.clamp(0., 100.)
            })
    }

    /// The terminals' scrollback in effect, in lines.
    pub fn terminal_scrollback(&self) -> usize {
        self.terminal_scrollback
            .unwrap_or(sg_terminal::DEFAULT_SCROLLBACK)
    }

    /// Pick the scrollback. The default is stored as none, so a later
    /// default reaches it.
    pub fn set_terminal_scrollback(&mut self, lines: usize) {
        self.terminal_scrollback = (lines != sg_terminal::DEFAULT_SCROLLBACK).then_some(lines);
    }

    /// The initial prompt's template in effect.
    pub fn initial_prompt(&self) -> &str {
        self.initial_prompt
            .as_deref()
            .unwrap_or(crate::initial_prompt::DEFAULT)
    }
}

fn file() -> Option<PathBuf> {
    Some(support_dir()?.join("settings.json"))
}

/// Settings from disk; defaults for anything missing or unreadable.
pub fn load() -> Settings {
    file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(settings: &Settings) {
    let Some(file) = file() else {
        return;
    };
    if let Ok(json) = serde_json::to_string_pretty(settings)
        && let Err(error) = atomic_write(&file, json.as_bytes())
    {
        eprintln!("cannot save settings: {error}");
    }
}

/// Replace a complete JSON file atomically; drafts are private to the user.
pub fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("missing settings directory"))?;
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        ".supergit-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    Ok(result?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_system_and_tolerates_unknown_fields() {
        assert_eq!(Settings::default().appearance, Appearance::System);
        let s: Settings = serde_json::from_str(r#"{"appearance":"dark","future":1}"#).unwrap();
        assert_eq!(s.appearance, Appearance::Dark);
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.appearance, Appearance::System);
        assert!(!s.notify_approvals && !s.notify_completions);
        assert_eq!(s.sound(true), Some(crate::sound::default(true)));
        assert_eq!(s.sound(false), Some(crate::sound::default(false)));
        assert_eq!(s.diff_layout, DiffLayout::Unified);
        assert!(!s.difftastic);
        let s: Settings =
            serde_json::from_str(r#"{"diff_layout":"split","difftastic":true}"#).unwrap();
        assert_eq!(s.diff_layout, DiffLayout::Split);
        assert!(s.difftastic);
        assert_eq!(s.agent_view, AgentView::Chat);
        let s: Settings = serde_json::from_str(r#"{"agent_view":"terminal"}"#).unwrap();
        assert_eq!(s.agent_view, AgentView::Terminal);
        assert!(!s.vim_mode);
        let s: Settings = serde_json::from_str(r#"{"vim_mode":true}"#).unwrap();
        assert!(s.vim_mode);
        assert!(s.radio_links.is_empty());
        assert_eq!(s.radio_volume(), crate::radio::DEFAULT_VOLUME);
        let s: Settings =
            serde_json::from_str(r#"{"radio_links":["https://youtu.be/a"],"radio_volume":140}"#)
                .unwrap();
        assert_eq!(s.radio_links, ["https://youtu.be/a"]);
        assert_eq!(s.radio_volume(), 100.);
    }

    #[test]
    fn sounds_store_silence_and_leave_the_default_unstored() {
        let other = crate::sound::SOUNDS
            .iter()
            .copied()
            .find(|name| *name != crate::sound::default(true))
            .unwrap();
        let mut s = Settings::default();
        s.set_sound(true, Some(other));
        assert_eq!(s.sound(true), Some(other));
        s.set_sound(true, None);
        assert_eq!(s.sound(true), None);
        let json = serde_json::to_string(&s).unwrap();
        let s: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(s.sound(true), None);
        let mut s = s;
        s.set_sound(true, Some(crate::sound::default(true)));
        assert_eq!(s.sound_approvals, None);
        assert_eq!(s.sound(false), Some(crate::sound::default(false)));
    }

    #[test]
    fn scrollback_defaults_and_leaves_the_default_unstored() {
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.terminal_scrollback(), sg_terminal::DEFAULT_SCROLLBACK);
        let mut s: Settings = serde_json::from_str(r#"{"terminal_scrollback":250000}"#).unwrap();
        assert_eq!(s.terminal_scrollback(), 250_000);
        s.set_terminal_scrollback(sg_terminal::DEFAULT_SCROLLBACK);
        assert_eq!(s.terminal_scrollback, None);
        s.set_terminal_scrollback(1_000);
        assert_eq!(s.terminal_scrollback(), 1_000);
    }

    #[test]
    fn atomic_replacement_keeps_private_permissions_and_valid_json() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir =
            std::env::temp_dir().join(format!("supergit_settings_atomic_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        atomic_write(&path, br#"{"draft":"first"}"#).unwrap();
        atomic_write(&path, br#"{"draft":"second"}"#).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["draft"], "second");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
