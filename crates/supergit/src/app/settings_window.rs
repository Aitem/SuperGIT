//! Settings in a window of their own, opened with ⌘, (SuperGIT ▸
//! Settings…) from any window. There is one: ⌘, again brings it forward,
//! ⌘W or Esc closes it. Pages: General, Agents, Notifications, Diffs,
//! Repository, Radio. Values are saved as they change (`settings.json`; a
//! repository's cleanup in its view), the initial prompt and the radio's
//! links when their field loses focus or the window closes.
//!
//! macOS draws it with AppKit (`native`): a preferences window with the
//! pages in its toolbar and the system's controls. Elsewhere GPUI draws the
//! same pages (`gpui_window`).

use super::*;

#[cfg_attr(
    target_os = "macos",
    expect(dead_code, reason = "macOS shows AppKit's window instead (native)")
)]
mod gpui_window;
#[cfg(target_os = "macos")]
mod native;

actions!(settings_window, [CloseSettings]);

/// The window's key context: ⌘W and Esc close it (main.rs).
pub(crate) const CONTEXT: &str = "Settings";

/// What vim mode does, under its switch on the Agents page.
const VIM_MODE_NOTE: &str = "Vim keys in the chat's message box: Escape goes to Normal mode \
     (motions, operators, text objects, u, Ctrl-R, ., Visual mode), i, a or o back to \
     typing; Enter still sends. Commands work in any keyboard layout.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Page {
    #[default]
    General,
    Agents,
    Notifications,
    Diffs,
    Repository,
    Radio,
}

impl Page {
    const ALL: [Self; 6] = [
        Self::General,
        Self::Agents,
        Self::Notifications,
        Self::Diffs,
        Self::Repository,
        Self::Radio,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Agents => "Agents",
            Self::Notifications => "Notifications",
            Self::Diffs => "Diffs",
            Self::Repository => "Repository",
            Self::Radio => "Radio",
        }
    }

    /// `SUPERGIT_DEBUG_SETTINGS=<page>` (screenshot builds): its label, any
    /// case; anything else is General.
    #[cfg(feature = "screenshot")]
    pub(crate) fn parse(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|page| page.label().eq_ignore_ascii_case(name))
            .unwrap_or_default()
    }
}

/// Show the settings window on `page` (else the page shown last), opening
/// it or bringing it forward. `focus`: false for screenshot runs, which must
/// not take the user's keystrokes. Returns GPUI's window, if it is one.
pub(crate) fn open(
    app: WeakEntity<SuperGitApp>,
    page: Option<Page>,
    focus: bool,
    cx: &mut App,
) -> Option<AnyWindowHandle> {
    // The Radio page says whether mpv and yt-dlp are there.
    if let Some(app) = app.upgrade() {
        let radio = app.read(cx).radio.radio.clone();
        radio.update(cx, |radio, cx| radio.find_missing_tools(cx));
    }
    #[cfg(target_os = "macos")]
    {
        native::open(app, page, focus, cx);
        None
    }
    #[cfg(not(target_os = "macos"))]
    gpui_window::open(app, page, focus, cx)
}

/// Screenshot builds on macOS: AppKit's settings window drawn to `path`.
#[cfg(all(feature = "screenshot", target_os = "macos"))]
pub(crate) fn capture(path: &str) -> anyhow::Result<()> {
    native::capture(path)
}

/// The initial prompt's template as edited: the default is stored as none,
/// so a later default reaches it.
fn save_prompt(text: &str) {
    let mut settings = crate::settings::load();
    if settings.initial_prompt() == text {
        return;
    }
    settings.initial_prompt = (text != crate::initial_prompt::DEFAULT).then(|| text.to_string());
    crate::settings::save(&settings);
}

/// The radio's links as edited (one per line), saved and handed to the
/// radio.
fn save_radio_links(text: &str, app: &Entity<SuperGitApp>, cx: &mut App) {
    let links = sg_radio::links(text);
    let mut settings = crate::settings::load();
    if settings.radio_links != links {
        settings.radio_links = links.clone();
        crate::settings::save(&settings);
    }
    let radio = app.read(cx).radio.radio.clone();
    radio.update(cx, |radio, cx| radio.set_links(links, cx));
}

