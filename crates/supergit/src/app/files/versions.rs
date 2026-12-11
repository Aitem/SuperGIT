//! Blame and versions of the file shown in the Files plugin, in a
//! repository.
//!
//! Blame (`MOD-alt-b`): who last changed each line, in a column left of
//! the code, drawn level with the editor's rows (it reads the editor's
//! scroll as it paints, so it never lags). A change's first row names its
//! author and age, the second its subject; a bar at the left edge is
//! bluer the newer the change. A click shows the file as that commit left
//! it; the right-click menu also offers the version before, the commit in
//! History and its id.
//!
//! Versions (`MOD-alt-v`), like Emacs' git-timemachine: a bar under the
//! file's steps through the commits that changed the file (renames
//! followed), newest first, with the working tree's file on top while it
//! differs from its last commit. Older / Newer (`MOD-alt-[` / `MOD-alt-]`),
//! a picker of every version, and the commit's subject, author, age and
//! id. The file shows as that commit holds it (code, Markdown, a table);
//! blame follows the version shown.

use std::cell::Cell;

use gpui_kit::component::popover::Popover;
use sg_git::{Blame, BlameTarget, Blob, CommitAgent, FileRevision};

use super::*;

/// The most commits a file's versions list.
const MAX_VERSIONS: usize = 2000;
/// The blame column's width: two fifths of the file's, within these.
const BLAME_MIN_WIDTH: f32 = 120.;
const BLAME_MAX_WIDTH: f32 = 260.;
/// The versions picker: its rows, how many show at once, its width.
const PICKER_ROW_HEIGHT: f32 = 30.;
const PICKER_ROWS: usize = 12;
const PICKER_WIDTH: f32 = 460.;

actions!(
    supergit,
    [
        /// Show or hide blame beside the shown file (`MOD-alt-b`).
        ToggleBlame,
        /// Show or hide the shown file's versions (`MOD-alt-v`).
        ToggleFileVersions,
        /// Show the shown file's older version (`MOD-alt-[`).
        OlderFileVersion,
        /// Show the shown file's newer version (`MOD-alt-]`).
        NewerFileVersion
    ]
);

/// The shown file's versions.
pub(super) struct Versions {
    worktree: PathBuf,
    path: String,
    /// The `HEAD` the history was listed at (`None` inside: unborn); a new
    /// commit lists it again. `None`: due.
    listed_head: Option<Option<String>>,
    history: LoadState<Arc<Vec<FileRevision>>>,
    task: Option<Task<()>>,
    /// Steps asked for before the history was in (Older: +1).
    pending: isize,
    /// The version shown: a commit of `history`; `None`: the working
    /// tree's (the newest commit's when the file has no changes).
    at: Option<String>,
    /// The file as a commit holds it: the commit and the read. While the
    /// next one is read this one stays on screen.
    read: Option<(String, LoadState<Arc<Read>>)>,
    read_task: Option<Task<()>>,
}

impl Versions {
    fn new(worktree: PathBuf, path: String) -> Self {
        Self {
            worktree,
            path,
            listed_head: None,
            history: LoadState::Loading,
            task: None,
            pending: 0,
            at: None,
            read: None,
            read_task: None,
        }
    }

    fn is_for(&self, shown: &Shown) -> bool {
        self.worktree == shown.worktree && self.path == shown.path
    }

    /// Refresh: list the history again.
    pub(super) fn invalidate(&mut self) {
        self.listed_head = None;
    }

    /// The path the file had at commit `sha` (renames followed).
    fn path_at(&self, sha: &str) -> String {
        self.history
            .value()
            .and_then(|history| history.iter().find(|r| r.commit.sha == sha))
            .map_or_else(|| self.path.clone(), |r| r.path.clone())
    }
}

/// The steps of a file's versions, newest first: the working tree's (while
/// the file differs from its last commit, or has none), then its commits.
struct Steps<'a> {
    history: &'a [FileRevision],
    working_tree: bool,
}

impl<'a> Steps<'a> {
    fn new(history: &'a [FileRevision], dirty: bool) -> Self {
        Self {
            history,
            working_tree: dirty || history.is_empty(),
        }
    }

    fn len(&self) -> usize {
        self.history.len() + usize::from(self.working_tree)
    }

    /// The commit at step `step`; `None`: the working tree's file.
    fn commit(&self, step: usize) -> Option<&'a FileRevision> {
        self.history
            .get(step.checked_sub(usize::from(self.working_tree))?)
    }

    /// Where `at` is: the working tree's (or the newest commit's) is the
    /// first step. A commit not listed has none.
    fn position(&self, at: Option<&str>) -> Option<usize> {
        match at {
            None => Some(0),
            Some(sha) => self
                .history
                .iter()
                .position(|r| r.commit.sha == sha)
                .map(|ix| ix + usize::from(self.working_tree)),
        }
    }

    /// The version to show for step `step`: the first one is the working
    /// tree's file (also when it is the newest commit's).
    fn at(&self, step: usize) -> Option<String> {
        (step > 0)
            .then(|| self.commit(step).map(|r| r.commit.sha.clone()))
            .flatten()
    }
}

/// Blame of the shown read.
pub(super) struct BlameState {
    key: ReadKey,
    blame: LoadState<Arc<Blamed>>,
    task: Option<Task<()>>,
    /// The change under the pointer: an index into the runs.
    hover: Option<usize>,
    /// Where the editor drew its first line when the column was last
    /// painted, and its rows' height: clicks find their line with it.
    geometry: Rc<Cell<Option<Geometry>>>,
}

/// A blame with each commit's age, `0.` the oldest, `1.` the newest.
struct Blamed {
    blame: Blame,
    ages: Vec<f32>,
}

