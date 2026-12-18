//! The header of the file at a line diff's top, pinned there while the
//! file's rows scroll under it (`crate::sticky::DiffPin`). Drawn like
//! gpui-component's own file header, which it covers exactly.

use std::rc::Rc;

use super::*;
use crate::sticky::DiffPin;
use gpui_kit::base::StyledExt as _;

impl SuperGitApp {
    pub(super) fn diff_state(&self, list: FileList) -> &Entity<DiffState> {
        match list {
            FileList::Changes => &self.changes_diff,
            FileList::Commit => &self.commit_diff,
            FileList::Pull => &self.pulls.diff,
        }
    }

    pub(super) fn diff_pin(&self, list: FileList) -> &Rc<DiffPin> {
        &self.diff_pins[list as usize]
    }

    /// Code scrolled `list`'s diff to a line of `path`: that file is at
    /// the top, though its header may be far above.
    pub(super) fn diff_jumped_to(&self, list: FileList, path: &str, cx: &App) {
        let file = self
            .diff_state(list)
            .read(cx)
            .files()
            .iter()
            .position(|file| file.path().as_ref() == path);
        self.diff_pin(list).jumped_to(file);
    }

    /// The line diff's pinned header for its file `file`: the diff's own
    /// header row (`render_file_header` in gpui-component), with a line
    /// above as the headers after the first have, so it is laid out as
    /// tall as they are. A click on it goes back to the file's first row;
    /// its chevron folds the file, whose header then shows at the top.
    pub(super) fn render_pinned_diff_header(
        &self,
        list: FileList,
        file: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.diff_state(list).clone();
        let document = state.read(cx).files().get(file)?.clone();
        let theme = cx.theme();
        let path = document.path().clone();
        let collapsed = state.read(cx).is_file_collapsed(&path);
        let name: SharedString = match (document.original_path(), document.modified_path()) {
            (Some(old), Some(new)) if old != new => format!("{old} → {new}").into(),
            _ => path.clone(),
        };
        // gpui-component's words, as its header shows them.
        let status = match document.status() {
            DiffFileStatus::Added => Some("Added file"),
            DiffFileStatus::Deleted => Some("Deleted file"),
            DiffFileStatus::Renamed => Some("Renamed"),
            DiffFileStatus::Copied => Some("Copied"),
            DiffFileStatus::Conflicted => Some("Conflicts"),
            _ => None,
        };
        let statistics = !matches!(
            document.status(),
            DiffFileStatus::Unchanged | DiffFileStatus::Conflicted
        );
        let submodule = self
            .submodules(list)
            .iter()
            .any(|module| module.path == path.as_ref());
        let fold_state = state.clone();
        let fold_path = path.clone();
        let pin = self.diff_pin(list).clone();
        let chevron = Button::new("pinned-collapse-file")
            .ghost()
            .xsmall()
            .icon(if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            })
            .tooltip(if collapsed {
                "Show this file's changes"
            } else {
                "Fold this file's changes away"
            })
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                pin.forget();
                fold_state.update(cx, |state, cx| {
                    state.set_file_collapsed(&fold_path, !collapsed, cx);
                    state.scroll_to_file(&fold_path, cx);
                });
            });
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .gap_2()
                    .child(div().min_w_0().truncate().font_medium().child(name))
                    .when(submodule, |el| {
                        el.child(div().flex_shrink_0().child(crate::submodules::tag(theme)))
                    }),
            )
            .when(statistics, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!(
                            "+{} −{}",
                            document.additions(),
                            document.deletions()
                        )),
                )
            })
            .when_some(status, |el, status| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(status),
                )
            });
        Some(
            v_flex()
                .id("pinned-file-header")
                // Clicks are its own, not the rows' under it; the wheel
                // still scrolls the diff.
                .block_mouse_except_scroll()
                .w_full()
                .border_t_1()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.background)
                .text_color(theme.foreground)
                .text_sm()
                .cursor_pointer()
                .tooltip(|window, cx| {
                    Tooltip::new("Back to this file's first line").build(window, cx)
                })
                .tooltip_show_delay(crate::TOOLTIP_DELAY)
                .on_click(move |_, _, cx| {
                    state.update(cx, |state, cx| state.scroll_to_file(&path, cx));
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .pl_1()
                        .pr_3()
                        .py_1()
                        .gap_1()
                        .child(chevron)
                        .child(div().flex_1().min_w_0().child(content)),
                )
                .into_any_element(),
        )
    }
}
