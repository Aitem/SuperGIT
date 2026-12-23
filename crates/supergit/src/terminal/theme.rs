//! The embedded terminal in the app's colors, and Claude Code's TUI in the
//! same colors.
//!
//! The terminal's default colors and 16-color palette come from the GPUI
//! theme (and follow it live). Claude Code reads its theme once, at start,
//! and keeps what it drew in the colors it named then. So SuperGIT's two
//! Claude themes (`supergit:light`, `supergit:dark`: a tiny plugin passed
//! with `--plugin-dir`, one picked per launch with `--settings`) name
//! palette entries, never fixed colors: Claude's ANSI themes as the base,
//! and SuperGIT's colors at entries its Claude terminals reserve
//! (`ansi256(N)`, [`Slot`]). When the app's theme changes, the terminal
//! changes those entries, and everything Claude drew takes the new colors,
//! diffs in the scrollback included. Nothing in `~/.claude` changes. Claude
//! loads plugin themes a moment after start: until then (the welcome
//! banner) it uses its built-in dark theme.

use std::path::PathBuf;

use gpui_kit::component::{ActiveTheme as _, ThemeColor};
use gpui_kit::*;
use serde_json::{Map, Value, json};
use sg_terminal::{Colors, Rgb};

/// The plugin's name: its themes are `supergit:light` and `supergit:dark`.
const PLUGIN: &str = "supergit";

/// How a terminal lays out its palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Palette {
    /// Shells and other programs: black is dark and white is light, in
    /// either appearance.
    #[default]
    Standard,
    /// Claude Code with SuperGIT's theme for the appearance it started in
    /// (`dark`). Its ANSI base writes text in the neutrals that read on
    /// that background (white on dark, black on light): they keep those
    /// roles in the app's current colors. Plus the theme's [`Slot`]s.
    Claude { dark: bool },
}

impl Palette {
    /// The appearance Claude started in, for a Claude terminal.
    pub fn claude_dark(self) -> Option<bool> {
        match self {
            Palette::Standard => None,
            Palette::Claude { dark } => Some(dark),
        }
    }
}

fn rgb(color: Hsla) -> Rgb {
    let c = Rgba::from(color);
    let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    Rgb::new(channel(c.r), channel(c.g), channel(c.b))
}

/// `over` drawn at `alpha` on top of `base`, as one opaque color.
fn blend(base: Rgb, over: Hsla, alpha: f32) -> Rgb {
    let over = rgb(over);
    let mix = |b: u8, o: u8| (f32::from(b) * (1. - alpha) + f32::from(o) * alpha).round() as u8;
    Rgb::new(
        mix(base.r, over.r),
        mix(base.g, over.g),
        mix(base.b, over.b),
    )
}

/// What programs in the terminal see, from the app's current theme.
pub fn terminal_colors(palette: Palette, cx: &App) -> Colors {
    let theme = cx.theme();
    colors_for(&theme.colors, theme.is_dark(), palette)
}

fn colors_for(c: &ThemeColor, dark: bool, palette: Palette) -> Colors {
    let background = rgb(c.background);
    let foreground = rgb(c.foreground);
    // Neutrals keep their usual roles: black is dark and white is light in
    // either appearance, so programs that pick "white on black" stay legible.
    // Claude keeps the roles of the appearance it started in.
    let dark_roles = palette.claude_dark().unwrap_or(dark);
    let (black, bright_black, white, bright_white) = if dark_roles {
        (
            blend(background, c.muted, 1.),
            rgb(c.muted_foreground),
            blend(foreground, c.muted_foreground, 0.35),
            foreground,
        )
    } else {
        (
            foreground,
            rgb(c.muted_foreground),
            blend(background, c.border, 1.),
            blend(background, c.muted, 1.),
        )
    };
    let (red, green, yellow, blue, magenta, cyan) =
        (c.red, c.green, c.yellow, c.blue, c.magenta, c.cyan);
    let (bright_red, bright_green, bright_yellow, bright_blue, bright_magenta, bright_cyan) =
        if dark {
            (
                c.red_light,
                c.green_light,
                c.yellow_light,
                c.blue_light,
                c.magenta_light,
                c.cyan_light,
            )
        } else {
            // The light theme's `*_light` tints are pale backgrounds; bright text
            // on white needs the full colors.
            (red, green, yellow, blue, magenta, cyan)
        };
    Colors {
        background,
        foreground,
        cursor: rgb(c.caret),
        ansi: [
            black,
            rgb(red),
            rgb(green),
            rgb(yellow),
            rgb(blue),
            rgb(magenta),
            rgb(cyan),
            white,
            bright_black,
            rgb(bright_red),
            rgb(bright_green),
            rgb(bright_yellow),
            rgb(bright_blue),
            rgb(bright_magenta),
            rgb(bright_cyan),
            bright_white,
        ],
        palette: match palette {
            Palette::Standard => Vec::new(),
            Palette::Claude { .. } => Slot::ALL
                .iter()
                .map(|slot| (slot.index(), slot.color(c)))
                .collect(),
        },
        dark,
    }
}

