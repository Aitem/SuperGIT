//! Find in rendered Markdown (`MOD-f`): a bar over the text with a query
//! field (the match count inside it), previous / next and close. Every
//! match is marked, the current one as the editor marks its own (the
//! selection's color; the others in a paler one), and scrolled into view.
//! Return steps to the next match, Shift-Return to the previous, Escape
//! closes the bar. Matching ignores case. The text searched is the
//! rendered one (what plain copy gives), so `**bold**` is found as
//! `bold`.
//!
//! The code view (and Markdown or CSV shown as source) has the editor's
//! own search; the bar's button opens that one there.

use std::ops::Range;

use gpui_kit::component::input::{Escape, InputEvent, InputState, Search};
use gpui_kit::component::text::{RangeHighlight, RenderedText};

use super::*;

/// The key context of the rendered Markdown and its find bar.
pub(crate) const MARKDOWN_KEY_CONTEXT: &str = "FilesMarkdown";

actions!(
    supergit,
    [
        /// Find in the shown file (`MOD-f` in rendered Markdown).
        FindInFile,
        /// Close the find bar over rendered Markdown (Escape).
        CloseFindInFile
    ]
);

pub(super) struct Find {
    pub(super) input: Entity<InputState>,
    pub(super) open: bool,
    /// Byte ranges of the rendered text, in its order.
    matches: Vec<Range<usize>>,
    current: Option<usize>,
    /// The rendered text and query `matches` were found for.
    searched: Option<(RenderedText, String)>,
    /// `SUPERGIT_DEBUG_FILE_FIND_NEXT`: steps to take once there are
    /// matches.
    #[cfg(feature = "screenshot")]
    debug_steps: Option<usize>,
}

impl Find {
    /// The query field; the rendered Markdown it searches is
    /// `Browser::markdown`, observed by the caller.
    pub(super) fn new(window: &mut Window, cx: &mut Context<SuperGitApp>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in file"));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.refresh_find(true, cx),
            InputEvent::PressEnter { shift, .. } => this.step_find(!*shift, cx),
            _ => {}
        })
        .detach();
        Self {
            input,
            open: false,
            matches: Vec::new(),
            current: None,
            searched: None,
            #[cfg(feature = "screenshot")]
            debug_steps: None,
        }
    }

    /// "3 of 12", "No matches", or nothing while the query is empty.
    fn count(&self, query_empty: bool) -> Option<String> {
        match self.current {
            _ if query_empty => None,
            Some(current) => Some(format!("{} of {}", current + 1, self.matches.len())),
            None => Some("No matches".into()),
        }
    }
}

impl SuperGitApp {
    /// The rendered Markdown changed (a parse landed: another file, or this
    /// one read again): search it again, keeping the current match's place.
    pub(super) fn observe_markdown(&mut self, cx: &mut Context<Self>) {
        self.refresh_find(false, cx);
    }