impl Blamed {
    fn new(blame: Blame) -> Self {
        let mut times: Vec<i64> = blame.commits.iter().map(|c| c.time).collect();
        times.sort_unstable();
        times.dedup();
        let span = times.len().saturating_sub(1).max(1) as f32;
        let ages = blame
            .commits
            .iter()
            .map(|commit| {
                let rank = times.partition_point(|time| *time < commit.time);
                if times.len() < 2 {
                    1.
                } else {
                    rank as f32 / span
                }
            })
            .collect();
        Self { blame, ages }
    }
}

#[derive(Clone, Copy)]
struct Geometry {
    /// The top of the editor's first line, window coordinates.
    top: Pixels,
    line_height: Pixels,
}

impl Geometry {
    fn line_at(self, y: Pixels) -> Option<usize> {
        let offset = (y - self.top) / self.line_height;
        (offset >= 0.).then_some(offset as usize)
    }
}

/// What to blame, owned for the background.
enum Target {
    Contents(SharedString),
    Commit { sha: String, path: String },
}

/// The read the file's area shows: the working tree's or a version's.
pub(super) struct ShownRead {
    pub(super) read: Option<Arc<Read>>,
    pub(super) error: Option<String>,
    /// The commit and the file's path there; `None`: the working tree's.
    pub(super) commit: Option<(String, String)>,
}

impl ShownRead {
    /// Which read it is, for the editor and the table.
    pub(super) fn id(&self) -> Option<ReadId> {
        Some(match &self.commit {
            Some((sha, _)) => ReadId::Commit(sha.clone()),
            None => ReadId::Disk(self.read.as_ref()?.stamp),
        })
    }
}

impl SuperGitApp {
    // ---- state ---------------------------------------------------------------

    /// The read on screen: the working tree's file, or the version picked.
    pub(super) fn shown_read(&self) -> ShownRead {
        let browser = &self.browser;
        let Some(shown) = &browser.shown else {
            return ShownRead {
                read: None,
                error: None,
                commit: None,
            };
        };
        let version = browser
            .versions
            .as_ref()
            .filter(|versions| browser.versions_on && versions.is_for(shown));
        if let Some(versions) = version
            && let Some(sha) = &versions.at
        {
            return match &versions.read {
                // The next one is read: the last one stays.
                Some((read, state)) if read != sha && state.value().is_some() => ShownRead {
                    read: state.value().cloned(),
                    error: None,
                    commit: Some((read.clone(), versions.path_at(read))),
                },
                Some((read, state)) if read == sha => ShownRead {
                    read: state.value().cloned(),
                    error: state.error().map(str::to_string),
                    commit: Some((sha.clone(), versions.path_at(sha))),
                },
                _ => ShownRead {
                    read: None,
                    error: None,
                    commit: Some((sha.clone(), versions.path_at(sha))),
                },
            };
        }
        ShownRead {
            read: shown.read.value().cloned(),
            error: shown.read.error().map(str::to_string),
            commit: None,
        }
    }

    /// What the listing says the shown file is.
    fn shown_kind(&self) -> Option<FileKind> {
        let path = &self.browser.shown.as_ref()?.path;
        let files = &self.browser.listing.value()?.files;
        let ix = files
            .binary_search_by(|file| file.path.as_str().cmp(path))
            .ok()?;
        Some(files[ix].kind)
    }

