//! Vim mode in the chat's text box (Settings ▸ Agents, `settings.json`
//! `vim_mode`). Keys for a focused composer reach `crate::vim` before key
//! bindings and the text box see them (a keystroke interceptor, as the
//! text box's own cursor blink uses); what vim does comes back as one edit,
//! a selection and the text box's own undo or redo.

use gpui_kit::component::input::{Redo, Undo};

use super::*;
use crate::vim::{Buffer, History, Key, Mode, Outcome, Register};

/// Whether vim mode is on, and the register every composer shares.
#[derive(Default)]
struct VimKeys {
    enabled: bool,
    register: Register,
}

impl Global for VimKeys {}

/// Read the setting; call once at startup.
pub fn init(cx: &mut App) {
    cx.set_global(VimKeys {
        enabled: crate::settings::load().vim_mode,
        register: Register::default(),
    });
}

pub fn enabled(cx: &App) -> bool {
    cx.try_global::<VimKeys>().is_some_and(|keys| keys.enabled)
}

/// Turn vim mode on or off, in every composer, and save it.
pub fn set_enabled(on: bool, cx: &mut App) {
    if enabled(cx) == on {
        return;
    }
    let mut settings = crate::settings::load();
    settings.vim_mode = on;
    crate::settings::save(&settings);
    cx.default_global::<VimKeys>().enabled = on;
    cx.refresh_windows();
}

/// Send the keys typed into `input` through the chat's vim while vim mode
/// is on.
pub(super) fn intercept(
    input: &Entity<TextareaState>,
    cx: &mut Context<ChatSession>,
) -> Subscription {
    let focus = input.focus_handle(cx);
    let chat = cx.weak_entity();
    let input = input.downgrade();
    cx.intercept_keystrokes(move |event, window, cx| {
        if !enabled(cx) || !focus.is_focused(window) {
            return;
        }
        let Some(key) = key_of(&event.keystroke) else {
            return;
        };
        let (Some(input), Some(chat)) = (input.upgrade(), chat.upgrade()) else {
            return;
        };
        // Keys composing a character belong to the input method.
        if input.update(cx, |input, cx| {
            input.marked_text_range(window, cx).is_some()
        }) {
            return;
        }
        let state = input.read(cx);
        let text = state.value();
        let buffer = Buffer {
            text: &text,
            selection: state.selected_range(),
            reversed: state.is_selection_reversed(),
        };
        let mut register = std::mem::take(&mut cx.default_global::<VimKeys>().register);
        let outcome = chat.update(cx, |chat, cx| {
            let before = chat.vim.mode();
            let outcome = chat.vim.key(key, &buffer, &mut register);
            if chat.vim.mode() != before {
                cx.notify();
            }
            outcome
        });
        cx.default_global::<VimKeys>().register = register;
        if outcome.consumed {
            cx.stop_propagation();
            apply(outcome, &input, &focus, window, cx);
        }
    })
}

/// Make vim's change in the text box.
fn apply(
    outcome: Outcome,
    input: &Entity<TextareaState>,
    focus: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) {
    input.update(cx, |input, cx| {
        if let Some((range, text)) = outcome.edit {
            input.set_selected_range(range, cx);
            input.replace(text, window, cx);
        }
        if let Some((range, reversed)) = outcome.selection {
            input.set_selected_range_with_direction(range, reversed, cx);
        }
    });
    let Some(history) = outcome.history else {
        return;
    };
    let (action, times): (&dyn Action, usize) = match history {
        History::Undo(times) => (&Undo, times),
        History::Redo(times) => (&Redo, times),
    };
    for _ in 0..times {
        focus.dispatch_action(action, window, cx);
    }
    // The text box selects what came back; Normal mode has a caret.
    input.update(cx, |input, cx| {
        let start = input.selected_range().start;
        input.set_selected_range(start..start, cx);
    });
}

/// The key vim reads, if it reads this one: shortcuts with Command (Super),
/// Fn and most Control chords stay the app's and the text box's.
fn key_of(keystroke: &Keystroke) -> Option<Key> {
    let modifiers = &keystroke.modifiers;
    if modifiers.platform || modifiers.function {
        return None;
    }
    let key = keystroke.key.as_str();
    if modifiers.control {
        return match key {
            "r" => Some(Key::Redo),
            "[" => Some(Key::Escape),
            _ => None,
        };
    }
    let plain = !modifiers.shift && !modifiers.alt;
    Some(match key {
        "escape" => Key::Escape,
        // Shift-Enter would start a new line: Normal mode keeps it out.
        "enter" if plain => Key::Enter,
        "backspace" if plain => Key::Backspace,
        "delete" if plain => Key::Char('x'),
        "left" if plain => Key::Left,
        "right" if plain => Key::Right,
        "up" if plain => Key::Up,
        "down" if plain => Key::Down,
        // Moving and selecting with them stays the text box's; vim follows.
        "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" => {
            return None;
        }
        "enter" | "backspace" | "delete" | "tab" => Key::Other,
        _ => {
            let mut typed = keystroke.key_char.as_deref()?.chars();
            let (Some(typed), None) = (typed.next(), typed.next()) else {
                return Some(Key::Other);
            };
            if modifiers.alt {
                return Some(Key::Other);
            }
            if typed.is_ascii() {
                return Some(Key::Char(typed));
            }
            // Another layout: the key as on the US layout, which is what
            // GPUI reports for layouts without Latin letters (macOS).
            let mut chars = key.chars();
            match (chars.next(), chars.next()) {
                (Some(on_key), None) if on_key.is_ascii_graphic() => Key::Layout {
                    typed,
                    key: if modifiers.shift {
                        on_key.to_ascii_uppercase()
                    } else {
                        on_key
                    },
                },
                _ => Key::Char(typed),
            }
        }
    })
}