    /// `MOD-f` or the bar's button: in rendered Markdown the find bar opens
    /// (or takes the focus again, its query selected); in code the editor's
    /// own search does.
    pub(super) fn find_in_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.markdown_rendered() {
            let focus = self.browser.editor.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            window.dispatch_action(Box::new(Search), cx);
            return;
        }
        self.browser.find.open = true;
        self.browser.find.input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.refresh_find(true, cx);
        cx.notify();
    }

    /// Escape or the bar's close: the marks go, the text takes the focus.
    pub(super) fn close_find_in_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.browser.find.open {
            cx.propagate();
            return;
        }
        self.browser.find.open = false;
        self.refresh_find(false, cx);
        let focus = self.browser.markdown.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Whether the shown file is Markdown shown rendered: what the find bar
    /// searches.
    pub(super) fn markdown_rendered(&self) -> bool {
        let Some(shown) = &self.browser.shown else {
            return false;
        };
        let read = self.shown_read().read;
        let text = matches!(
            read.as_deref(),
            Some(Read {
                content: Content::Text { text, table: None, .. },
                ..
            }) if !text.is_empty()
        );
        text && Preview::of(&shown.path) == Some(Preview::Markdown)
            && !self.browser.source
            && !self.blame_shown(read.as_deref())
    }

    /// Finds the query in the rendered text again when either changed, and
    /// marks the matches. `reveal`: the query changed, so the first match
    /// at or after the old current one is current and scrolled to. A
    /// query typed before the file's text was parsed is revealed once it
    /// is.
    fn refresh_find(&mut self, reveal: bool, cx: &mut Context<Self>) {
        let find = &mut self.browser.find;
        let query = if find.open {
            find.input.read(cx).value().to_string()
        } else {
            String::new()
        };
        let text = self.browser.markdown.read(cx).rendered_text();
        if find
            .searched
            .as_ref()
            .is_some_and(|(searched, q)| *searched == text && *q == query)
        {
            return;
        }
        let reveal = reveal
            || find
                .searched
                .as_ref()
                .is_none_or(|(searched, _)| searched.is_empty());
        let from = find
            .current
            .and_then(|current| find.matches.get(current))
            .map_or(0, |range| range.start);
        find.matches = find_all(text.as_str(), &query);
        find.current = find
            .matches
            .iter()
            .position(|range| range.start >= from)
            .or((!find.matches.is_empty()).then_some(0));
        find.searched = Some((text, query));
        #[cfg(feature = "screenshot")]
        if !find.matches.is_empty()
            && let Some(steps) = find.debug_steps.take()
        {
            find.current = Some(steps % find.matches.len());
        }
        self.mark_matches(reveal, cx);
    }

    /// Return / Shift-Return, the bar's arrows: the next or previous match,
    /// round the ends.
    pub(super) fn step_find(&mut self, forward: bool, cx: &mut Context<Self>) {
        let find = &mut self.browser.find;
        let (Some(current), len) = (find.current, find.matches.len()) else {
            return;
        };
        find.current = Some(if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        });
        self.mark_matches(true, cx);
        cx.notify();
    }

    fn mark_matches(&mut self, reveal: bool, cx: &mut Context<Self>) {
        let selection = cx.theme().selection;
        let other = Hsla {
            s: 0.1,
            ..selection
        };
        let find = &self.browser.find;
        let highlights: Vec<_> = find
            .matches
            .iter()
            .enumerate()
            .map(|(ix, range)| {
                let color = if Some(ix) == find.current {
                    selection
                } else {
                    other
                };
                RangeHighlight::new(range.clone(), color)
            })
            .collect();
        let current = find
            .current
            .and_then(|current| find.matches.get(current))
            .cloned();
        self.browser.markdown.update(cx, |state, cx| {
            // The ranges come from this state's current text: they fit.
            let _ = state.set_range_highlights(highlights, cx);
            if reveal && let Some(range) = current {
                let _ = state.reveal_range(range, cx);
            }
        });
        cx.notify();
    }

    /// The rendered Markdown (`TextView` over `Browser::markdown`) under
    /// its find bar while that is open.
    pub(super) fn render_markdown(
        &mut self,
        path: &str,
        id: ReadId,
        text: &SharedString,
        base: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(worktree) = self.browser.shown.as_ref().map(|s| s.worktree.clone()) else {
            return div().into_any_element();
        };
        let key = (worktree, path.to_string(), id);
        if self.browser.in_markdown.as_ref() != Some(&key) {
            self.browser
                .markdown
                .update(cx, |state, cx| state.set_text(text, cx));
            self.browser.in_markdown = Some(key);
        }
        #[cfg(feature = "screenshot")]
        self.debug_find_once(window, cx);
        #[cfg(not(feature = "screenshot"))]
        let _ = window;
        v_flex()
            .size_full()
            .key_context(MARKDOWN_KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &FindInFile, window, cx| {
                this.find_in_file(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseFindInFile, window, cx| {
                this.close_find_in_file(window, cx);
            }))
            // The query field's Escape, which it passes on.
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_find_in_file(window, cx);
            }))
            .when(self.browser.find.open, |column| {
                column.child(self.render_find_bar(cx))
            })
            .child(
                div().flex_1().min_h_0().px_4().py_3().child(
                    TextView::new(&self.browser.markdown)
                        .selectable(true)
                        .scrollable(true)
                        .image_source(move |uri| markdown_image(&base, uri))
                        .size_full(),
                ),
            )
            .into_any_element()
    }

    /// `SUPERGIT_DEBUG_FILE_FIND=<query>` (screenshot builds, with
    /// `SUPERGIT_DEBUG_FILE` naming a Markdown file): opens the find bar
    /// with that query; `SUPERGIT_DEBUG_FILE_FIND_NEXT=<n>` then steps to
    /// the next match that many times.
    #[cfg(feature = "screenshot")]
    fn debug_find_once(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let Some(query) = std::env::var("SUPERGIT_DEBUG_FILE_FIND")
            .ok()
            .filter(|query| !query.is_empty())
        else {
            return;
        };
        if DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        self.browser.find.open = true;
        self.browser
            .find
            .input
            .update(cx, |input, cx| input.set_value(query, window, cx));
        self.browser.find.debug_steps = std::env::var("SUPERGIT_DEBUG_FILE_FIND_NEXT")
            .ok()
            .and_then(|steps| steps.parse::<usize>().ok());
        self.refresh_find(true, cx);
    }

    fn render_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let find = &self.browser.find;
        let query_empty = find.input.read(cx).value().is_empty();
        let count = find.count(query_empty);
        let none = find.current.is_none();
        let step = |id: &'static str, icon: IconName, forward: bool, tip: &'static str| {
            Button::new(id)
                .icon(icon)
                .xsmall()
                .ghost()
                .disabled(none)
                .tooltip(if none { "No match to go to" } else { tip })
                .on_click(cx.listener(move |this, _, _, cx| this.step_find(forward, cx)))
        };
        toolbar(&theme)
            .w_full()
            .gap_1()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&find.input)
                        .small()
                        .prefix(
                            Icon::new(IconName::Search)
                                .small()
                                .text_color(theme.muted_foreground),
                        )
                        // In the field: the bar keeps its height and the
                        // buttons their place.
                        .when_some(count, |input, count| {
                            input.suffix(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(count),
                            )
                        }),
                ),
            )
            .child(step(
                "find-previous",
                IconName::ChevronUp,
                false,
                "Previous match (shift-return)",
            ))
            .child(step(
                "find-next",
                IconName::ChevronDown,
                true,
                "Next match (return)",
            ))
            .child(
                Button::new("find-close")
                    .icon(IconName::Close)
                    .xsmall()
                    .ghost()
                    .tooltip("Close the find bar (escape)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_find_in_file(window, cx);
                    })),
            )
            .into_any_element()
    }
}