/// The first 256-color palette entry Claude's terminals reserve for
/// SuperGIT's colors. A program there that picks these indices itself (an
/// editor opened from Claude) gets SuperGIT's colors instead of xterm's.
const FIRST_SLOT: u8 = 100;

/// A color of the app that SuperGIT's Claude themes name, kept at palette
/// entry `FIRST_SLOT + slot` in Claude's terminals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Text,
    Background,
    Muted,
    Border,
    Panel,
    Hover,
    Selection,
    Blue,
    Magenta,
    Cyan,
    Success,
    Danger,
    Warning,
    Added,
    Removed,
    AddedDimmed,
    RemovedDimmed,
    AddedWord,
    RemovedWord,
}

impl Slot {
    const ALL: [Slot; 19] = [
        Slot::Text,
        Slot::Background,
        Slot::Muted,
        Slot::Border,
        Slot::Panel,
        Slot::Hover,
        Slot::Selection,
        Slot::Blue,
        Slot::Magenta,
        Slot::Cyan,
        Slot::Success,
        Slot::Danger,
        Slot::Warning,
        Slot::Added,
        Slot::Removed,
        Slot::AddedDimmed,
        Slot::RemovedDimmed,
        Slot::AddedWord,
        Slot::RemovedWord,
    ];

    fn index(self) -> u8 {
        FIRST_SLOT + self as u8
    }

    fn color(self, c: &ThemeColor) -> Rgb {
        let bg = rgb(c.background);
        // As the app's diff view: 12% of success/danger behind changed lines,
        // 30% behind the changed words.
        let added = blend(bg, c.success, 0.12);
        let removed = blend(bg, c.danger, 0.12);
        match self {
            Slot::Text => rgb(c.foreground),
            Slot::Background => bg,
            Slot::Muted => rgb(c.muted_foreground),
            Slot::Border => blend(bg, c.border, 1.),
            Slot::Panel => blend(bg, c.muted, 1.),
            Slot::Hover => blend(bg, c.list_hover, 1.),
            Slot::Selection => blend(bg, c.selection, 1.),
            Slot::Blue => rgb(c.blue),
            Slot::Magenta => rgb(c.magenta),
            Slot::Cyan => rgb(c.cyan),
            Slot::Success => rgb(c.success),
            Slot::Danger => rgb(c.danger),
            Slot::Warning => rgb(c.warning),
            Slot::Added => added,
            Slot::Removed => removed,
            Slot::AddedDimmed => blend(bg, c.success, 0.06),
            Slot::RemovedDimmed => blend(bg, c.danger, 0.06),
            Slot::AddedWord => blend(added, c.success, 0.3),
            Slot::RemovedWord => blend(removed, c.danger, 0.3),
        }
    }
}

/// Claude's theme keys in SuperGIT's colors.
const SLOT_KEYS: &[(&str, Slot)] = &[
    ("text", Slot::Text),
    ("inverseText", Slot::Background),
    ("inactive", Slot::Muted),
    ("inactiveShimmer", Slot::Text),
    ("subtle", Slot::Border),
    ("promptBorder", Slot::Muted),
    ("promptBorderShimmer", Slot::Text),
    ("permission", Slot::Blue),
    ("permissionShimmer", Slot::Blue),
    ("suggestion", Slot::Blue),
    ("remember", Slot::Blue),
    ("ide", Slot::Blue),
    ("briefLabelYou", Slot::Blue),
    ("rate_limit_fill", Slot::Blue),
    ("rate_limit_empty", Slot::Border),
    ("claudeBlue_FOR_SYSTEM_SPINNER", Slot::Blue),
    ("claudeBlueShimmer_FOR_SYSTEM_SPINNER", Slot::Blue),
    ("autoAccept", Slot::Magenta),
    ("autoAcceptShimmer", Slot::Magenta),
    ("skill", Slot::Magenta),
    ("merged", Slot::Magenta),
    ("effortUltra", Slot::Magenta),
    ("bashBorder", Slot::Magenta),
    ("planMode", Slot::Cyan),
    ("background", Slot::Cyan),
    ("success", Slot::Success),
    ("error", Slot::Danger),
    ("warning", Slot::Warning),
    ("warningShimmer", Slot::Warning),
    ("diffAdded", Slot::Added),
    ("diffRemoved", Slot::Removed),
    ("diffAddedDimmed", Slot::AddedDimmed),
    ("diffRemovedDimmed", Slot::RemovedDimmed),
    ("diffAddedWord", Slot::AddedWord),
    ("diffRemovedWord", Slot::RemovedWord),
    ("userMessageBackground", Slot::Panel),
    ("userMessageBackgroundHover", Slot::Hover),
    ("composerSidebarBackground", Slot::Panel),
    ("bashMessageBackgroundColor", Slot::Panel),
    ("memoryBackgroundColor", Slot::Panel),
    ("selectionBg", Slot::Selection),
];

