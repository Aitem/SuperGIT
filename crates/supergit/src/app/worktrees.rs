//! Worktree organization and deletion (the cleanup preview and results).

use gpui_kit::component::text::TextView;

use super::*;

#[derive(Clone)]
struct CleanupTarget {
    path: PathBuf,
    branch: Option<String>,
    tip: Option<String>,
    /// Why nothing may delete it, not even Delete anyway.
    blocked: Option<String>,
    /// Local changes (from the last status): a normal delete refuses them.
    dirty: bool,
    /// An unsent conversation draft: a normal delete refuses it.
    draft: bool,
    /// What Git says a deletion would lose; `None` while it is checked.
    check: Option<Result<sg_git::CleanupCheck, String>>,
    plan: Option<sg_git::CleanupPlan>,
}

impl CleanupTarget {
    /// A normal delete may run: nothing in the way, nothing unsaved.
    fn deletable(&self) -> bool {
        self.blocked.is_none()
            && self.plan.is_some()
            && !self.dirty
            && !self.draft
            && !matches!(&self.check, Some(Ok(check)) if !check.unsaved.is_empty())
    }

    /// Delete anyway may run: only what is never deleted stops it.
    fn forceable(&self) -> bool {
        self.blocked.is_none() && self.plan.is_some()
    }

    /// Delete anyway would lose something a normal delete keeps.
    fn at_risk(&self) -> bool {
        self.dirty
            || self.draft
            || matches!(&self.check, Some(Ok(check)) if !check.is_safe())
            || matches!(&self.check, Some(Err(_)))
    }
}

/// One line of the results dialog.
#[derive(Clone)]
pub(super) struct CleanupResult {
    message: String,
    error: bool,
    /// A normal delete that stopped: Delete anyway may still remove it.
    retry: Option<sg_git::CleanupPlan>,
}

#[derive(Clone)]
pub(super) struct ObservedPr {
    identity: sg_git::WorktreeIdentity,
    path: PathBuf,
    branch: String,
    tip: String,
    repository: String,
    invalidated: bool,
}

pub(super) struct CleanupPreview {
    repository: PathBuf,
    targets: Vec<CleanupTarget>,
    previous_focus: Option<FocusHandle>,
    /// Runs `sg_git::cleanup_check` for the targets; dropped with the preview.
    _checks: Option<Task<()>>,
}

impl SuperGitApp {
    pub(super) fn toggle_auto_cleanup(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = &self.repo else {
            return;
        };
        let view = self
            .persisted
            .repositories
            .entry(repo.root.clone())
            .or_default();
        view.auto_cleanup = !view.auto_cleanup;
        self.observed_open_prs.clear();
        self.cleanup_attempted.clear();
        self.queue_persist(cx);
        self.observe_cleanup_prs(cx);
        cx.notify();
    }

    pub(super) fn observe_cleanup_prs(&mut self, cx: &mut Context<Self>) {
        if !self.repository_view().auto_cleanup || self.prs_error.is_some() {
            return;
        }
        let mut plans = Vec::new();
        let mut proof = Vec::new();
        for pr in &self.prs {
            let Some(info) = self
                .worktrees
                .iter()
                .find(|info| info.wt.branch.as_deref() == Some(pr.head_branch.as_str()))
            else {
                continue;
            };
            let Some(identity) = info.cleanup_identity.clone() else {
                continue;
            };
            let Some(tip) = info
                .status
                .as_ref()
                .ok()
                .and_then(|status| status.head_oid.clone())
            else {
                continue;
            };
            let Some(repository) = sg_github::pull_request_repository(pr) else {
                continue;
            };
            if matches!(pr.state, PrState::Open | PrState::Draft) {
                if tip != pr.head_oid
                    || pr
                        .head_repository
                        .as_deref()
                        .is_none_or(|head| !head.eq_ignore_ascii_case(&repository))
                    || pr
                        .created_at
                        .is_none_or(|created| !identity.predates(created))
                {
                    continue;
                }
                let invalidated = self.observed_open_prs.get(&pr.number).is_some_and(|old| {
                    old.invalidated
                        || old.path != info.wt.path
                        || old.branch != pr.head_branch
                        || old.repository != repository
                        || !old.identity.same_lifecycle(&identity)
                });
                self.observed_open_prs.insert(
                    pr.number,
                    ObservedPr {
                        identity,
                        path: info.wt.path.clone(),
                        branch: pr.head_branch.clone(),
                        tip,
                        repository,
                        invalidated,
                    },
                );
            } else if pr.state == PrState::Merged {
                let token = format!("{}:{}:{}", pr.number, tip, info.path().display());
                let eligible = self.observed_open_prs.get(&pr.number).is_some_and(|old| {
                    !old.invalidated
                        && old.path == info.wt.path
                        && old.branch == pr.head_branch
                        && old.repository == repository
                        && old.identity == identity
                        && old.tip == tip
                }) && self.selected.as_deref() != Some(info.path())
                    && self.is_completed(info, cx)
                    && !self.cleanup_attempted.contains(&token);
                if eligible {
                    let target = self.cleanup_target(info, cx);
                    if target.deletable()
                        && let Some(plan) = target.plan
                    {
                        plans.push(plan);
                        proof.push(pr.clone());
                    }
                }
            }
        }
        if plans.is_empty() || self.cleanup_task.is_some() || self.action_task.is_some() {
            return;
        }
        for (plan, pr) in plans.iter().zip(&proof) {
            self.cleanup_attempted.insert(format!(
                "{}:{}:{}",
                pr.number,
                plan.tip,
                plan.path.display()
            ));
        }
        self.begin_cleanup(plans, true, Some(proof), false, cx);
    }

