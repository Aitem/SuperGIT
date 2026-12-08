//! Groups of worktrees in the sidebar tree ("Review pending", "In
//! progress"): made from a project's or a worktree's menu, filled by
//! dragging worktrees onto them or with Move to Group, folded by a click on
//! their header, renamed in place, reordered by dragging their headers.
//! The tree draws a project's worktrees in no group under its row, then its
//! groups, then Completed: a completed worktree leaves its group's rows for
//! Completed and comes back when it is active again. Saved per repository
//! (`RepositoryView::groups`), also for projects that are not open.

use super::*;

/// A worktree row being dragged.
#[derive(Clone)]
pub(super) struct DraggedWorktree {
    pub root: PathBuf,
    pub path: PathBuf,
    /// The group it is in now: its own drops nowhere new.
    pub group: Option<u64>,
    pub name: SharedString,
}

/// A group's header being dragged, to put the group elsewhere.
#[derive(Clone)]
pub(super) struct DraggedGroup {
    pub root: PathBuf,
    pub id: u64,
    pub name: SharedString,
}

/// What follows the pointer during a drag: the row's name.
pub(super) struct DragChip {
    icon: Option<IconName>,
    label: SharedString,
}

/// A worktree's chip: its type icon and name.
pub(super) fn drag_chip(drag: &DraggedWorktree, cx: &mut App) -> Entity<DragChip> {
    cx.new(|_| DragChip {
        icon: Some(IconName::GitBranch),
        label: drag.name.clone(),
    })
}

impl Render for DragChip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .h(px(28.))
            .max_w(px(280.))
            .px_2()
            .gap_1p5()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_md()
            .text_sm()
            .text_color(theme.popover_foreground)
            .when_some(self.icon, |chip, icon| {
                chip.child(Icon::new(icon).xsmall().text_color(theme.muted_foreground))
            })
            .child(div().min_w_0().truncate().child(self.label.clone()))
    }
}

/// A group's header in the tree: what it shows and where it stands.
pub(super) struct GroupHeader<'a> {
    pub root: &'a Path,
    /// Its place among the project's groups (element ids).
    pub ix: usize,
    pub group: &'a WorktreeGroup,
    /// Its worktrees on screen (completed ones show under Completed).
    pub count: usize,
    /// The most urgent agent signal of its worktrees, shown while folded.
    pub signal: Option<Signal>,
    pub first: bool,
    pub last: bool,
}

impl SuperGitApp {
    /// A new group in `root`'s tree, holding `worktree` if one is given;
    /// its name a field at once.
    pub(in crate::app) fn new_group(
        &mut self,
        root: PathBuf,
        worktree: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.change_view(&root, cx, |view| view.add_group(worktree.as_deref()));
        // It shows in the unfolded tree.
        self.persisted.projects.set_folded(&root, false);
        self.start_group_rename(root, id, window, cx);
    }

    /// Put a worktree of `root` into group `id`, or into none.
    pub(in crate::app) fn move_worktree_to_group(
        &mut self,
        root: &Path,
        path: &Path,
        id: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if self.view_of(root).group_of(path) != id {
            self.change_view(root, cx, |view| view.move_to_group(path, id));
        }
    }

    /// Remove a group; its worktrees stay, in no group.
    pub(in crate::app) fn delete_group(&mut self, root: &Path, id: u64, cx: &mut Context<Self>) {
        if let Some(group) = self.change_view(root, cx, |view| view.delete_group(id)) {
            self.flash(
                format!(
                    "Deleted the group “{}”: its worktrees are under the project again",
                    group.name
                ),
                false,
                cx,
            );
        }
    }

    pub(in crate::app) fn step_group(
        &mut self,
        root: &Path,
        id: u64,
        step: isize,
        cx: &mut Context<Self>,
    ) {
        self.change_view(root, cx, |view| view.step_group(id, step));
    }

    fn toggle_group_fold(&mut self, root: &Path, id: u64, cx: &mut Context<Self>) {
        let folded = self
            .view_of(root)
            .group(id)
            .is_some_and(|group| group.folded);
        self.change_view(root, cx, |view| view.set_group_folded(id, !folded));
    }

    /// The top of a project's tree (its row, the main checkout's
    /// conversations, the worktrees in no group): a worktree dropped there
    /// leaves its group.
    pub(super) fn ungroup_drop_target(
        &self,
        section: Stateful<Div>,
        root: &Path,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let accepts = root.to_path_buf();
        let drop_bg = cx.theme().drop_target;
        section
            .can_drop(move |value, _, _| {
                value
                    .downcast_ref::<DraggedWorktree>()
                    .is_some_and(|drag| drag.root == accepts && drag.group.is_some())
            })
            .drag_over::<DraggedWorktree>(move |style, _, _, _| style.bg(drop_bg))
            .on_drop(cx.listener(|this, drag: &DraggedWorktree, _, cx| {
                this.move_worktree_to_group(&drag.root, &drag.path, None, cx)
            }))
    }