    /// Why the shown file has no versions to step through, if it has.
    fn versions_unavailable(&self) -> Option<&'static str> {
        match self.shown_kind() {
            Some(FileKind::Untracked) => Some("Not in Git yet: no earlier versions"),
            Some(FileKind::Ignored | FileKind::IgnoredDir) => {
                Some("Git ignores this file: no earlier versions")
            }
            Some(FileKind::Submodule) => Some("A submodule's history is its own repository's"),
            _ => None,
        }
    }

    /// Why the shown read has no blame, if it has: `read` is the one on
    /// screen (`None` while it is read).
    fn blame_unavailable(&self, read: Option<&Read>) -> Option<&'static str> {
        match self.shown_kind() {
            Some(FileKind::Untracked) => return Some("Not in Git yet: nothing to blame"),
            Some(FileKind::Ignored | FileKind::IgnoredDir) => {
                return Some("Git ignores this file: nothing to blame");
            }
            Some(FileKind::Submodule) => return Some("A submodule has no lines to blame"),
            _ => {}
        }
        match read.map(|read| &read.content) {
            Some(Content::Text { text, .. }) if text.is_empty() => {
                Some("An empty file has no lines to blame")
            }
            Some(Content::Text { .. }) | None => None,
            Some(_) => Some("Only text has lines to blame"),
        }
    }

    /// Blame shows beside the code of `read`.
    pub(super) fn blame_shown(&self, read: Option<&Read>) -> bool {
        self.browser.blame_on && self.folder.is_none() && self.blame_unavailable(read).is_none()
    }

    /// The shown file's versions, made when missing.
    fn versions_for_shown(&mut self) -> Option<&mut Versions> {
        let shown = self.browser.shown.as_ref()?;
        let fresh = self
            .browser
            .versions
            .as_ref()
            .is_some_and(|versions| versions.is_for(shown));
        if !fresh {
            self.browser.versions = Some(Versions::new(shown.worktree.clone(), shown.path.clone()));
            self.browser.versions_picker_open = false;
        }
        self.browser.versions.as_mut()
    }

    // ---- loading -------------------------------------------------------------

    /// Lists the shown file's history while its versions show (again after
    /// a new commit), and reads the version picked. Called on every render
    /// of the panel; cheap otherwise.
    pub(super) fn ensure_versions(&mut self, info: &WorktreeInfo, cx: &mut Context<Self>) {
        let Some(shown) = &self.browser.shown else {
            self.browser.versions = None;
            return;
        };
        self.browser.shown_dirty = info
            .status
            .as_ref()
            .is_ok_and(|status| status.files.iter().any(|file| file.path == shown.path));
        if !self.browser.versions_on || self.folder.is_some() {
            return;
        }
        let head = info.wt.head.clone();
        let Some(versions) = self.versions_for_shown() else {
            return;
        };
        if versions.listed_head.as_ref() != Some(&head) && versions.task.is_none() {
            self.list_versions(head, cx);
        }
        self.ensure_version_read(cx);
    }

    /// Reads the version picked unless it is read or being read: as soon
    /// as it is picked, not only at the next render.
    fn ensure_version_read(&mut self, cx: &mut Context<Self>) {
        let Some(versions) = &self.browser.versions else {
            return;
        };
        if let Some(sha) = versions.at.clone()
            && versions.history.value().is_some()
            && versions.read.as_ref().is_none_or(|(read, _)| *read != sha)
            && versions.read_task.is_none()
        {
            self.read_version(sha, cx);
        }
    }

    fn list_versions(&mut self, head: Option<String>, cx: &mut Context<Self>) {
        let Some(versions) = self.browser.versions.as_mut() else {
            return;
        };
        versions.listed_head = Some(head);
        let (worktree, path) = (versions.worktree.clone(), versions.path.clone());
        versions.task = Some(cx.spawn(async move |this, cx| {
            let (dir, file) = (worktree.clone(), path.clone());
            let result = cx
                .background_executor()
                .spawn(async move {
                    sg_git::file_history(&dir, &file, MAX_VERSIONS)
                        .map_err(model::git_error_message)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(versions) = this
                    .browser
                    .versions
                    .as_mut()
                    .filter(|v| v.worktree == worktree && v.path == path)
                else {
                    return;
                };
                versions.task = None;
                match result {
                    Ok(history) => versions.history = LoadState::Ready(Arc::new(history)),
                    Err(error) => {
                        let previous = versions.history.value().cloned();
                        versions.history = LoadState::Failed { error, previous };
                    }
                }
                let pending = std::mem::take(&mut versions.pending);
                if pending != 0 {
                    this.step_version(pending, cx);
                }
                this.ensure_version_read(cx);
                cx.notify();
            });
        }));
    }

    /// Reads the file as commit `sha` holds it.
    fn read_version(&mut self, sha: String, cx: &mut Context<Self>) {
        let Some(versions) = self.browser.versions.as_mut() else {
            return;
        };
        let path = versions.path_at(&sha);
        let (worktree, shown) = (versions.worktree.clone(), versions.path.clone());
        // The last version stays on screen until this one is in.
        let keep = versions
            .read
            .take()
            .filter(|(_, state)| state.value().is_some());
        versions.read = keep.or_else(|| Some((sha.clone(), LoadState::Loading)));
        versions.read_task = Some(cx.spawn(async move |this, cx| {
            let (dir, rev, file) = (worktree.clone(), sha.clone(), path.clone());
            let result = cx
                .background_executor()
                .spawn(async move {
                    match sg_git::file_at(&dir, &rev, &file, MAX_PREVIEW_BYTES)
                        .map_err(model::git_error_message)?
                    {
                        Blob::Bytes(bytes) => Ok(classify(bytes, &file)),
                        Blob::TooLarge(size) => Ok(Content::TooLarge { size }),
                        Blob::Submodule => Ok(Content::Folder),
                        Blob::Missing => Err(format!("This commit has no {file}")),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(versions) = this
                    .browser
                    .versions
                    .as_mut()
                    .filter(|v| v.worktree == worktree && v.path == shown)
                else {
                    return;
                };
                versions.read_task = None;
                let read = result.map(|content| {
                    Arc::new(Read {
                        stamp: Stamp {
                            len: 0,
                            modified: None,
                        },
                        content,
                    })
                });
                // Its blame starts now, not at the next render.
                let text = match read.as_deref() {
                    Ok(Read {
                        content: Content::Text { text, .. },
                        ..
                    }) if !text.is_empty() => Some(()),
                    _ => None,
                };
                versions.read = Some((sha.clone(), LoadState::from_result(read)));
                if text.is_some() && this.browser.blame_on {
                    let key = (worktree.clone(), shown.clone(), ReadId::Commit(sha.clone()));
                    this.ensure_blame(key, Target::Commit { sha, path }, cx);
                }
                // Picked again meanwhile: read that one too.
                this.ensure_version_read(cx);
                cx.notify();
            });
        }));
    }

    /// Blames the read `key` names (once per read). A newer read of the
    /// same working tree file keeps the last blame until its own is in.
    fn ensure_blame(&mut self, key: ReadKey, target: Target, cx: &mut Context<Self>) {
        if self
            .browser
            .blame
            .as_ref()
            .is_some_and(|blame| blame.key == key)
        {
            return;
        }
        let last = self.browser.blame.take();
        let geometry = last
            .as_ref()
            .map(|blame| blame.geometry.clone())
            .unwrap_or_default();
        let kept = last
            .filter(|blame| {
                blame.key.0 == key.0
                    && blame.key.1 == key.1
                    && matches!((&blame.key.2, &key.2), (ReadId::Disk(_), ReadId::Disk(_)))
            })
            .and_then(|blame| blame.blame.value().cloned());
        let (worktree, path) = (key.0.clone(), key.1.clone());
        let request = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let target = match &target {
                        Target::Contents(text) => BlameTarget::Contents {
                            path: &path,
                            text: text.as_bytes(),
                        },
                        Target::Commit { sha, path } => BlameTarget::Commit { rev: sha, path },
                    };
                    sg_git::blame(&worktree, target)
                        .map(|blame| Arc::new(Blamed::new(blame)))
                        .map_err(model::git_error_message)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(blame) = this
                    .browser
                    .blame
                    .as_mut()
                    .filter(|blame| blame.key == request)
                else {
                    return;
                };
                blame.task = None;
                blame.hover = None;
                blame.blame = LoadState::from_result(result);
                cx.notify();
            });
        });
        self.browser.blame = Some(BlameState {
            key,
            blame: match kept {
                Some(blame) => LoadState::Ready(blame),
                None => LoadState::Loading,
            },
            task: Some(task),
            hover: None,
            geometry,
        });
    }

    // ---- actions -------------------------------------------------------------

    /// A file is on screen in the Files panel of a repository; else says
    /// why `what` cannot be done.
    fn file_on_screen(&mut self, what: &str, cx: &mut Context<Self>) -> bool {
        if self.folder.is_some() {
            self.flash(format!("A folder without Git has no {what}"), false, cx);
            return false;
        }
        if self.tab != ReviewTab::Files || !self.review_shown() || self.browser.shown.is_none() {
            self.flash(format!("Open a file in Files to see its {what}"), false, cx);
            return false;
        }
        true
    }

    pub(in crate::app) fn toggle_blame(
        &mut self,
        _: &ToggleBlame,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_on_screen("blame", cx) {
            self.set_blame(!self.browser.blame_on, cx);
        }
    }

    fn set_blame(&mut self, on: bool, cx: &mut Context<Self>) {
        self.browser.blame_on = on;
        cx.notify();
    }

    pub(in crate::app) fn toggle_file_versions(
        &mut self,
        _: &ToggleFileVersions,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_on_screen("versions", cx) {
            self.set_versions(!self.browser.versions_on, cx);
        }
    }

    /// Shows or hides the versions; hidden, the working tree's file shows
    /// again.
    fn set_versions(&mut self, on: bool, cx: &mut Context<Self>) {
        self.browser.versions_on = on;
        self.browser.versions_picker_open = false;
        if !on && let Some(versions) = &mut self.browser.versions {
            versions.at = None;
            versions.pending = 0;
        }
        cx.notify();
    }

    pub(in crate::app) fn older_file_version(
        &mut self,
        _: &OlderFileVersion,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_on_screen("versions", cx) {
            self.step_version(1, cx);
        }
    }

    pub(in crate::app) fn newer_file_version(
        &mut self,
        _: &NewerFileVersion,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_on_screen("versions", cx) {
            self.step_version(-1, cx);
        }
    }

    /// Steps `delta` versions older (negative: newer), showing the versions
    /// first if they are hidden. Before the history is in, the steps wait.
    fn step_version(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.versions_unavailable().is_some() {
            return;
        }
        self.browser.versions_on = true;
        let dirty = self.browser.shown_dirty;
        let Some(versions) = self.versions_for_shown() else {
            return;
        };
        let Some(history) = versions.history.value().cloned() else {
            versions.pending += delta;
            cx.notify();
            return;
        };
        let steps = Steps::new(&history, dirty);
        let from = steps.position(versions.at.as_deref()).unwrap_or(0);
        let to = from
            .saturating_add_signed(delta)
            .min(steps.len().saturating_sub(1));
        versions.at = steps.at(to);
        self.ensure_version_read(cx);
        cx.notify();
    }

    /// Shows the file as commit `sha` left it (`None`: the working tree's).
    fn show_version(&mut self, sha: Option<String>, cx: &mut Context<Self>) {
        self.browser.versions_on = true;
        self.browser.versions_picker_open = false;
        let dirty = self.browser.shown_dirty;
        let Some(versions) = self.versions_for_shown() else {
            return;
        };
        // The newest commit of a file without changes is the working tree's.
        let newest = versions
            .history
            .value()
            .and_then(|history| history.first())
            .map(|r| r.commit.sha.as_str());
        versions.at = sha.filter(|sha| dirty || Some(sha.as_str()) != newest);
        self.ensure_version_read(cx);
        cx.notify();
    }

    /// Shows the version before commit `sha`'s.
    fn show_version_before(&mut self, sha: &str, cx: &mut Context<Self>) {
        let dirty = self.browser.shown_dirty;
        let Some(versions) = self.versions_for_shown() else {
            return;
        };
        let Some(history) = versions.history.value().cloned() else {
            self.flash("The file's history is still being read", false, cx);
            return;
        };
        let steps = Steps::new(&history, dirty);
        match steps.position(Some(sha)) {
            Some(step) if step + 1 < steps.len() => {
                let at = steps.at(step + 1);
                self.show_version(at, cx);
            }
            Some(_) => self.flash("That commit added the file", false, cx),
            None => self.flash("That commit is not among the file's versions", false, cx),
        }
    }

    fn open_commit_in_history(&mut self, sha: String, cx: &mut Context<Self>) {
        self.set_tab(ReviewTab::History, cx);
        self.select_commit(sha, cx);
    }

    // ---- rendering -----------------------------------------------------------

    /// The file bar's Blame and Versions toggles (in a repository).
    pub(super) fn render_history_toggles(
        &self,
        read: Option<&Read>,
        cx: &mut Context<Self>,
    ) -> [Button; 2] {
        let blame_off = self.blame_unavailable(read);
        let blame_on = self.browser.blame_on && blame_off.is_none();
        let blame = Button::new("file-blame")
            .icon(IconName::UserRoundPen)
            .xsmall()
            .ghost()
            .disabled(blame_off.is_some())
            .selected(blame_on)
            .tooltip(match blame_off {
                Some(why) => why.to_string(),
                None if blame_on => format!("Hide who changed each line ({MOD}-alt-b)"),
                None => format!("Show who last changed each line ({MOD}-alt-b)"),
            })
            .on_click(cx.listener(|this, _, _, cx| {
                let on = !this.browser.blame_on;
                this.set_blame(on, cx);
            }));
        let versions_off = self.versions_unavailable();
        let versions_on = self.browser.versions_on && versions_off.is_none();
        let versions = Button::new("file-versions")
            .icon(IconName::RotateCcwClock)
            .xsmall()
            .ghost()
            .disabled(versions_off.is_some())
            .selected(versions_on)
            .tooltip(match versions_off {
                Some(why) => why.to_string(),
                None if versions_on => {
                    format!("Back to the working tree's file ({MOD}-alt-v)")
                }
                None => format!("Step through the file's earlier versions ({MOD}-alt-v)"),
            })
            .on_click(cx.listener(|this, _, _, cx| {
                let on = !this.browser.versions_on;
                this.set_versions(on, cx);
            }));
        [blame, versions]
    }

    /// The versions' bar under the file's: Older, Newer, the picker, and
    /// the version shown (its subject, author, age, id), with its commit
    /// in History.
    pub(super) fn render_versions_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.browser.shown.as_ref()?;
        if !self.browser.versions_on
            || self.folder.is_some()
            || self.versions_unavailable().is_some()
        {
            return None;
        }
        let theme = cx.theme().clone();
        let versions = self
            .browser
            .versions
            .as_ref()
            .filter(|versions| versions.is_for(shown));
        let history = versions.and_then(|versions| versions.history.value().cloned());
        let error = versions.and_then(|versions| versions.history.error().map(str::to_string));
        let at = versions.and_then(|versions| versions.at.clone());
        let steps = history
            .as_deref()
            .map(|history| Steps::new(history, self.browser.shown_dirty));
        let position = steps
            .as_ref()
            .and_then(|steps| steps.position(at.as_deref()));
        let count = steps.as_ref().map_or(0, Steps::len);
        let loading = history.is_none();
        let older_off = match position {
            _ if loading => Some("Reading the file's history".to_string()),
            Some(step) if step + 1 >= count => Some("This is the file's first version".to_string()),
            _ => None,
        };
        let newer_off = match position {
            _ if loading => Some("Reading the file's history".to_string()),
            Some(0) if steps.as_ref().is_some_and(|s| s.working_tree) => {
                Some("This is the working tree's file".to_string())
            }
            Some(0) => Some("This is the file's newest version".to_string()),
            _ => None,
        };
        let older = Button::new("version-older")
            .flex_none()
            .icon(IconName::ChevronLeft)
            .xsmall()
            .ghost()
            .disabled(older_off.is_some())
            .tooltip(older_off.unwrap_or_else(|| format!("Show the older version ({MOD}-alt-[)")))
            .on_click(cx.listener(|this, _, _, cx| this.step_version(1, cx)));
        let newer = Button::new("version-newer")
            .flex_none()
            .icon(IconName::ChevronRight)
            .xsmall()
            .ghost()
            .disabled(newer_off.is_some())
            .tooltip(newer_off.unwrap_or_else(|| format!("Show the newer version ({MOD}-alt-])")))
            .on_click(cx.listener(|this, _, _, cx| this.step_version(-1, cx)));
        let bar = toolbar(&theme)
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .gap_1()
            .child(older)
            .child(newer)
            .child(self.render_versions_picker(steps.as_ref(), position, count, cx));
        let Some(steps) = steps else {
            let info = match error {
                Some(error) => h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme.danger)
                            .child("History unavailable"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(crate::selectable::SelectableLabel::new(
                                "versions-error",
                                self.browser.sha_selection.clone(),
                                error,
                                Vec::new(),
                            )),
                    )
                    .child(
                        Button::new("versions-retry")
                            .label("Retry")
                            .xsmall()
                            .ghost()
                            .tooltip("Read the file's history again")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(versions) = &mut this.browser.versions {
                                    versions.invalidate();
                                }
                                cx.notify();
                            })),
                    ),
                None => h_flex().flex_1().min_w_0().child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Reading the file's history…"),
                ),
            };
            return Some(bar.child(info).into_any_element());
        };
        let commit = position.and_then(|step| steps.commit(step));
        let info = match commit {
            None if position.is_none() => h_flex().flex_1().min_w_0().child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child("A commit outside the file's versions"),
            ),
            None => h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .text_sm()
                .child(
                    Icon::new(IconName::File)
                        .small()
                        .text_color(theme.muted_foreground),
                )
                .child(div().flex_none().child("Working tree"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(if steps.history.is_empty() {
                            "No commit has this file yet"
                        } else {
                            "Changes not committed yet"
                        }),
                ),
            Some(revision) => {
                let c = &revision.commit;
                let avatar = self.avatars.get(&c.email.to_ascii_lowercase()).cloned();
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap_2()
                    .text_sm()
                    .child(author_avatar(0, c, avatar, &theme))
                    .when_some(c.agent, |el, agent| {
                        el.child(div().flex_none().child(
                            crate::icons::agent_icon(crate::icons::commit_provider(agent)).xsmall(),
                        ))
                    })
                    // When narrow the subject keeps some room; author and
                    // age give theirs first, then the id.
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(80.))
                            .truncate()
                            .child(c.subject.clone()),
                    )
                    .child(
                        div()
                            .flex_initial()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("{} · {}", c.author, relative_time(c.time))),
                    )
                    .child(
                        div()
                            .id("version-sha")
                            .flex_initial()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.muted_foreground)
                            .child(crate::selectable::SelectableLabel::new(
                                "version-sha-text",
                                self.browser.sha_selection.clone(),
                                c.short_sha().to_string(),
                                Vec::new(),
                            )),
                    )
            }
        };
        let sha = commit.map(|revision| revision.commit.sha.clone());
        let in_history = Button::new("version-in-history")
            .icon(IconName::GitCommitVertical)
            .xsmall()
            .ghost()
            .flex_none()
            .disabled(sha.is_none())
            .tooltip(if sha.is_some() {
                "Open this commit in History"
            } else {
                "Not committed yet: no commit to open"
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(sha) = sha.clone() {
                    this.open_commit_in_history(sha, cx);
                }
            }));
        Some(bar.child(info).child(in_history).into_any_element())
    }

    /// The button naming the step shown (`3 of 27`) and its popover: every
    /// version, a click shows it.
    fn render_versions_picker(
        &self,
        steps: Option<&Steps<'_>>,
        position: Option<usize>,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let label = match (position, count) {
            (_, 0) => "– of –".to_string(),
            (Some(step), count) => format!("{} of {count}", step + 1),
            (None, count) => format!("– of {count}"),
        };
        let open = self.browser.versions_picker_open && steps.is_some();
        let trigger = Button::new("versions-picker")
            .icon(IconName::ChevronsUpDown)
            .label(label)
            .xsmall()
            .ghost()
            .flex_none()
            .disabled(steps.is_none())
            .selected(open)
            .tooltip(if steps.is_some() {
                "Pick a version of the file, newest first"
            } else {
                "Reading the file's history"
            });
        // The rows, read now: the popover draws from them.
        let rows: Arc<Vec<PickerRow>> = Arc::new(match steps.filter(|_| open) {
            Some(steps) => (0..steps.len())
                .map(|step| {
                    let commit = steps.commit(step).map(|r| r.commit.clone());
                    let avatar = commit
                        .as_ref()
                        .and_then(|c| self.avatars.get(&c.email.to_ascii_lowercase()).cloned());
                    PickerRow {
                        at: steps.at(step),
                        commit,
                        avatar,
                        current: position == Some(step),
                        untracked: steps.history.is_empty(),
                    }
                })
                .collect(),
            None => Vec::new(),
        });
        let app = cx.entity().downgrade();
        let on_change = app.clone();
        let scroll = self.browser.versions_scroll.clone();
        let scroll_to_current = self.browser.versions_scroll_to_current.clone();
        Popover::new("versions-picker-popover")
            .anchor(Anchor::TopLeft)
            .open(open)
            .on_open_change(move |open, _, cx| {
                let open = *open;
                on_change
                    .update(cx, |this, cx| {
                        this.browser.versions_picker_open = open;
                        this.browser.versions_scroll_to_current.set(open);
                        cx.notify();
                    })
                    .ok();
            })
            .trigger(trigger)
            .p_0()
            .overflow_hidden()
            .content(move |_, _, _| {
                let rows = rows.clone();
                let app = app.clone();
                let theme = theme.clone();
                let height = rows.len().clamp(1, PICKER_ROWS) as f32 * PICKER_ROW_HEIGHT;
                if scroll_to_current.replace(false)
                    && let Some(current) = rows.iter().position(|row| row.current)
                {
                    scroll.scroll_to_item(current, ScrollStrategy::Center);
                }
                uniform_list("versions-picker-rows", rows.len(), {
                    move |range, _, _| {
                        range
                            .filter_map(|ix| rows.get(ix).map(|row| (ix, row)))
                            .map(|(ix, row)| picker_row(ix, row, &app, &theme))
                            .collect::<Vec<_>>()
                    }
                })
                .track_scroll(&scroll)
                .w(px(PICKER_WIDTH))
                .h(px(height))
                .py_1()
            })
            .into_any_element()
    }

    /// The code beside its blame column, with a notice above when blame
    /// failed. `commit`: the version's commit and the file's path there.
    pub(super) fn render_blamed(
        &mut self,
        code: AnyElement,
        key: ReadKey,
        text: &SharedString,
        commit: Option<(String, String)>,
        file_width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = match commit {
            Some((sha, path)) => Target::Commit { sha, path },
            None => Target::Contents(text.clone()),
        };
        self.ensure_blame(key, target, cx);
        let theme = cx.theme().clone();
        let error = self
            .browser
            .blame
            .as_ref()
            .and_then(|blame| blame.blame.error().map(str::to_string));
        let notice = error
            .map(|error| self.render_data_notice("Blame unavailable", Some(&error), false, cx));
        let width = (file_width * 0.4).clamp(BLAME_MIN_WIDTH, BLAME_MAX_WIDTH);
        let column = self.render_blame_column(width, &theme, cx);
        v_flex()
            .size_full()
            .min_w_0()
            .children(notice)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .items_start()
                    .child(column)
                    .child(div().flex_1().min_w_0().h_full().child(code)),
            )
            .into_any_element()
    }

    /// The blame column: painted level with the editor's rows as they are
    /// this frame. Hover marks a change, a click shows its version, the
    /// wheel scrolls the code, a right click opens the change's menu.
    fn render_blame_column(
        &self,
        width: f32,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let column = div()
            .id("blame-column")
            .flex_none()
            .w(px(width))
            .h_full()
            .overflow_hidden()
            .border_r_1()
            .border_color(theme.border);
        let Some(state) = &self.browser.blame else {
            return column.into_any_element();
        };
        let Some(blamed) = state.blame.value().cloned() else {
            let note = if state.blame.is_loading() {
                "Reading blame…"
            } else {
                ""
            };
            return column
                .px_2()
                .pt_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(note)
                .into_any_element();
        };
        let editor = self.browser.editor.clone();
        let geometry = state.geometry.clone();
        let hover = state.hover;
        let colors = BlameColors {
            text: theme.foreground,
            muted: theme.muted_foreground,
            line: theme.border,
            hover: theme.list_hover,
            new: theme.blue,
            uncommitted: theme.warning,
        };
        let painted = blamed.clone();
        let paint_geometry = geometry.clone();
        let wheel_editor = editor.clone();
        let menu_owner = cx.entity().downgrade();
        column
            .cursor_pointer()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.hover_blame(Some(event.position), cx);
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.hover_blame(None, cx);
                }
            }))
            // The menu names the change under the pointer, moved or not.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.hover_blame(Some(event.position), cx);
                }),
            )
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                if let Some(commit) = this.blame_commit_at(event.position()) {
                    let at = (!commit.uncommitted).then_some(commit.sha);
                    this.show_version(at, cx);
                }
            }))
            .on_scroll(move |event: &ScrollEvent, _, cx| {
                wheel_editor.update(cx, |state, cx| {
                    let line_height = state.line_height().unwrap_or(px(20.));
                    let mut offset = state.scroll_offset();
                    offset.y += event.delta.pixel_delta(line_height).y;
                    state.set_scroll_offset(offset, cx);
                });
            })
            .context_menu(move |menu, _, cx| {
                let Some(app) = menu_owner.upgrade() else {
                    return menu;
                };
                let commit = {
                    let this = app.read(cx);
                    this.browser
                        .blame
                        .as_ref()
                        .and_then(|blame| Some((blame.hover?, blame.blame.value()?.clone())))
                        .and_then(|(run, blamed)| {
                            let run = blamed.blame.runs.get(run)?;
                            blamed.blame.commits.get(run.commit).cloned()
                        })
                };
                let Some(commit) = commit else {
                    return menu;
                };
                blame_menu(menu, &menu_owner, commit)
            })
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        paint_blame(
                            bounds,
                            &painted,
                            hover,
                            &editor,
                            &paint_geometry,
                            &colors,
                            window,
                            cx,
                        );
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }

    /// The commit of the change at window point `position` in the column.
    fn blame_commit_at(&self, position: Point<Pixels>) -> Option<sg_git::BlameCommit> {
        let blame = self.browser.blame.as_ref()?;
        let line = blame.geometry.get()?.line_at(position.y)?;
        let blamed = blame.blame.value()?;
        let run = blamed.blame.run_at(line)?;
        blamed.blame.commits.get(run.commit).cloned()
    }

    /// Marks the change under the pointer (`None`: it left the column).
    fn hover_blame(&mut self, position: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let Some(blame) = self.browser.blame.as_mut() else {
            return;
        };
        let run = position.and_then(|position| {
            let line = blame.geometry.get()?.line_at(position.y)?;
            let runs = &blame.blame.value()?.blame.runs;
            let ix = runs.partition_point(|run| run.start + run.len <= line);
            runs.get(ix).filter(|run| run.start <= line).map(|_| ix)
        });
        if blame.hover != run {
            blame.hover = run;
            cx.notify();
        }
    }

    /// `SUPERGIT_DEBUG_FILE_BLAME=1`, `SUPERGIT_DEBUG_FILE_VERSION=<steps>`
    /// and `SUPERGIT_DEBUG_FILE_VERSIONS_PICKER=1` (screenshot builds, with
    /// `SUPERGIT_DEBUG_FILE`): blame on, that many versions back, the
    /// picker open.
    #[cfg(feature = "screenshot")]
    pub(super) fn debug_history_once(&mut self, worktree: &Path, path: String) {
        let set = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        self.browser.blame_on = set("SUPERGIT_DEBUG_FILE_BLAME").is_some();
        if let Some(steps) = set("SUPERGIT_DEBUG_FILE_VERSION") {
            self.browser.versions_on = true;
            let mut versions = Versions::new(worktree.to_path_buf(), path);
            versions.pending = steps.parse().unwrap_or(0);
            self.browser.versions = Some(versions);
        }
        self.browser.versions_picker_open = set("SUPERGIT_DEBUG_FILE_VERSIONS_PICKER").is_some();
        self.browser
            .versions_scroll_to_current
            .set(self.browser.versions_picker_open);
    }
}