/// The radio's links as the field shows them.
fn radio_links_text(app: &SuperGitApp, cx: &App) -> String {
    app.radio.radio.read(cx).links().join("\n")
}

/// Whether the radio can play: mpv and yt-dlp, found or not.
fn radio_tools_status(app: &SuperGitApp, cx: &App) -> String {
    let radio = app.radio.radio.read(cx);
    match radio.tools() {
        None => "Looking for mpv and yt-dlp…".to_string(),
        Some(tools) => match (&tools.mpv, &tools.ytdlp) {
            (Ok(mpv), Ok(ytdlp)) => format!(
                "mpv {} plays the sound, yt-dlp {} reads the links.",
                mpv.version, ytdlp.version
            ),
            _ => format!(
                "The radio needs {}: install with `{}`, then reopen Settings or click \
                 Check Again in the radio's player (the right rail).",
                tools.missing().join(" and "),
                tools.install_hint().unwrap_or_default()
            ),
        },
    }
}

/// The terminals' scrollback sizes offered, in lines (the default among
/// them).
const SCROLLBACK_CHOICES: [usize; 4] = [1_000, 10_000, 100_000, 1_000_000];

/// What the scrollback setting does, beside it on either page.
const SCROLLBACK_NOTE: &str = "Lines each terminal keeps above its screen: agents' TUIs and \
                               the terminal panel. Open terminals follow at once. Idle history \
                               is compressed: 100,000 lines take about 10 MB.";

/// The sizes to pick from: the offered ones, and the one in effect when
/// `settings.json` holds another.
fn scrollback_choices(current: usize) -> Vec<usize> {
    let mut choices = SCROLLBACK_CHOICES.to_vec();
    if !choices.contains(&current) {
        choices.push(current);
        choices.sort_unstable();
    }
    choices
}

/// "100,000 lines (default)".
fn scrollback_label(lines: usize) -> String {
    let digits = lines.to_string();
    let mut grouped = String::new();
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let unit = if lines == 1 { "line" } else { "lines" };
    if lines == sg_terminal::DEFAULT_SCROLLBACK {
        format!("{grouped} {unit} (default)")
    } else {
        format!("{grouped} {unit}")
    }
}

/// The sound for agents that need the user (`needs_you`) or finished; a
/// pick plays at once.
fn set_sound(needs_you: bool, name: Option<&str>) {
    let mut settings = crate::settings::load();
    settings.set_sound(needs_you, name);
    crate::settings::save(&settings);
    if let Some(name) = name {
        crate::sound::preview(name);
    }
}

/// A banner on or off: turning one on asks the system first.
fn set_banner(needs_you: bool, on: bool, cx: &App) -> anyhow::Result<()> {
    if on {
        notifications::request_permission(cx)?;
    }
    let mut settings = crate::settings::load();
    if needs_you {
        settings.notify_approvals = on;
    } else {
        settings.notify_completions = on;
    }
    crate::settings::save(&settings);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{SCROLLBACK_CHOICES, scrollback_choices, scrollback_label};

    #[test]
    fn scrollback_choices_read_as_grouped_line_counts() {
        assert_eq!(scrollback_label(1_000), "1,000 lines");
        assert_eq!(scrollback_label(1_000_000), "1,000,000 lines");
        assert_eq!(scrollback_label(250), "250 lines");
        assert_eq!(scrollback_label(1), "1 line");
        assert_eq!(
            scrollback_label(sg_terminal::DEFAULT_SCROLLBACK),
            "100,000 lines (default)"
        );
        assert!(SCROLLBACK_CHOICES.contains(&sg_terminal::DEFAULT_SCROLLBACK));
        assert_eq!(scrollback_choices(10_000), SCROLLBACK_CHOICES);
        // One set in settings.json shows in its place among them.
        assert_eq!(
            scrollback_choices(250_000),
            [1_000, 10_000, 100_000, 250_000, 1_000_000]
        );
    }
}