impl ChatSession {
    /// Vim's mode, shown under the text box while vim mode is on.
    pub(super) fn render_vim_mode(&self, cx: &App) -> Option<AnyElement> {
        if !enabled(cx) {
            return None;
        }
        let theme = cx.theme();
        let mode = self.vim.mode();
        Some(
            div()
                .id("vim-mode")
                .flex_none()
                .pl_2()
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .text_color(if mode == Mode::Insert {
                    theme.muted_foreground
                } else {
                    theme.foreground
                })
                .child(mode.label())
                .tooltip(|window, cx| {
                    Tooltip::new(
                        "Vim mode: Escape for Normal mode, i or a to type; \
                         Settings ▸ Agents turns it off",
                    )
                    .build(window, cx)
                })
                .tooltip_show_delay(crate::TOOLTIP_DELAY)
                .into_any_element(),
        )
    }
}

#[cfg(feature = "screenshot")]
impl ChatSession {
    /// Vim's mode and the composer as the vim tests write it: `|` the caret,
    /// `[…]` a selection (`SUPERGIT_DEBUG_KEYS`).
    pub fn debug_composer(&self, cx: &App) -> String {
        let input = self.input.read(cx);
        let text = input.value();
        let range = input.selected_range();
        let part = |range: std::ops::Range<usize>| text.get(range).unwrap_or_default();
        let shown = if range.is_empty() {
            format!("{}|{}", part(0..range.start), part(range.start..text.len()))
        } else {
            format!(
                "{}[{}]{}",
                part(0..range.start),
                part(range.clone()),
                part(range.end..text.len())
            )
        };
        format!("{} {shown:?}", self.vim.mode().label())
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's `test` attribute would come with it.
    use super::{Key, key_of};
    use gpui_kit::{Keystroke, Modifiers};

    fn stroke(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.to_string(),
            key_char: key_char.map(str::to_string),
        }
    }

    #[test]
    fn keys_as_vim_reads_them() {
        let none = Modifiers::default();
        let shift = Modifiers::shift();
        assert_eq!(key_of(&stroke("d", Some("d"), none)), Some(Key::Char('d')));
        assert_eq!(key_of(&stroke("a", Some("A"), shift)), Some(Key::Char('A')));
        assert_eq!(
            key_of(&stroke("space", Some(" "), none)),
            Some(Key::Char(' '))
        );
        assert_eq!(key_of(&stroke("escape", None, none)), Some(Key::Escape));
        assert_eq!(key_of(&stroke("enter", Some("\n"), none)), Some(Key::Enter));
        assert_eq!(
            key_of(&stroke("enter", Some("\n"), shift)),
            Some(Key::Other)
        );
        assert_eq!(key_of(&stroke("tab", Some("\t"), none)), Some(Key::Other));
        assert_eq!(
            key_of(&stroke("backspace", None, none)),
            Some(Key::Backspace)
        );
        assert_eq!(key_of(&stroke("left", None, none)), Some(Key::Left));
        // Selecting and moving with modifiers stays the text box's.
        assert_eq!(key_of(&stroke("left", None, shift)), None);
        assert_eq!(key_of(&stroke("home", None, none)), None);
        // Shortcuts stay the app's; Ctrl-R is redo, Ctrl-[ Escape.
        assert_eq!(key_of(&stroke("z", None, Modifiers::command())), None);
        assert_eq!(
            key_of(&stroke("r", None, Modifiers::control())),
            Some(Key::Redo)
        );
        assert_eq!(
            key_of(&stroke("[", None, Modifiers::control())),
            Some(Key::Escape)
        );
        assert_eq!(key_of(&stroke("a", None, Modifiers::control())), None);
        // Option's characters would type: Normal mode keeps them out.
        assert_eq!(
            key_of(&stroke("e", Some("´"), Modifiers::alt())),
            Some(Key::Other)
        );
        // The Russian layout: macOS reports the key as on the US layout.
        assert_eq!(
            key_of(&stroke("d", Some("в"), none)),
            Some(Key::Layout {
                typed: 'в',
                key: 'd'
            })
        );
        assert_eq!(
            key_of(&stroke("d", Some("В"), shift)),
            Some(Key::Layout {
                typed: 'В',
                key: 'D'
            })
        );
        assert_eq!(
            key_of(&stroke(".", Some("ю"), none)),
            Some(Key::Layout {
                typed: 'ю',
                key: '.'
            })
        );
        // A key with no Latin counterpart types as itself.
        assert_eq!(key_of(&stroke("ф", Some("ф"), none)), Some(Key::Char('ф')));
    }
}