/// The non-overlapping places `needle` occurs in `haystack`, case ignored
/// (each character compared by its lowercase form), as byte ranges of
/// `haystack`. An empty needle is found nowhere.
fn find_all(haystack: &str, needle: &str) -> Vec<Range<usize>> {
    let needle: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut search_from = 0;
    for (start, _) in haystack.char_indices() {
        if start < search_from {
            continue;
        }
        let mut wanted = needle.iter();
        let mut end = None;
        for (offset, c) in haystack[start..].char_indices() {
            let mut matched = true;
            for lower in c.to_lowercase() {
                match wanted.next() {
                    Some(&want) if want == lower => {}
                    _ => {
                        matched = false;
                        break;
                    }
                }
            }
            if !matched {
                break;
            }
            if wanted.as_slice().is_empty() {
                end = Some(start + offset + c.len_utf8());
                break;
            }
        }
        if let Some(end) = end {
            found.push(start..end);
            search_from = end;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::find_all;

    #[test]
    fn finds_every_match_ignoring_case() {
        assert_eq!(
            find_all("REPL, repl and Repl", "repl"),
            [0..4, 6..10, 15..19]
        );
        assert_eq!(find_all("aaaa", "aa"), [0..2, 2..4]);
        assert!(find_all("anything", "").is_empty());
        assert!(find_all("short", "longer than it").is_empty());
    }

    #[test]
    fn ranges_are_bytes_of_the_text() {
        let text = "Ветка main, ВЕТКА";
        let found = find_all(text, "ветка");
        assert_eq!(found.len(), 2);
        assert_eq!(&text[found[0].clone()], "Ветка");
        assert_eq!(&text[found[1].clone()], "ВЕТКА");
    }
}