    /// A group: its header, then (unfolded) `rows`, its worktrees and their
    /// conversations. A worktree dropped anywhere on it joins it; another
    /// group's header dropped on it takes its place.
    pub(super) fn render_group_section(
        &self,
        header: GroupHeader<'_>,
        rows: Vec<AnyElement>,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = header.group.id;
        let folded = header.group.folded;
        let empty = header.count == 0;
        let accepts = header.root.to_path_buf();
        let drop_bg = theme.drop_target;
        let drop_root = header.root.to_path_buf();
        let header_row = self.render_group_header(header, theme, cx);
        v_flex()
            .id(("group", id))
            .child(header_row)
            .when(!folded, |section| {
                section.children(rows).when(empty, |section| {
                    section.child(
                        div()
                            .h(px(AGENT_ROW))
                            .flex()
                            .items_center()
                            // Where its worktrees' conversations start.
                            .pl(px(Place::Grouped(id).agent_indent()))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Drag worktrees here"),
                    )
                })
            })
            .can_drop(move |value, _, _| {
                if let Some(drag) = value.downcast_ref::<DraggedWorktree>() {
                    drag.root == accepts && drag.group != Some(id)
                } else if let Some(drag) = value.downcast_ref::<DraggedGroup>() {
                    drag.root == accepts && drag.id != id
                } else {
                    false
                }
            })
            .drag_over::<DraggedWorktree>(move |style, _, _, _| style.bg(drop_bg))
            .drag_over::<DraggedGroup>(move |style, _, _, _| style.bg(drop_bg))
            .on_drop(cx.listener(move |this, drag: &DraggedWorktree, _, cx| {
                this.move_worktree_to_group(&drag.root, &drag.path, Some(id), cx)
            }))
            .on_drop(cx.listener(move |this, drag: &DraggedGroup, _, cx| {
                let dragged = drag.id;
                this.change_view(&drop_root, cx, |view| view.move_group_to(dragged, id));
            }))
            .into_any_element()
    }

    /// The group's row: a chevron in the signals' place (as Completed's),
    /// its name and how many worktrees it holds; folded, the most urgent
    /// signal of its worktrees at the right. A click folds or unfolds it.
    fn render_group_header(
        &self,
        header: GroupHeader<'_>,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let GroupHeader {
            root,
            ix,
            group,
            count,
            signal,
            first,
            last,
        } = header;
        let id = group.id;
        let folded = group.folded;
        let name: SharedString = group.name.clone().into();
        let field = self.group_rename_field(root, id, cx);
        let renaming = field.is_some();
        let tooltip: SharedString = format!(
            "{name}\nClick to {} its worktrees; drag it to reorder the groups",
            if folded { "show" } else { "hide" }
        )
        .into();
        let drag = DraggedGroup {
            root: root.to_path_buf(),
            id,
            name: name.clone(),
        };
        let fold_root = root.to_path_buf();
        let row =
            h_flex()
                .id(("group-header", ix))
                .h(px(WORKTREE_ROW))
                .flex_none()
                .pl(px(WORKTREE_INDENT))
                .pr(px(ROW_END))
                .gap_1()
                .cursor_pointer()
                .text_xs()
                .hover(|el| el.bg(theme.list_hover))
                .when(!renaming, |row| {
                    row.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                        .tooltip_show_delay(crate::TOOLTIP_DELAY)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_group_fold(&fold_root, id, cx)
                        }))
                        .on_drag(drag, |drag, _, _, cx| {
                            cx.new(|_| DragChip {
                                icon: None,
                                label: drag.name.clone(),
                            })
                        })
                })
                .child(
                    // In the signals' place: the name starts level with the
                    // worktrees' names.
                    div()
                        .flex_none()
                        .w(px(SIGNAL_CELL))
                        .flex()
                        .justify_center()
                        .child(
                            Icon::new(if folded {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .small()
                            .text_color(theme.muted_foreground),
                        ),
                )
                .child(field.unwrap_or_else(|| {
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.sidebar_foreground)
                                .child(name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_color(theme.muted_foreground)
                                .child(format!("· {count}")),
                        )
                        .into_any_element()
                }))
                .when(folded && signal.is_some(), |row| {
                    row.child(self.render_signal(("group-signal", ix), signal, root, theme, cx))
                });
        self.group_menu(row, root, id, first, last, cx)
    }
}