/// Claude's own orange (its light and dark theme's), which the ANSI bases
/// would turn red. Mid tones, legible in either appearance.
const ORANGE_KEYS: &[(&str, &str, &str)] = &[
    ("claude", "#d77757", "#d77757"),
    ("claudeShimmer", "#f59575", "#eb9f7f"),
    ("clawd_body", "#d77757", "#d77757"),
    ("briefLabelClaude", "#d77757", "#d77757"),
    ("fastMode", "#ff6a00", "#ff7814"),
    ("fastModeShimmer", "#ff9632", "#ffa546"),
];

/// SuperGIT's Claude theme (`{name, base, overrides}`) for the appearance
/// Claude starts in. Only keys Claude knows are written.
fn claude_theme(dark: bool) -> Value {
    let mut overrides = Map::new();
    for &(key, slot) in SLOT_KEYS {
        overrides.insert(key.into(), format!("ansi256({})", slot.index()).into());
    }
    for &(key, light, dark_color) in ORANGE_KEYS {
        overrides.insert(key.into(), if dark { dark_color } else { light }.into());
    }
    json!({
        "name": format!("SuperGIT {}", if dark { "Dark" } else { "Light" }),
        "base": if dark { "dark-ansi" } else { "light-ansi" },
        "overrides": overrides,
    })
}

/// Where the plugin lives.
fn plugin_dir() -> Option<PathBuf> {
    Some(crate::settings::support_dir()?.join("claude-terminal/plugin"))
}

/// Write (or refresh) the theme plugin; return the arguments that make
/// `claude` use its theme for `dark` (the appearance it starts in), and
/// the palette its terminal needs then. Without the plugin (the files
/// cannot be written) Claude uses the user's own theme in a standard
/// palette.
pub fn claude_args(dark: bool) -> (Vec<String>, Palette) {
    let Ok(plugin) = write_plugin() else {
        return (Vec::new(), Palette::Standard);
    };
    let mode = if dark { "dark" } else { "light" };
    let settings = json!({ "theme": format!("custom:{PLUGIN}:{mode}") });
    (
        vec![
            "--plugin-dir".into(),
            plugin.display().to_string(),
            "--settings".into(),
            settings.to_string(),
        ],
        Palette::Claude { dark },
    )
}

fn write_plugin() -> anyhow::Result<PathBuf> {
    let plugin = plugin_dir().ok_or_else(|| anyhow::anyhow!("no support directory"))?;
    std::fs::create_dir_all(plugin.join(".claude-plugin"))?;
    std::fs::create_dir_all(plugin.join("themes"))?;
    write_if_changed(
        &plugin.join(".claude-plugin/plugin.json"),
        &json!({
            "name": PLUGIN,
            "version": crate::updates::running_version(),
            "description": "SuperGIT's colors for Claude Code in its embedded terminal",
            "license": "MIT",
        }),
    )?;
    write_if_changed(&plugin.join("themes/light.json"), &claude_theme(false))?;
    write_if_changed(&plugin.join("themes/dark.json"), &claude_theme(true))?;
    Ok(plugin)
}