    pub(super) fn toggle_cleanup_protection(&mut self, branch: &str, cx: &mut Context<Self>) {
        let Some(repo) = &self.repo else {
            return;
        };
        let view = self
            .persisted
            .repositories
            .entry(repo.root.clone())
            .or_default();
        if view.protected_branches.iter().any(|name| name == branch) {
            view.protected_branches.retain(|name| name != branch);
        } else {
            view.protected_branches.push(branch.to_string());
        }
        self.queue_persist(cx);
        cx.notify();
    }

    pub(super) fn cleanup_policy(&self, automatic: bool, force: bool) -> sg_git::CleanupPolicy {
        let view = self.repository_view();
        let mut protected = view.protected_branches.clone();
        protected.extend(
            self.worktrees
                .iter()
                .filter(|info| self.kept_active(info.path()))
                .filter_map(|info| info.wt.branch.clone()),
        );
        sg_git::CleanupPolicy {
            protected_branches: protected,
            base_branch: view.base_branch.clone(),
            automatic,
            force: force && !automatic,
        }
    }

    fn cleanup_target(&self, info: &WorktreeInfo, cx: &App) -> CleanupTarget {
        let plan = self
            .repo
            .as_ref()
            .zip(info.status.as_ref().ok())
            .zip(info.cleanup_identity.clone())
            .and_then(|((repo, status), identity)| {
                sg_git::CleanupPlan::snapshot(repo, &info.wt, status, identity).ok()
            });
        let blocked = if info.wt.is_main {
            Some("The main worktree is never deleted.")
        } else if info.wt.locked.is_some() {
            Some("The worktree is locked. Unlock it with `git worktree unlock` first.")
        } else if info.wt.prunable.is_some() || info.status.is_err() {
            Some("Its status could not be read. Refresh and try again.")
        } else if self.cleanup_paths.contains(info.path()) {
            Some("It is being deleted already.")
        } else if self.kept_active(info.path()) {
            Some("It is marked Keep Active. Unmark it first.")
        } else if info
            .wt
            .branch
            .as_ref()
            .is_some_and(|branch| self.repository_view().protected_branches.contains(branch))
        {
            Some("Its branch is protected.")
        } else if self.worktree_busy(info, cx) {
            Some("An agent is working here or waiting for your answer. Stop it first.")
        } else if plan.is_none() {
            Some("Git's records of it could not be read: its branch has no history (reflog), or it has no commit yet. Refresh and try again.")
        } else {
            None
        }
        .map(str::to_string);
        CleanupTarget {
            path: info.wt.path.clone(),
            branch: info.wt.branch.clone(),
            tip: info
                .status
                .as_ref()
                .ok()
                .and_then(|status| status.head_oid.clone()),
            blocked,
            dirty: info.status.as_ref().is_ok_and(|status| !status.is_clean()),
            draft: self.worktree_has_draft(info.path(), cx),
            check: None,
            plan,
        }
    }

    /// Delete what the preview lists: normally (`force` false: nothing
    /// unsaved is lost, a branch its base lacks commits of stays) or anyway.
    pub(super) fn confirm_cleanup(
        &mut self,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = &self.cleanup_preview else {
            return;
        };
        if self
            .repo
            .as_ref()
            .is_none_or(|repo| repo.root != preview.repository)
        {
            return;
        }
        let ready = |target: &CleanupTarget| {
            if force {
                target.forceable()
            } else {
                target.deletable() && target.check.is_some()
            }
        };
        if preview.targets.is_empty() || !preview.targets.iter().all(ready) {
            return;
        }
        let plans: Vec<_> = preview
            .targets
            .iter()
            .filter_map(|target| target.plan.clone())
            .collect();
        self.close_cleanup_preview(window, cx);
        self.begin_cleanup(plans, false, None, force, cx);
    }

    /// Delete anyway one worktree a normal delete stopped at (the results
    /// dialog's button).
    fn force_cleanup(&mut self, plan: sg_git::CleanupPlan, cx: &mut Context<Self>) {
        self.cleanup_results_open = false;
        self.begin_cleanup(vec![plan], false, None, true, cx);
    }