/// One version in the picker.
struct PickerRow {
    /// What picking it shows (`None`: the working tree's file).
    at: Option<String>,
    /// Its commit; `None`: the working tree's file.
    commit: Option<sg_git::Commit>,
    avatar: Option<PathBuf>,
    current: bool,
    /// The file has no commit yet.
    untracked: bool,
}

fn picker_row(
    ix: usize,
    row: &PickerRow,
    app: &WeakEntity<SuperGitApp>,
    theme: &gpui_kit::component::Theme,
) -> Stateful<Div> {
    let at = row.at.clone();
    let app = app.clone();
    let line = h_flex()
        .id(("version-row", ix))
        .h(px(PICKER_ROW_HEIGHT))
        .w_full()
        .px_3()
        .gap_2()
        .text_sm()
        .cursor_pointer()
        .when(row.current, |el| el.bg(theme.list_active))
        .hover(|el| el.bg(theme.list_hover))
        .on_click(move |_, _, cx| {
            let at = at.clone();
            app.update(cx, |this, cx| this.show_version(at, cx)).ok();
        });
    match &row.commit {
        None => line
            .child(
                Icon::new(IconName::File)
                    .small()
                    .text_color(theme.muted_foreground),
            )
            .child(div().flex_none().child("Working tree"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(if row.untracked {
                        "No commit has this file yet"
                    } else {
                        "Changes not committed yet"
                    }),
            ),
        Some(c) => {
            line.child(author_avatar(ix, c, row.avatar.clone(), theme))
                .when_some(c.agent, |el, agent: CommitAgent| {
                    el.child(div().flex_none().child(
                        crate::icons::agent_icon(crate::icons::commit_provider(agent)).xsmall(),
                    ))
                })
                .child(div().flex_1().min_w_0().truncate().child(c.subject.clone()))
                .child(
                    div()
                        .flex_none()
                        .w(px(32.))
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(relative_time(c.time)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(c.short_sha().to_string()),
                )
        }
    }
}

/// A change's menu in the blame column.
fn blame_menu(
    menu: PopupMenu,
    owner: &WeakEntity<SuperGitApp>,
    commit: sg_git::BlameCommit,
) -> PopupMenu {
    if commit.uncommitted {
        return menu.item(item(
            owner,
            "Show the Working Tree's File",
            |this, _, cx| this.show_version(None, cx),
        ));
    }
    let (show, before, history) = (commit.sha.clone(), commit.sha.clone(), commit.sha.clone());
    menu.item(item(owner, "Show This Version", move |this, _, cx| {
        this.show_version(Some(show.clone()), cx)
    }))
    .item(item(
        owner,
        "Show the Version Before",
        move |this, _, cx| this.show_version_before(&before, cx),
    ))
    .separator()
    .item(item(owner, "Open Commit in History", move |this, _, cx| {
        this.open_commit_in_history(history.clone(), cx)
    }))
    .item(copy_item(
        owner,
        "Copy Commit ID",
        Some(commit.sha),
        "Commit ID copied",
    ))
}

#[derive(Clone, Copy)]
struct BlameColors {
    text: Hsla,
    muted: Hsla,
    line: Hsla,
    hover: Hsla,
    new: Hsla,
    uncommitted: Hsla,
}

/// Paints the changes on screen, level with the editor's rows: a line
/// over each, a bar bluer the newer it is, its author and age on the first
/// row in sight and its subject on the second. Remembers where the rows
/// are.
#[expect(
    clippy::too_many_arguments,
    reason = "a paint callback draws from state captured at render"
)]
fn paint_blame(
    bounds: Bounds<Pixels>,
    blamed: &Blamed,
    hover: Option<usize>,
    editor: &Entity<EditorState>,
    geometry: &Cell<Option<Geometry>>,
    colors: &BlameColors,
    window: &mut Window,
    cx: &mut App,
) {
    let (top, line_height) = {
        let state = editor.read(cx);
        match (state.text_bounds(), state.line_height()) {
            (Some(text), Some(line_height)) if line_height > px(0.) => (text.top(), line_height),
            _ => return,
        }
    };
    let rows = Geometry { top, line_height };
    geometry.set(Some(rows));
    let blame = &blamed.blame;
    let first = rows.line_at(bounds.top()).unwrap_or(0);
    let start = blame
        .runs
        .partition_point(|run| run.start + run.len <= first);
    let font = window.text_style().font();
    let font_size = rems(0.75).to_pixels(window.rem_size());
    let left = bounds.left() + px(10.);
    let right = bounds.right() - px(8.);
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for (ix, run) in blame.runs.iter().enumerate().skip(start) {
            let y = top + line_height * run.start as f32;
            if y >= bounds.bottom() {
                break;
            }
            let height = line_height * run.len as f32;
            let Some(commit) = blame.commits.get(run.commit) else {
                continue;
            };
            if hover == Some(ix) {
                window.paint_quad(fill(
                    Bounds::new(point(bounds.left(), y), size(bounds.size.width, height)),
                    colors.hover,
                ));
            }
            if run.start > 0 {
                window.paint_quad(fill(
                    // A hairline: one window pixel at any zoom.
                    Bounds::new(
                        point(bounds.left(), y),
                        size(bounds.size.width, gpui_kit::px(1.)),
                    ),
                    colors.line,
                ));
            }
            let age = blamed.ages.get(run.commit).copied().unwrap_or(0.);
            let bar = if commit.uncommitted {
                colors.uncommitted
            } else {
                colors.line.blend(colors.new.opacity(0.2 + 0.8 * age))
            };
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.left() + px(2.), y + px(2.)),
                    size(px(3.), height - px(4.)),
                ),
                bar,
            ));
            // A change scrolled partly away keeps its label in sight, at
            // the column's top, until its last row.
            let label = y.max(bounds.top()).min(y + height - line_height);
            let (name, when) = if commit.uncommitted {
                ("Not committed yet".to_string(), String::new())
            } else {
                (commit.author.clone(), relative_time(commit.time))
            };
            let mut name_right = right;
            if !when.is_empty() {
                let when = shape(&when, colors.muted, &font, font_size, window);
                name_right = right - when.width - px(6.);
                let _ = when.paint(
                    point(right - when.width, label),
                    line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
            let name = fit(
                &name,
                name_right - left,
                colors.text,
                &font,
                font_size,
                window,
            );
            let _ = name.paint(
                point(left, label),
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
            if label + line_height * 2. <= y + height && !commit.uncommitted {
                let subject = fit(
                    &commit.summary,
                    right - left,
                    colors.muted,
                    &font,
                    font_size,
                    window,
                );
                let _ = subject.paint(
                    point(left, label + line_height),
                    line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
    });
}

fn shape(text: &str, color: Hsla, font: &Font, size: Pixels, window: &Window) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(SharedString::from(text.to_string()), size, &[run], None)
}

/// `text` shaped, cut by characters with an ellipsis to fit `width`.
fn fit(
    text: &str,
    width: Pixels,
    color: Hsla,
    font: &Font,
    size: Pixels,
    window: &Window,
) -> ShapedLine {
    let line = shape(text, color, font, size, window);
    if line.width <= width {
        return line;
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut low, mut high) = (0, chars.len());
    while low < high {
        let mid = (low + high).div_ceil(2);
        let cut: String = chars[..mid].iter().collect::<String>() + "…";
        if shape(&cut, color, font, size, window).width <= width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let cut: String = chars[..low].iter().collect::<String>() + "…";
    shape(&cut, color, font, size, window)
}

#[cfg(test)]
mod tests {
    use sg_git::{Commit, FileRevision};

    use super::Steps;

    fn revision(sha: &str) -> FileRevision {
        FileRevision {
            commit: Commit {
                sha: sha.to_string(),
                parents: Vec::new(),
                author: String::new(),
                email: String::new(),
                time: 0,
                subject: String::new(),
                refs: Vec::new(),
                agent: None,
            },
            path: "f".to_string(),
        }
    }

    #[test]
    fn the_working_tree_is_a_step_only_while_it_has_changes() {
        let history = [revision("c3"), revision("c2"), revision("c1")];
        let clean = Steps::new(&history, false);
        assert_eq!(clean.len(), 3);
        // The working tree's file is the newest commit's.
        assert_eq!(clean.position(None), Some(0));
        assert_eq!(clean.commit(0).map(|r| r.commit.sha.as_str()), Some("c3"));
        assert_eq!(clean.at(0), None);
        assert_eq!(clean.at(1).as_deref(), Some("c2"));
        assert_eq!(clean.position(Some("c1")), Some(2));

        let dirty = Steps::new(&history, true);
        assert_eq!(dirty.len(), 4);
        assert!(dirty.commit(0).is_none());
        assert_eq!(dirty.at(1).as_deref(), Some("c3"));
        assert_eq!(dirty.position(Some("c3")), Some(1));
        assert_eq!(dirty.position(Some("gone")), None);

        // No commit yet: the working tree's file alone.
        let new = Steps::new(&[], false);
        assert_eq!(new.len(), 1);
        assert_eq!(new.at(0), None);
    }
}