fn write_if_changed(path: &std::path::Path, value: &Value) -> anyhow::Result<()> {
    let text = serde_json::to_string_pretty(value)?;
    if std::fs::read_to_string(path).ok().as_deref() != Some(text.as_str()) {
        std::fs::write(path, text)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{FIRST_SLOT, Palette, Rgb, Slot, ThemeColor, claude_theme, colors_for};

    fn luma(c: Rgb) -> u32 {
        u32::from(c.r) + u32::from(c.g) + u32::from(c.b)
    }

    #[test]
    fn claude_themes_use_only_known_keys_and_palette_slots() {
        for dark in [false, true] {
            let theme = claude_theme(dark);
            assert_eq!(theme["base"], if dark { "dark-ansi" } else { "light-ansi" });
            for (key, value) in theme["overrides"].as_object().unwrap() {
                assert!(KNOWN_KEYS.contains(&key.as_str()), "unknown key {key}");
                let v = value.as_str().unwrap();
                let slot = v
                    .strip_prefix("ansi256(")
                    .and_then(|v| v.strip_suffix(')'))
                    .map(|n| n.parse::<u8>().unwrap());
                match slot {
                    Some(n) => assert!(
                        Slot::ALL.iter().any(|slot| slot.index() == n),
                        "{key}: {v} is no slot"
                    ),
                    None => assert!(v.len() == 7 && v.starts_with('#'), "{key}: {v}"),
                }
            }
        }
    }

    #[test]
    fn slots_are_distinct_and_past_the_ansi_colors() {
        let indices: Vec<u8> = Slot::ALL.iter().map(|slot| slot.index()).collect();
        assert_eq!(indices.first(), Some(&FIRST_SLOT));
        assert!(indices.windows(2).all(|pair| pair[1] == pair[0] + 1));
        assert!(*indices.last().unwrap() < 232, "the grayscale ramp stays");
        // Only Claude's terminals reserve them.
        let colors = ThemeColor::dark();
        assert!(
            colors_for(&colors, true, Palette::Standard)
                .palette
                .is_empty()
        );
        let claude = colors_for(&colors, true, Palette::Claude { dark: true });
        assert_eq!(claude.palette.len(), Slot::ALL.len());
    }

    #[test]
    fn slots_follow_the_app_theme() {
        let (light, dark) = (ThemeColor::light(), ThemeColor::dark());
        for slot in [Slot::Text, Slot::Background, Slot::Added, Slot::Removed] {
            assert_ne!(slot.color(&light), slot.color(&dark), "{slot:?}");
        }
        // Changed lines are tinted backgrounds, darker in the dark theme.
        assert!(luma(Slot::Added.color(&dark)) < luma(Slot::Added.color(&light)));
    }

    #[test]
    fn terminal_neutrals_keep_their_roles() {
        for (colors, dark) in [(ThemeColor::light(), false), (ThemeColor::dark(), true)] {
            let c = colors_for(&colors, dark, Palette::Standard);
            // Black darker than white, in both appearances.
            assert!(luma(c.ansi[0]) < luma(c.ansi[7]));
            assert!(luma(c.ansi[8]) < luma(c.ansi[15]) || !dark);
            assert_eq!(c.dark, dark);
        }
    }

    #[test]
    fn claude_keeps_the_neutrals_of_the_appearance_it_started_in() {
        // Started dark, now light: white (its diffs' code) is dark text.
        let light = ThemeColor::light();
        let c = colors_for(&light, false, Palette::Claude { dark: true });
        assert!(luma(c.ansi[7]) < luma(c.background));
        assert_eq!(c.ansi[15], c.foreground);
        assert!(!c.dark);
        // Started light, now dark: black (its text) is light.
        let dark = ThemeColor::dark();
        let c = colors_for(&dark, true, Palette::Claude { dark: false });
        assert_eq!(c.ansi[0], c.foreground);
        assert!(luma(c.ansi[7]) < luma(c.foreground));
    }

    /// Claude Code 2.1's theme keys (overrides of unknown keys are ignored).
    const KNOWN_KEYS: &[&str] = &[
        "autoAccept",
        "autoAcceptShimmer",
        "skill",
        "bashBorder",
        "claude",
        "claudeShimmer",
        "claudeBlue_FOR_SYSTEM_SPINNER",
        "claudeBlueShimmer_FOR_SYSTEM_SPINNER",
        "permission",
        "permissionShimmer",
        "planMode",
        "ide",
        "promptBorder",
        "promptBorderShimmer",
        "text",
        "inverseText",
        "inactive",
        "inactiveShimmer",
        "subtle",
        "suggestion",
        "remember",
        "background",
        "success",
        "error",
        "warning",
        "merged",
        "warningShimmer",
        "diffAdded",
        "diffRemoved",
        "diffAddedDimmed",
        "diffRemovedDimmed",
        "diffAddedWord",
        "diffRemovedWord",
        "clawd_body",
        "userMessageBackground",
        "userMessageBackgroundHover",
        "composerSidebarBackground",
        "selectionBg",
        "bashMessageBackgroundColor",
        "memoryBackgroundColor",
        "rate_limit_fill",
        "rate_limit_empty",
        "fastMode",
        "fastModeShimmer",
        "effortUltra",
        "briefLabelYou",
        "briefLabelClaude",
    ];
}