    fn begin_cleanup(
        &mut self,
        plans: Vec<sg_git::CleanupPlan>,
        automatic: bool,
        proof: Option<Vec<PullRequest>>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if plans.is_empty() || self.cleanup_task.is_some() || self.action_task.is_some() {
            return;
        }
        for plan in &plans {
            let target = self
                .worktrees
                .iter()
                .find(|info| info.path() == plan.path)
                .map(|info| self.cleanup_target(info, cx));
            let stop = match &target {
                None => Some("it is gone.".to_string()),
                Some(target) => target.blocked.clone().or_else(|| {
                    (!force && !target.deletable()).then(|| "it has unsaved work now.".to_string())
                }),
            };
            if let Some(stop) = stop {
                self.flash(
                    format!(
                        "Did not delete {}: {stop} Open the preview again.",
                        plan.path.display()
                    ),
                    true,
                    cx,
                );
                return;
            }
        }
        let policy = self.cleanup_policy(automatic, force);
        let root = plans[0].root.clone();
        self.cleanup_paths
            .extend(plans.iter().map(|plan| plan.path.clone()));
        if self
            .selected
            .as_ref()
            .is_some_and(|path| self.cleanup_paths.contains(path))
        {
            let fallback = self
                .worktrees
                .iter()
                .find(|info| {
                    !self.cleanup_paths.contains(info.path())
                        && !info.wt.is_bare
                        && info.wt.prunable.is_none()
                        && info.status.is_ok()
                })
                .map(|info| info.wt.path.clone());
            if let Some(fallback) = fallback {
                self.select_worktree(fallback, cx);
            } else {
                self.cache_review(cx);
                self.selected = None;
                self.reset_details(cx);
            }
        }
        let mut processes = Vec::new();
        for plan in &plans {
            if let Some(chats) = self.chats.get(&plan.path) {
                for chat in chats {
                    match chat.update(cx, |chat, cx| chat.take_idle_process(cx)) {
                        Ok(Some(process)) => processes.push(process),
                        Ok(None) => {}
                        Err(error) => {
                            self.cleanup_paths.clear();
                            self.flash(error.to_string(), true, cx);
                            return;
                        }
                    }
                }
            }
        }
        self.flash(
            format!(
                "Deleting {}…",
                counted(plans.len(), "worktree", "worktrees")
            ),
            false,
            cx,
        );
        self.cleanup_task=Some(cx.spawn(async move |this,cx| {
            let results=cx.background_executor().spawn(async move {
                for process in processes {process.kill();}
                let fetch=proof.map(|proof| (|| -> anyhow::Result<()> {
                    let origin=sg_git::git(&root,["remote","get-url","origin"])?;
                    anyhow::ensure!(plans.iter().all(|plan| proof.iter().any(|pr|
                        plan.branch.as_deref().is_some_and(|branch| sg_github::merged_pr_matches(pr,origin.trim(),branch,&plan.tip,std::time::SystemTime::now())))),
                        "Merged PR proof no longer matches the repository and local branch");
                    sg_git::fetch_cleanup_base(&root,&policy,origin.trim())
                })().map_err(model::git_error_message));
                let results=plans.into_iter().map(|plan| {
                    let result=if let Some(Err(error))=&fetch {Err(error.clone())}
                        else {sg_git::cleanup_worktree(&plan,&policy).map_err(model::git_error_message)};
                    (plan,result)
                }).collect::<Vec<_>>();
                (root,results)
            }).await;
            let _=this.update(cx,|this,cx| {
                this.cleanup_task=None;
                let (root,results)=results;
                let mut rows=Vec::new();
                let (mut stopped,mut kept)=(0,0);
                let mut removed=std::collections::HashSet::new();
                // Of those, the ones that had a branch to delete (a detached HEAD has none).
                let mut branches=0;
                let view=this.persisted.repositories.entry(root.clone()).or_default();
                for (plan,result) in results {
                    this.cleanup_paths.remove(&plan.path);
                    match result {
                        Ok(outcome)=>{
                            removed.insert(plan.path.clone());
                            view.worktrees.remove(&plan.path);view.conversations.remove(&plan.path);view.active_conversations.remove(&plan.path);view.retain_grouped(|path| path != plan.path.as_path());
                            view.pending_branch_cleanup.retain(|pending| Some(&pending.deletion.branch) != plan.branch.as_ref());
                            let folder=md_code(&plan.path.display().to_string());
                            let branch=plan.branch.as_deref().map(md_code).unwrap_or_default();
                            match outcome {
                                sg_git::CleanupOutcome::Complete=>rows.push(CleanupResult {
                                    message:if plan.branch.is_some() {
                                        branches+=1;
                                        format!("Deleted {folder} and its local branch {branch}.")
                                    } else {
                                        format!("Deleted {folder}: it was on a detached HEAD, with no branch to delete.")
                                    },
                                    error:false,retry:None,
                                }),
                                sg_git::CleanupOutcome::BranchPreserved {pending,error}=>{
                                    // Why, and what to do about it, is in the kept branch's card.
                                    rows.push(CleanupResult {
                                        message:format!("Deleted {folder}, but kept its local branch {branch}: see below."),
                                        error:true,retry:None,
                                    });
                                    kept+=1;
                                    view.pending_branch_cleanup.push(workspace::PendingBranchCleanup {deletion:pending,error});
                                }
                            }
                        }
                        Err(error)=>{stopped+=1;rows.push(CleanupResult {
                            message:format!("Did not delete {}: {}",md_code(&plan.path.display().to_string()),md_plain(&error)),
                            error:true,
                            // A normal delete stopped to keep work: offer to lose it.
                            retry:(!force && !automatic).then_some(plan),
                        })},
                    }
                }
                workspace::save_repository(&root,view);
                // Shells are keyed by worktree path: end them whichever project is shown.
                this.drop_shells(|path| removed.contains(path));
                let same_repository=this.repo.as_ref().is_some_and(|repo| repo.root == root);
                if same_repository {
                    for path in &removed {this.chats.remove(path);this.active_chat.remove(path);this.chat_projects.remove(path);this.review_views.remove(path);}
                    this.worktrees.retain(|info| !removed.contains(info.path()));
                }
                let errors=rows.iter().filter(|row| row.error).count();
                this.cleanup_results=rows;
                this.cleanup_results_open=!automatic && errors>0 && same_repository;
                this.flash(if stopped>0 {format!("Did not delete {}: see Deletion details",counted(stopped,"worktree","worktrees"))}
                    else if kept>0 {format!("Deleted, but kept {}: see Deletion details",counted(kept,"local branch","local branches"))}
                    else {deleted_summary(removed.len(),branches)},stopped>0,cx);
                if this.cleanup_results_open && let Some(window)=cx.windows().first().copied() {
                    let focus=this.cleanup_handle.clone();let _=window.update(cx,|_,window,cx| focus.focus(window,cx));
                }
                this.queue_persist(cx);this.start_polling(cx);
            });
        }));
    }

    /// Delete a local branch a deletion kept because its base lacks some of
    /// its commits (a squash merge, say): the results dialog's button.
    pub(super) fn delete_kept_branch(
        &mut self,
        pending: sg_git::BranchDeletion,
        cx: &mut Context<Self>,
    ) {
        if self.cleanup_task.is_some() || self.action_task.is_some() {
            return;
        }
        let policy = self.cleanup_policy(false, true);
        self.flash(
            format!("Deleting local branch {}…", pending.branch),
            false,
            cx,
        );
        self.cleanup_task = Some(cx.spawn(async move |this, cx| {
            let copy = pending.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    sg_git::force_delete_branch(&copy, &policy).map_err(model::git_error_message)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.cleanup_task = None;
                let view = this
                    .persisted
                    .repositories
                    .entry(pending.root.clone())
                    .or_default();
                let error = result.err();
                match &error {
                    Some(error) => {
                        if let Some(item) = view
                            .pending_branch_cleanup
                            .iter_mut()
                            .find(|item| item.deletion == pending)
                        {
                            item.error = error.clone();
                        }
                    }
                    None => view
                        .pending_branch_cleanup
                        .retain(|item| item.deletion != pending),
                }
                workspace::save_repository(&pending.root, view);
                let branch = md_code(&pending.branch);
                this.cleanup_results = vec![CleanupResult {
                    message: match &error {
                        Some(error) => format!(
                            "Did not delete the local branch {branch}: {}",
                            md_plain(error)
                        ),
                        None => format!("Deleted the local branch {branch}."),
                    },
                    error: error.is_some(),
                    retry: None,
                }];
                this.flash(
                    match &error {
                        Some(_) => format!("Did not delete local branch {}", pending.branch),
                        None => format!("Deleted local branch {}", pending.branch),
                    },
                    error.is_some(),
                    cx,
                );
                this.start_polling(cx);
            });
        }));
    }

    pub(super) fn keep_cleanup_branch(
        &mut self,
        pending: sg_git::BranchDeletion,
        cx: &mut Context<Self>,
    ) {
        if self.cleanup_task.is_some() {
            return;
        }
        if let Some(view) = self.persisted.repositories.get_mut(&pending.root) {
            view.pending_branch_cleanup
                .retain(|item| item.deletion != pending);
            workspace::save_repository(&pending.root, view);
            cx.notify();
        }
    }

    /// Branches a deletion kept, each with what to do about it (the results
    /// dialog and Settings ▸ Repository).
    pub(super) fn render_pending_cleanup(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .gap_2()
            .children(self.pending_cleanup_rows(cx))
            .into_any_element()
    }

    fn pending_cleanup_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let busy = self.cleanup_task.is_some();
        self.repository_view()
            .pending_branch_cleanup
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let delete = item.deletion.clone();
                let keep = item.deletion.clone();
                v_flex()
                    .flex_none()
                    .gap_2()
                    .p_3()
                    .border_1()
                    .border_color(theme.border)
                    .rounded_md()
                    .child(status_line(
                        ("kept-branch", ix),
                        IconName::TriangleAlert,
                        theme.warning,
                        format!(
                            "**The local branch {} was kept.** {}",
                            md_code(&item.deletion.branch),
                            md_plain(&item.error)
                        ),
                    ))
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new(("keep-cleanup-branch", ix))
                                    .label("Keep branch")
                                    .small()
                                    .ghost()
                                    .disabled(busy)
                                    .tooltip(if busy {
                                        "Wait for the running deletion to finish"
                                    } else {
                                        "Leave the branch as it is and drop it from this list"
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.keep_cleanup_branch(keep.clone(), cx)
                                    })),
                            )
                            .child(
                                Button::new(("delete-kept-branch", ix))
                                    .label("Delete branch")
                                    .small()
                                    .danger()
                                    .outline()
                                    .disabled(busy)
                                    .tooltip(if busy {
                                        "Wait for the running deletion to finish"
                                    } else {
                                        "Delete the branch even though its base lacks some of its commits"
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.delete_kept_branch(delete.clone(), cx)
                                    })),
                            ),
                    )
                    .into_any_element()
            })
            .collect()
    }

    pub(super) fn close_cleanup_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cleanup_results_open = false;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    pub(super) fn render_cleanup_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let busy = self.cleanup_task.is_some();
        let mut rows: Vec<AnyElement> = self
            .cleanup_results
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                let retry = row.retry.clone();
                v_flex()
                    .flex_none()
                    .gap_2()
                    .child(status_line(
                        ("cleanup-result", ix),
                        if row.error {
                            IconName::TriangleAlert
                        } else {
                            IconName::CircleCheck
                        },
                        if row.error {
                            theme.warning
                        } else {
                            theme.success
                        },
                        row.message.clone(),
                    ))
                    .when_some(retry, |el, plan| {
                        el.child(
                            h_flex().justify_end().child(
                                Button::new(("force-cleanup", ix))
                                    .label("Delete anyway")
                                    .small()
                                    .danger()
                                    .outline()
                                    .disabled(busy)
                                    .tooltip(if busy {
                                        "Wait for the running deletion to finish"
                                    } else if plan.branch.is_some() {
                                        "Delete the folder and its branch, losing the work named above"
                                    } else {
                                        "Delete the folder, losing the work named above"
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.force_cleanup(plan.clone(), cx)
                                    })),
                            ),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        rows.extend(self.pending_cleanup_rows(cx));
        let footer = h_flex()
            .justify_end()
            .child(
                Button::new("close-cleanup-results")
                    .label("Done")
                    .small()
                    .ghost()
                    .tooltip("Close these results (Esc)")
                    .on_click(
                        cx.listener(|this, _, window, cx| this.close_cleanup_results(window, cx)),
                    ),
            )
            .into_any_element();
        self.cleanup_dialog(
            "cleanup-results",
            "Worktree deletion".to_string(),
            None,
            v_flex().gap_3().children(rows).into_any_element(),
            footer,
            Self::close_cleanup_results,
            None,
            cx,
        )
    }

    /// The frame both deletion dialogs share: a dimmed backdrop that closes
    /// on a click outside and keeps the mouse and wheel from the app under
    /// it, a panel at most 85% of the window tall whose middle scrolls, so a
    /// long list or error never pushes the buttons out of reach.
    #[expect(clippy::too_many_arguments, reason = "one frame, two dialogs")]
    fn cleanup_dialog(
        &self,
        id: &'static str,
        title: String,
        subtitle: Option<String>,
        body: AnyElement,
        footer: AnyElement,
        on_close: fn(&mut Self, &mut Window, &mut Context<Self>),
        on_enter: Option<fn(&mut Self, &mut Window, &mut Context<Self>)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(64.))
            .bg(gpui_kit::black().opacity(0.35))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| on_close(this, window, cx)),
            )
            .child(
                v_flex()
                    .track_focus(&self.cleanup_handle)
                    .w(px(600.))
                    .max_w_full()
                    .max_h(relative(0.85))
                    .p_4()
                    .gap_3()
                    .rounded_lg()
                    .shadow_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "escape" => on_close(this, window, cx),
                            "enter" if on_enter.is_some() => {
                                if let Some(on_enter) = on_enter {
                                    on_enter(this, window, cx)
                                }
                            }
                            _ => return,
                        }
                        cx.stop_propagation();
                    }))
                    .child(
                        v_flex()
                            .flex_none()
                            .gap_1()
                            .child(div().text_lg().font_weight(FontWeight::BOLD).child(title))
                            .when_some(subtitle, |el, subtitle| {
                                el.child(
                                    div()
                                        .text_sm()
                                        .text_color(theme.muted_foreground)
                                        .child(subtitle),
                                )
                            }),
                    )
                    .child(div().id(id).min_h_0().overflow_y_scroll().child(body))
                    .child(div().flex_none().child(footer)),
            )
            .into_any_element()
    }

    pub(super) fn kept_active(&self, path: &Path) -> bool {
        self.active_scope().kept(path)
    }

    pub(super) fn worktree_busy(&self, info: &WorktreeInfo, cx: &App) -> bool {
        self.busy_in(self.active_scope(), info, cx)
    }

    fn busy_in(&self, scope: Scope<'_>, info: &WorktreeInfo, cx: &App) -> bool {
        matches!(
            self.row_agent_state(scope, info, cx),
            Some(AgentState::Working | AgentState::NeedsAttention)
        )
    }

    pub(super) fn worktree_has_draft(&self, path: &Path, cx: &App) -> bool {
        self.has_draft_in(self.repository_view(), path, cx)
    }

    fn has_draft_in(&self, view: &RepositoryView, path: &Path, cx: &App) -> bool {
        let saved = view.conversations.get(path);
        let native = self
            .chats
            .get(path)
            .map(|chats| chats.iter().any(|chat| chat.read(cx).has_draft(cx)))
            .unwrap_or_else(|| {
                saved
                    .into_iter()
                    .flatten()
                    .filter(|chat| native_provider(&chat.provider))
                    .any(|chat| !chat.draft.is_empty() || !chat.attachments.is_empty())
            });
        native
            || saved
                .into_iter()
                .flatten()
                .filter(|chat| !native_provider(&chat.provider))
                .any(|chat| !chat.draft.is_empty() || !chat.attachments.is_empty())
    }

    pub(super) fn is_completed(&self, info: &WorktreeInfo, cx: &App) -> bool {
        self.completed_in(self.active_scope(), info, cx)
    }

    /// Whether a worktree of `scope`'s project is done with (merged, clean,
    /// nothing pending).
    pub(super) fn completed_in(&self, scope: Scope<'_>, info: &WorktreeInfo, cx: &App) -> bool {
        let pr = scope.pr_for_branch(info.wt.branch.as_deref());
        crate::lifecycle::Completion {
            main: info.wt.is_main,
            kept: scope.kept(info.path()),
            locked: info.wt.locked.is_some(),
            available: !info.wt.is_bare && info.wt.prunable.is_none() && info.status.is_ok(),
            clean: info.status.as_ref().is_ok_and(|status| status.is_clean()),
            busy: self.busy_in(scope, info, cx),
            unread: matches!(
                self.native_attention_in(scope.view, info.path(), cx),
                Some((Kind::Completed | Kind::Failed, ..))
            ),
            pending_draft: self.has_draft_in(scope.view, info.path(), cx),
            prs_fresh: scope.prs_fresh,
            merged: pr.is_some_and(|pr| pr.state == PrState::Merged),
            local_tip: info
                .status
                .as_ref()
                .ok()
                .and_then(|status| status.head_oid.as_deref()),
            merged_tip: pr.map(|pr| pr.head_oid.as_str()),
        }
        .completed()
    }

    pub(super) fn set_completed_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if let Some(root) = self.active_root().map(Path::to_path_buf) {
            self.set_completed_collapsed_in(root, collapsed, cx);
        }
    }

    /// Fold or unfold a project's COMPLETED group in the sidebar.
    pub(super) fn set_completed_collapsed_in(
        &mut self,
        root: PathBuf,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        self.change_view(&root, cx, |view| view.completed_collapsed = collapsed);
    }

    pub(super) fn toggle_keep_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.cleanup_paths.contains(&path) {
            return;
        }
        if let Some(repo) = &self.repo {
            let view = self
                .persisted
                .repositories
                .entry(repo.root.clone())
                .or_default()
                .worktrees
                .entry(path)
                .or_default();
            view.kept = !view.kept;
            self.queue_persist(cx);
            cx.notify();
        }
    }

    pub(super) fn toggle_keep_worktree(
        &mut self,
        _: &ToggleKeepWorktree,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.selected.clone() {
            self.toggle_keep_path(path, cx);
        }
    }

    pub(super) fn clean_up_worktree(
        &mut self,
        _: &CleanUpWorktree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(path) = self.selected.clone() {
            self.open_cleanup_preview(vec![path], window, cx);
        }
    }

    pub(super) fn open_cleanup_preview(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cleanup_task.is_some() || self.action_task.is_some() {
            self.flash("Another Git operation is in progress", true, cx);
            return;
        }
        let Some(repository) = self.repo.as_ref().map(|repo| repo.root.clone()) else {
            return;
        };
        self.cleanup_results_open = false;
        self.close_switcher(&CloseSwitcher, window, cx);
        let targets: Vec<CleanupTarget> = paths
            .iter()
            .filter_map(|path| self.worktrees.iter().find(|info| info.path() == path))
            .map(|info| self.cleanup_target(info, cx))
            .collect();
        // What each deletion would lose, checked off the main thread: the
        // preview shows it before anything is deleted.
        let jobs: Vec<(usize, sg_git::CleanupPlan)> = targets
            .iter()
            .enumerate()
            .filter(|(_, target)| target.forceable())
            .filter_map(|(ix, target)| target.plan.clone().map(|plan| (ix, plan)))
            .collect();
        let policy = self.cleanup_policy(false, false);
        let checks = (!jobs.is_empty()).then(|| {
            cx.spawn(async move |this, cx| {
                let results = cx
                    .background_executor()
                    .spawn(async move {
                        let checks = sg_git::parallel::map(&jobs, |(_, plan)| {
                            sg_git::cleanup_check(plan, &policy).map_err(model::git_error_message)
                        });
                        jobs.iter()
                            .map(|(ix, _)| *ix)
                            .zip(checks)
                            .map(|(ix, check)| {
                                (
                                    ix,
                                    check.unwrap_or_else(|_| {
                                        Err("The check stopped unexpectedly".to_string())
                                    }),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(preview) = &mut this.cleanup_preview {
                        for (ix, check) in results {
                            if let Some(target) = preview.targets.get_mut(ix) {
                                target.check = Some(check);
                            }
                        }
                        cx.notify();
                    }
                });
            })
        });
        self.cleanup_preview = Some(CleanupPreview {
            repository,
            targets,
            previous_focus: Some(self.focus_handle.clone()),
            _checks: checks,
        });
        self.cleanup_handle.focus(window, cx);
        cx.notify();
    }

    /// Screenshot builds only: `SUPERGIT_DEBUG_CLEANUP=<branch>` (or the
    /// worktree folder's name) opens the delete preview for that worktree
    /// once worktrees are loaded;
    /// `SUPERGIT_DEBUG_CLEANUP_CONFIRM=delete|anyway` presses that button
    /// three seconds later (the results dialog).
    #[cfg(feature = "screenshot")]
    pub(super) fn debug_cleanup_once(&mut self, cx: &mut Context<Self>) {
        let Ok(branch) = std::env::var("SUPERGIT_DEBUG_CLEANUP") else {
            return;
        };
        if std::env::var_os("SUPERGIT_DEBUG_CLEANUP_DONE").is_some() {
            return;
        }
        let Some(path) = self
            .worktrees
            .iter()
            // A branch, or a folder's name (a detached HEAD has no branch).
            .find(|info| {
                info.wt.branch.as_deref() == Some(branch.as_str())
                    || info
                        .wt
                        .path
                        .file_name()
                        .is_some_and(|name| name == branch.as_str())
            })
            .map(|info| info.wt.path.clone())
        else {
            return;
        };
        // SAFETY: isolated screenshot builds only, on the main thread.
        unsafe { std::env::set_var("SUPERGIT_DEBUG_CLEANUP_DONE", "1") };
        let Some(window) = cx.windows().first().copied() else {
            return;
        };
        let force = match std::env::var("SUPERGIT_DEBUG_CLEANUP_CONFIRM").as_deref() {
            Ok("delete") => Some(false),
            Ok("anyway") => Some(true),
            _ => None,
        };
        cx.spawn(async move |this, cx| {
            let _ = window.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.open_cleanup_preview(vec![path], window, cx)
                });
            });
            let Some(force) = force else {
                return;
            };
            cx.background_executor()
                .timer(std::time::Duration::from_secs(3))
                .await;
            let _ = window.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.confirm_cleanup(force, window, cx));
            });
        })
        .detach();
    }

    pub(super) fn close_cleanup_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(preview) = self.cleanup_preview.take() {
            preview
                .previous_focus
                .unwrap_or_else(|| self.focus_handle.clone())
                .focus(window, cx);
            cx.notify();
        }
    }

    /// One worktree in the preview: which branch and folder, then what a
    /// deletion would do to it.
    fn render_cleanup_target(
        ix: usize,
        target: &CleanupTarget,
        theme: &gpui_kit::component::Theme,
    ) -> AnyElement {
        let sha = target
            .tip
            .as_deref()
            .map(|tip| tip.chars().take(8).collect::<String>())
            .unwrap_or_default();
        let header = format!(
            "**{}** {}\n\n{}",
            target
                .branch
                .as_deref()
                .map(md_code)
                .unwrap_or_else(|| "detached HEAD".to_string()),
            md_code(&sha),
            md_code(&target.path.display().to_string())
        );
        let mut lines: Vec<AnyElement> = Vec::new();
        let mut line = |icon: IconName, color: Hsla, text: String| {
            lines.push(status_line(
                SharedString::from(format!("cleanup-target-{ix}-{}", lines.len())),
                icon,
                color,
                text,
            ))
        };
        if let Some(blocked) = &target.blocked {
            line(
                IconName::CircleX,
                theme.danger,
                format!("**Can't delete it.** {}", md_plain(blocked)),
            );
        } else {
            let base = match &target.check {
                Some(Ok(check)) => check.base.clone(),
                _ => None,
            }
            .unwrap_or_else(|| "the base branch".to_string());
            let mut unsaved: Vec<String> = Vec::new();
            if target.draft {
                unsaved.push("An unsent message in its conversation".to_string());
            }
            match &target.check {
                None => line(
                    IconName::LoaderCircle,
                    theme.muted_foreground,
                    "Checking what deleting it would lose…".to_string(),
                ),
                Some(Err(error)) => {
                    if target.dirty {
                        unsaved.push("Uncommitted changes in the worktree".to_string());
                    }
                    line(
                        IconName::TriangleAlert,
                        theme.warning,
                        format!(
                            "Could not check what deleting it would lose: {}",
                            md_plain(error)
                        ),
                    );
                }
                Some(Ok(check)) => unsaved.extend(check.unsaved.iter().cloned()),
            }
            if !unsaved.is_empty() {
                let items = unsaved
                    .iter()
                    .map(|item| format!("- {}", md_plain(item)))
                    .collect::<Vec<_>>()
                    .join("\n");
                line(
                    IconName::TriangleAlert,
                    theme.warning,
                    format!(
                        "**Unsaved work.** Delete stops for it; Delete anyway loses it:\n\n{items}"
                    ),
                );
            }
            if let Some(Ok(check)) = &target.check {
                if check.unmerged > 0 {
                    let base = md_code(&base);
                    let commits = counted(check.unmerged, "commit", "commits");
                    let them = if check.unmerged == 1 { "it" } else { "them" };
                    let remote = match check.unpushed {
                        0 => format!(" (a remote has {them} too)"),
                        n if n == check.unmerged => format!(", and no remote has {them}"),
                        n => format!(", {n} of them on no remote"),
                    };
                    line(
                        IconName::TriangleAlert,
                        theme.warning,
                        format!(
                            "**The branch has {commits} that {base} lacks**{remote}. Delete keeps the branch; Delete anyway deletes it."
                        ),
                    );
                } else if unsaved.is_empty() {
                    line(
                        IconName::CircleCheck,
                        theme.success,
                        if target.branch.is_some() {
                            format!(
                                "Nothing unsaved, and {} has all of its commits.",
                                md_code(&base)
                            )
                        } else {
                            "Nothing unsaved: a branch, tag or remote has all of its commits."
                                .to_string()
                        },
                    );
                }
            }
        }
        v_flex()
            .flex_none()
            .gap_2()
            .p_3()
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .child(
                TextView::markdown(SharedString::from(format!("cleanup-target-{ix}")), header)
                    .selectable(true),
            )
            .children(lines)
            .into_any_element()
    }

    pub(super) fn render_cleanup_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(preview) = &self.cleanup_preview else {
            return div().into_any_element();
        };
        let theme = cx.theme().clone();
        let targets = &preview.targets;
        let any = !targets.is_empty();
        let blocked = targets.iter().any(|target| !target.forceable());
        let checking = targets
            .iter()
            .any(|target| target.forceable() && target.check.is_none());
        let deletable = any && !checking && targets.iter().all(CleanupTarget::deletable);
        let forceable = any && !checking && !blocked;
        let at_risk = targets.iter().any(CleanupTarget::at_risk);
        // A detached HEAD has no branch: only its folder goes.
        let branches = targets.iter().any(|target| target.branch.is_some());
        let title = match targets.as_slice() {
            [_] => "Delete this worktree?".to_string(),
            targets => format!(
                "Delete {}?",
                counted(targets.len(), "worktree", "worktrees")
            ),
        };
        let mut body: Vec<AnyElement> = targets
            .iter()
            .enumerate()
            .map(|(ix, target)| Self::render_cleanup_target(ix, target, &theme))
            .collect();
        body.push(
            div()
                .flex_none()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(TextView::markdown(
                    "cleanup-explained",
                    match (at_risk, branches) {
                        (true, true) => "**Delete** keeps everything listed above: it stops for unsaved work and keeps such a branch. **Delete anyway** deletes the folder and the branch with all of it. Idle agents in the worktree are stopped either way.",
                        (true, false) => "**Delete** keeps everything listed above: it stops for unsaved work. **Delete anyway** deletes the folder with all of it. Idle agents in the worktree are stopped either way.",
                        (false, true) => "**Delete** removes the folder and its local branch. Idle agents in the worktree are stopped.",
                        (false, false) => "**Delete** removes the folder; it is on a detached HEAD, so no branch goes. Idle agents in the worktree are stopped.",
                    },
                ))
                .into_any_element(),
        );
        let why_not = if !any {
            "Nothing to delete"
        } else if blocked {
            "Can't delete: see the reason above"
        } else if checking {
            "Checking what deleting would lose…"
        } else {
            "Unsaved work would be lost: see above. Delete anyway removes it too"
        };
        let footer = h_flex()
            .justify_between()
            .child(
                Button::new("close-cleanup-preview")
                    .label("Cancel")
                    .small()
                    .ghost()
                    .tooltip("Close without deleting anything (Esc)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_cleanup_preview(window, cx)
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .when(at_risk && !blocked, |el| {
                        el.child(
                            Button::new("force-worktree-cleanup")
                                .label("Delete anyway")
                                .small()
                                .danger()
                                .outline()
                                .disabled(!forceable)
                                .tooltip(if !forceable {
                                    why_not
                                } else if branches {
                                    "Delete the folder and the branch, losing everything listed above"
                                } else {
                                    "Delete the folder, losing everything listed above"
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.confirm_cleanup(true, window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("confirm-worktree-cleanup")
                            .label("Delete")
                            .small()
                            .danger()
                            .disabled(!deletable)
                            .tooltip(if !deletable {
                                why_not
                            } else if branches {
                                "Delete the folder and its local branch; nothing unsaved is lost (Return)"
                            } else {
                                "Delete the folder; nothing unsaved is lost (Return)"
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_cleanup(false, window, cx)
                            })),
                    ),
            )
            .into_any_element();
        self.cleanup_dialog(
            "cleanup-targets",
            title,
            Some(preview.repository.display().to_string()),
            v_flex().gap_3().children(body).into_any_element(),
            footer,
            Self::close_cleanup_preview,
            Some(|this, window, cx| this.confirm_cleanup(false, window, cx)),
            cx,
        )
    }
}

/// A status line in the deletion dialogs: an icon (the state is never only a
/// color) and selectable markdown text, so errors and paths can be copied.
fn status_line(
    id: impl Into<ElementId>,
    icon: IconName,
    color: Hsla,
    markdown: String,
) -> AnyElement {
    h_flex()
        .flex_none()
        .gap_2()
        .items_start()
        .child(
            Icon::new(icon)
                .small()
                .flex_none()
                .mt(px(3.))
                .text_color(color),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .child(TextView::markdown(id, markdown).selectable(true)),
        )
        .into_any_element()
}

/// `text` as markdown that shows it verbatim (every ASCII punctuation mark
/// escaped).
fn md_plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// The status bar after a deletion: how many worktrees went, and how many
/// local branches with them (a detached HEAD has none).
fn deleted_summary(worktrees: usize, branches: usize) -> String {
    match (worktrees, branches) {
        (1, 1) => "Deleted the worktree and its local branch".to_string(),
        (1, _) => "Deleted the worktree".to_string(),
        (n, b) if b == n => format!(
            "Deleted {} and their local branches",
            counted(n, "worktree", "worktrees")
        ),
        (n, 0) => format!("Deleted {}", counted(n, "worktree", "worktrees")),
        (n, b) => format!(
            "Deleted {} and {}",
            counted(n, "worktree", "worktrees"),
            counted(b, "local branch", "local branches")
        ),
    }
}

/// `text` as inline code (paths, branch names, SHAs).
fn md_code(text: &str) -> String {
    if text.contains('`') {
        format!("`` {text} ``")
    } else {
        format!("`{text}`")
    }
}

/// "1 worktree", "3 worktrees".
fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use super::{md_code, md_plain};

    #[test]
    fn markdown_helpers_show_text_verbatim() {
        assert_eq!(md_plain("a_b *c* [d]"), r"a\_b \*c\* \[d\]");
        assert_eq!(md_plain("Ünïcode — ok"), "Ünïcode — ok");
        assert_eq!(md_code("feat/x"), "`feat/x`");
        assert_eq!(md_code("a`b"), "`` a`b ``");
    }
}
