//! The Files panel (`ReviewTab::Files`, `MOD-shift-e`): the worktree's
//! files as a folder tree — what Git tracks, untracked files and, dimmed
//! and marked, what its ignore rules leave out (`sg_git::list_files`; a
//! folder without Git, whose only plugin this is, read by its `.gitignore`
//! files: `sg_git::list_folder_files`). A folder ignored whole is one row
//! whose contents are listed while it is open (opening it lists them at
//! once). Searchable by path. A file picked in
//! it opens right of it, as a diff beside its file list (the bar's first
//! button hides the tree), read-only: code with syntax colors and line
//! numbers in gpui-kit's `Editor` (selection, `MOD-f` search), Markdown
//! rendered (`MOD-f` finds in it too: `files/find.rs`) and CSV as a table (`files/csv.rs`), each with its source a
//! click away. Changed files carry their status
//! letter, folders that hold changes a dot.
//!
//! While the panel is on screen the listing and the shown file are read
//! again at every poll, so an agent's edits show up (the code keeps its
//! scroll). Per worktree, the open folders and the shown file are saved
//! (`WorktreeView::browser_dirs`, `browser_file`).
//!
//! A file reference clicked in a conversation's answer opens here
//! (`open_file_link`, found by `file_links::resolve`), its lines selected.
//! In a repository the file's bar also offers blame (who last changed each
//! line, in a column beside the code) and its versions, stepped through
//! like Emacs' git-timemachine (`files/versions.rs`).

use std::collections::BTreeSet;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::component::text::{TextView, TextViewState};
use sg_git::{FileKind, WorktreeFile};

use super::tree_menus::{copy_item, item};
use super::*;
use crate::file_links::{self, Lines};
use crate::file_tree::Tree;

mod csv;
mod find;
mod versions;

pub(crate) use csv::{CopyTableSelection, SelectAllCells, TABLE_KEY_CONTEXT};
pub(crate) use find::{CloseFindInFile, FindInFile, MARKDOWN_KEY_CONTEXT};
use gpui_kit::component::table::TableState;
pub(crate) use versions::{NewerFileVersion, OlderFileVersion, ToggleBlame, ToggleFileVersions};

/// Larger files are not shown: the editor handles about 50k lines.
const MAX_PREVIEW_BYTES: u64 = 2 * 1024 * 1024;
/// Git's test for binary content: a NUL among the first bytes.
const BINARY_PROBE: usize = 8000;
/// Worktrees whose last listing is kept besides the shown one: switching
/// back to them shows their tree at once (then lists again).
const CACHED_LISTINGS: usize = 6;
/// Rows of code kept above the lines a link names.
const LINES_ABOVE_LINK: usize = 4;

actions!(
    supergit,
    [
        /// Show or hide the Files panel (`MOD-shift-e`).
        ToggleFiles
    ]
);

struct Listing {
    files: Vec<WorktreeFile>,
    truncated: bool,
    tree: Tree,
    /// The ignored folders listed, without the trailing `/`.
    ignored_dirs: HashSet<String>,
}

impl Listing {
    /// How the row of `file` shows that Git ignores it.
    fn ignore(&self, file: &WorktreeFile) -> Ignore {
        if !matches!(file.kind, FileKind::Ignored | FileKind::IgnoredDir) {
            return Ignore::No;
        }
        let mut path = file.path.trim_end_matches('/');
        while let Some((parent, _)) = path.rsplit_once('/') {
            if self.ignored_dirs.contains(parent) {
                return Ignore::Inside;
            }
            path = parent;
        }
        Ignore::Marked
    }
}

/// Whether a row's path is one Git ignores, and whether the row says so:
/// only where the ignoring starts, not on every row inside an ignored
/// folder. Both draw the name dimmed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ignore {
    No,
    /// Inside an ignored folder.
    Inside,
    /// Ignored itself, in a folder that is not.
    Marked,
}

/// The tree's rows on screen and the query they were built for; built
/// again when the listing, the open folders or the query change.
struct Rows {
    query: String,
    rows: Vec<TreeRow>,
    /// Files matching the query (`None` without one).
    matched: Option<usize>,
}

/// A file as read: its worktree, its path there and which read.
type ReadKey = (PathBuf, String, ReadId);

/// Which read of a file: the working tree's (its stamp on disk) or a
/// commit's (its id).
#[derive(Clone, PartialEq, Eq)]
enum ReadId {
    Disk(Stamp),
    Commit(String),
}

/// A file's size and modification time as read: another stamp on disk
/// means it changed.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

enum Content {
    Text {
        text: SharedString,
        /// The language as syntect names it; `None`: plain text.
        language: Option<&'static str>,
        /// A CSV file's values, parsed as it was read.
        table: Option<Arc<csv::Table>>,
    },
    Binary {
        size: u64,
    },
    TooLarge {
        size: u64,
    },
    /// A submodule's checkout (or another folder).
    Folder,
}

struct Read {
    stamp: Stamp,
    content: Content,
}

/// Lines a link named in a file, selected once the editor holds it.
struct Goto {
    worktree: PathBuf,
    path: String,
    lines: Lines,
}

/// The file shown under the tree.
struct Shown {
    worktree: PathBuf,
    path: String,
    read: LoadState<Arc<Read>>,
    /// When it was last read or found unchanged; `None`: due.
    checked_at: Option<Instant>,
}

pub(super) struct Browser {
    /// Filters the tree by path.
    search: Entity<InputState>,
    listing: LoadState<Arc<Listing>>,
    /// The last listing of other worktrees, the most recent last.
    cached: Vec<(PathBuf, Arc<Listing>)>,
    /// The worktree `listing` lists.
    listed: Option<PathBuf>,
    /// When the listing was last asked for; `None`: due.
    listed_at: Option<Instant>,
    /// How long the last listing took, waiting for a thread included: a
    /// slow one (a big folder walked file by file) comes again less often.
    list_took: Duration,
    list_task: Option<Task<()>>,
    rows: Option<Rows>,
    /// The query the list was last scrolled for: another starts at the top.
    scrolled_for: String,
    /// The shown file changed: scroll its row into view once the rows are
    /// built.
    reveal: bool,
    /// Paths of changed files and their state; folders holding any.
    marks: HashMap<String, FileState>,
    changed_dirs: HashSet<String>,
    scroll: UniformListScrollHandle,
    shown: Option<Shown>,
    read_task: Option<Task<()>>,
    /// The code of the shown file, read-only.
    editor: Entity<EditorState>,
    /// Lines to select in the shown file once it is in the editor.
    goto: Option<Goto>,
    /// A search for the tree to start (a link several files answer to).
    query: Option<String>,
    /// What the editor holds: the read it was filled from.
    in_editor: Option<ReadKey>,
    /// The shown Markdown, rendered: kept here so find can mark its text.
    markdown: Entity<TextViewState>,
    /// What `markdown` holds: the read it was given.
    in_markdown: Option<ReadKey>,
    /// Find in the rendered Markdown.
    find: find::Find,
    /// Markdown and CSV show as their source rather than rendered.
    source: bool,
    /// The CSV table on screen and the read it was built from.
    table: Option<(ReadKey, Entity<TableState<csv::CsvDelegate>>)>,
    /// Long lines wrap in the code (not beside blame).
    wrap: bool,
    /// Whether the editor wraps now.
    editor_wrap: bool,
    /// The tree over the shown file.
    layout: Entity<ResizableState>,
    /// The shown file's path in its bar: selectable, `cmd-c`.
    path_selection: gpui_kit::base::TextSelectionHandle,
    /// Who last changed each line, in a column beside the code.
    blame_on: bool,
    blame: Option<versions::BlameState>,
    /// The file's versions, stepped through in a bar under the file's.
    versions_on: bool,
    versions: Option<versions::Versions>,
    versions_picker_open: bool,
    versions_scroll: UniformListScrollHandle,
    /// The picker was opened: its list scrolls to the version shown once.
    versions_scroll_to_current: Rc<std::cell::Cell<bool>>,
    /// The shown version's commit id in its bar: selectable.
    sha_selection: gpui_kit::base::TextSelectionHandle,
    /// The shown file differs from its last commit (as the last render
    /// saw it): the working tree's version is a step of its own.
    shown_dirty: bool,
    _subscription: Subscription,
}

impl Browser {
    /// `focus`: the window's, which a selection in the path takes so
    /// `cmd-c` reaches the window's copy (as the header's title does).
    pub(super) fn new(
        window: &mut Window,
        focus: &FocusHandle,
        cx: &mut Context<SuperGitApp>,
    ) -> Self {
        let search = cx.new(|cx| {
            let search = InputState::new(window, cx).placeholder("Search files by path");
            // `SUPERGIT_DEBUG_FILES_SEARCH=<query>` (screenshot builds)
            // starts with that query.
            #[cfg(feature = "screenshot")]
            let search = match std::env::var("SUPERGIT_DEBUG_FILES_SEARCH") {
                Ok(query) => search.default_value(query),
                Err(_) => search,
            };
            search
        });
        let subscription = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let editor = cx.new(|cx| EditorState::new(window, cx).folding(false));
        let markdown = cx.new(|cx| TextViewState::markdown("", cx));
        // A parse landed: the matches are searched for again.
        cx.observe(&markdown, |this, _, cx| this.observe_markdown(cx))
            .detach();
        let find = find::Find::new(window, cx);
        let path_selection = gpui_kit::base::TextSelectionHandle::new("", cx);
        let sha_selection = gpui_kit::base::TextSelectionHandle::new("", cx);
        for handle in [&path_selection, &sha_selection] {
            handle.focus_with(
                {
                    let focus = focus.clone();
                    move |window, cx| window.focus(&focus, cx)
                },
                cx,
            );
        }
        Self {
            search,
            listing: LoadState::Loading,
            cached: Vec::new(),
            listed: None,
            listed_at: None,
            list_took: Duration::ZERO,
            list_task: None,
            rows: None,
            scrolled_for: String::new(),
            reveal: false,
            marks: HashMap::new(),
            changed_dirs: HashSet::new(),
            scroll: UniformListScrollHandle::new(),
            shown: None,
            read_task: None,
            editor,
            goto: None,
            query: None,
            in_editor: None,
            markdown,
            in_markdown: None,
            find,
            source: false,
            table: None,
            wrap: false,
            editor_wrap: false,
            layout: cx.new(|_| ResizableState::default()),
            path_selection,
            blame_on: false,
            blame: None,
            versions_on: false,
            versions: None,
            versions_picker_open: false,
            versions_scroll: UniformListScrollHandle::new(),
            versions_scroll_to_current: Rc::default(),
            sha_selection,
            shown_dirty: false,
            _subscription: subscription,
        }
    }

    /// Another project: nothing listed or shown is its.
    pub(super) fn reset(&mut self, cx: &mut App) {
        self.listing = LoadState::Loading;
        self.cached.clear();
        self.listed = None;
        self.listed_at = None;
        self.list_took = Duration::ZERO;
        self.list_task = None;
        self.rows = None;
        self.shown = None;
        self.read_task = None;
        self.in_editor = None;
        self.in_markdown = None;
        self.find.open = false;
        self.goto = None;
        self.query = None;
        self.table = None;
        self.blame = None;
        self.versions = None;
        self.versions_picker_open = false;
        self.layout = cx.new(|_| ResizableState::default());
    }

    /// The zoom changed: the split takes its saved width at the new zoom
    /// (its state keeps the window's points), a table its columns' widths.
    pub(super) fn rezoom(&mut self, cx: &mut App) {
        self.layout = cx.new(|_| ResizableState::default());
        if let Some((_, table)) = &self.table {
            table.update(cx, |state, cx| state.refresh(cx));
        }
    }

    /// Refresh: list and read again at once (the file's history too).
    pub(super) fn invalidate(&mut self) {
        self.listed_at = None;
        if let Some(shown) = &mut self.shown {
            shown.checked_at = None;
        }
        if let Some(versions) = &mut self.versions {
            versions.invalidate();
        }
    }
}

impl SuperGitApp {
    /// Shows or hides the Files panel (`MOD-shift-e`).
    pub(super) fn toggle_files_panel(
        &mut self,
        _: &ToggleFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_review(ReviewTab::Files, window, cx);
    }

    // ---- loading -----------------------------------------------------------

    /// Lists the worktree's files and reads the shown file when they are
    /// missing or due (a poll's time has passed). Cheap otherwise; called
    /// on every render of the panel and after every poll.
    pub(super) fn ensure_files(&mut self, cx: &mut Context<Self>) {
        if self.tab != ReviewTab::Files || !self.review_shown() {
            return;
        }
        let Some(worktree) = self.selected.clone() else {
            return;
        };
        #[cfg(feature = "screenshot")]
        self.debug_file_once(&worktree, cx);
        let browser = &mut self.browser;
        if browser.listed.as_ref() != Some(&worktree) {
            // The one it leaves is kept; the one it shows starts from its
            // last listing, if kept.
            if let (Some(left), Some(listing)) = (browser.listed.take(), browser.listing.value()) {
                browser.cached.retain(|(path, _)| *path != left);
                browser.cached.push((left, listing.clone()));
                if browser.cached.len() > CACHED_LISTINGS {
                    browser.cached.remove(0);
                }
            }
            browser.listing = match browser
                .cached
                .iter()
                .position(|(path, _)| *path == worktree)
            {
                Some(ix) => LoadState::Ready(browser.cached.remove(ix).1),
                None => LoadState::Loading,
            };
            browser.listed = Some(worktree.clone());
            browser.listed_at = None;
            browser.list_task = None;
            browser.rows = None;
            browser.scroll = UniformListScrollHandle::new();
        }
        // A listing takes at most a twentieth of the time.
        let interval = POLL_INTERVAL.max(browser.list_took * 20);
        let due = browser.listed_at.is_none_or(|at| at.elapsed() >= interval);
        if due && browser.list_task.is_none() {
            self.list_worktree_files(worktree.clone(), cx);
        }

        let Some(path) = self.browser_file(&worktree) else {
            self.browser.shown = None;
            self.browser.read_task = None;
            return;
        };
        let browser = &mut self.browser;
        let same = browser
            .shown
            .as_ref()
            .is_some_and(|shown| shown.worktree == worktree && shown.path == path);
        if !same {
            browser.goto = browser
                .goto
                .take()
                .filter(|goto| goto.worktree == worktree && goto.path == path);
            browser.shown = Some(Shown {
                worktree,
                path,
                read: LoadState::Loading,
                checked_at: None,
            });
            browser.read_task = None;
            browser.reveal = true;
        }
        let due = browser.shown.as_ref().is_some_and(|shown| {
            shown
                .checked_at
                .is_none_or(|at| at.elapsed() >= POLL_INTERVAL)
        });
        if due && browser.read_task.is_none() {
            self.read_shown_file(cx);
        }
    }

    fn list_worktree_files(&mut self, worktree: PathBuf, cx: &mut Context<Self>) {
        let previous = self.browser.listing.value().cloned();
        let folder = self.folder.is_some();
        // Ignored folders list their contents while open.
        let open = self
            .repository_view()
            .worktrees
            .get(&worktree)
            .map(|view| view.browser_dirs.clone())
            .unwrap_or_default();
        self.browser.list_task = Some(cx.spawn(async move |this, cx| {
            let dir = worktree.clone();
            let started = Instant::now();
            // `None`: the same files as `previous` (no tree to build).
            let result = cx
                .background_executor()
                .spawn(async move {
                    let listing = if folder {
                        sg_git::list_folder_files(&dir, &open)
                    } else {
                        sg_git::list_files(&dir, &open)
                    }
                    .map_err(model::git_error_message)?;
                    if previous.is_some_and(|old| {
                        old.truncated == listing.truncated && old.files == listing.files
                    }) {
                        return Ok(None);
                    }
                    let tree = Tree::new(
                        listing
                            .files
                            .iter()
                            .enumerate()
                            .map(|(ix, file)| (ix, file.path.as_str())),
                    );
                    let ignored_dirs = listing
                        .files
                        .iter()
                        .filter(|file| file.kind == FileKind::IgnoredDir)
                        .map(|file| file.path.trim_end_matches('/').to_string())
                        .collect();
                    Ok::<_, String>(Some(Listing {
                        files: listing.files,
                        truncated: listing.truncated,
                        tree,
                        ignored_dirs,
                    }))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.browser.listed.as_ref() != Some(&worktree) {
                    return;
                }
                let browser = &mut this.browser;
                browser.list_task = None;
                browser.listed_at = Some(Instant::now());
                browser.list_took = started.elapsed();
                match result {
                    // The same files: the rows on screen stay.
                    Ok(None) => match &browser.listing {
                        LoadState::Failed {
                            previous: Some(listing),
                            ..
                        } => browser.listing = LoadState::Ready(listing.clone()),
                        _ => return,
                    },
                    Ok(Some(listing)) => browser.listing = LoadState::Ready(Arc::new(listing)),
                    Err(error) => {
                        let previous = browser.listing.value().cloned();
                        browser.listing = LoadState::Failed { error, previous };
                    }
                }
                browser.rows = None;
                cx.notify();
            });
        }));
    }

    /// Reads the shown file, unless its stamp on disk is the one read.
    fn read_shown_file(&mut self, cx: &mut Context<Self>) {
        let Some(shown) = &self.browser.shown else {
            return;
        };
        let (worktree, path) = (shown.worktree.clone(), shown.path.clone());
        let known = shown.read.value().map(|read| read.stamp);
        let file = worktree.join(&path);
        let name = path.clone();
        self.browser.read_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { read_file(&file, &name, known) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let browser = &mut this.browser;
                let Some(shown) = browser
                    .shown
                    .as_mut()
                    .filter(|shown| shown.worktree == worktree && shown.path == path)
                else {
                    return;
                };
                browser.read_task = None;
                shown.checked_at = Some(Instant::now());
                match result {
                    Ok(None) => return,
                    Ok(Some(read)) => shown.read = LoadState::Ready(Arc::new(read)),
                    Err(error) => {
                        let previous = shown.read.value().cloned();
                        shown.read = LoadState::Failed { error, previous };
                    }
                }
                cx.notify();
            });
        }));
    }

    // ---- state ---------------------------------------------------------------

    /// The file `worktree` shows under its tree.
    fn browser_file(&self, worktree: &Path) -> Option<String> {
        self.repository_view()
            .worktrees
            .get(worktree)?
            .browser_file
            .clone()
    }

    /// Changes the selected worktree's saved Files state.
    fn update_browser_view(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut workspace::WorktreeView),
    ) {
        let Some(worktree) = self.selected.clone() else {
            return;
        };
        let Some(view) = self.repository_view_mut() else {
            return;
        };
        change(view.worktrees.entry(worktree).or_default());
        self.queue_persist(cx);
        self.ensure_files(cx);
        cx.notify();
    }

    /// A click on a file: shows it under the tree; on the shown one, closes
    /// it (as a commit in History does).
    fn pick_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.update_browser_view(cx, |view| {
            view.browser_file = if view.browser_file.as_deref() == Some(path.as_str()) {
                None
            } else {
                Some(path)
            };
        });
    }

    /// A file reference clicked in a conversation of `worktree` (its agent
    /// in `cwd`): finds the file off the main thread, then shows it and
    /// the lines it names; several files of that name: the tree searches
    /// for it; none: a message says so.
    pub(super) fn open_file_link(
        &mut self,
        worktree: PathBuf,
        cwd: PathBuf,
        target: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(reference) = file_links::Reference::parse(target) else {
            return;
        };
        let folder = self.folder.is_some();
        cx.spawn(async move |this, cx| {
            let root = worktree.clone();
            let resolved = cx
                .background_executor()
                .spawn(async move {
                    file_links::resolve(&reference, &cwd, &root, || {
                        // Ignored folders stay closed: links name the
                        // files Git tracks or would.
                        let closed = BTreeSet::new();
                        let listing = if folder {
                            sg_git::list_folder_files(&root, &closed)
                        } else {
                            sg_git::list_files(&root, &closed)
                        };
                        listing
                            .map(|listing| {
                                listing
                                    .files
                                    .into_iter()
                                    .filter(|file| {
                                        matches!(file.kind, FileKind::Tracked | FileKind::Untracked)
                                    })
                                    .map(|file| file.path)
                                    .collect()
                            })
                            .unwrap_or_default()
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                // The user went elsewhere meanwhile.
                if this.selected.as_ref() != Some(&worktree) {
                    return;
                }
                match resolved {
                    file_links::Resolved::File { path, lines } => this.show_file(path, lines, cx),
                    file_links::Resolved::Several { query } => this.search_files(query, cx),
                    file_links::Resolved::Missing {
                        path,
                        outside: true,
                    } => this.flash(format!("{path} is not in this worktree"), true, cx),
                    file_links::Resolved::Missing { path, .. } => {
                        this.flash(format!("No file {path} in this worktree"), true, cx)
                    }
                }
            });
        })
        .detach();
    }

    /// Shows `path` of the selected worktree in the Files plugin, its
    /// folders open, with `lines` selected once it is in the editor
    /// (Markdown and CSV then show as source: lines are the source's).
    fn show_file(&mut self, path: String, lines: Option<Lines>, cx: &mut Context<Self>) {
        let Some(worktree) = self.selected.clone() else {
            return;
        };
        if lines.is_some() && Preview::of(&path).is_some() {
            self.browser.source = true;
        }
        self.browser.goto = lines.map(|lines| Goto {
            worktree: worktree.clone(),
            path: path.clone(),
            lines,
        });
        self.browser.rows = None;
        self.browser.reveal = true;
        let Some(view) = self.repository_view_mut() else {
            return;
        };
        let view = view.worktrees.entry(worktree).or_default();
        open_folders_of(&mut view.browser_dirs, &path);
        view.browser_file = Some(path);
        self.queue_persist(cx);
        self.set_tab(ReviewTab::Files, cx);
        self.ensure_files(cx);
        cx.notify();
    }

    /// Several files answer to a link: the tree searches for them.
    fn search_files(&mut self, query: String, cx: &mut Context<Self>) {
        self.browser.query = Some(query);
        if let Some(view) = self.repository_view_mut() {
            view.files_tree_open = true;
        }
        self.queue_persist(cx);
        self.set_tab(ReviewTab::Files, cx);
        self.ensure_files(cx);
        cx.notify();
    }

    fn close_file(&mut self, cx: &mut Context<Self>) {
        self.update_browser_view(cx, |view| view.browser_file = None);
    }

    /// Opens or closes a folder. An ignored one's contents are listed only
    /// while it is open: the listing runs again at once.
    fn toggle_folder(&mut self, path: String, ignored: bool, cx: &mut Context<Self>) {
        self.browser.rows = None;
        if ignored {
            self.browser.listed_at = None;
            self.browser.list_task = None;
        }
        self.update_browser_view(cx, |view| {
            if !view.browser_dirs.remove(&path) {
                view.browser_dirs.insert(path);
            }
        });
    }

    /// Builds the rows for the listing, the open folders and the query when
    /// they changed since the last build.
    fn update_browser_rows(&mut self, worktree: &Path, cx: &App) {
        let query = self.browser.search.read(cx).value().trim().to_string();
        if self
            .browser
            .rows
            .as_ref()
            .is_some_and(|rows| rows.query == query)
        {
            return;
        }
        let Some(listing) = self.browser.listing.value().cloned() else {
            self.browser.rows = None;
            return;
        };
        let rows = if query.is_empty() {
            let open = self
                .repository_view()
                .worktrees
                .get(worktree)
                .map(|view| &view.browser_dirs);
            Rows {
                rows: listing
                    .tree
                    .rows(&|path| open.is_some_and(|open| open.contains(path))),
                query,
                matched: None,
            }
        } else {
            // While searching, every folder holding a match is open.
            let matches: Vec<(usize, &str)> = listing
                .files
                .iter()
                .enumerate()
                .filter(|(_, file)| file_tree::matches(&file.path, &query))
                .map(|(ix, file)| (ix, file.path.as_str()))
                .collect();
            let matched = Some(matches.len());
            Rows {
                rows: Tree::new(matches).rows(&|_| true),
                query,
                matched,
            }
        };
        if self.browser.scrolled_for != rows.query {
            self.browser.scrolled_for = rows.query.clone();
            self.browser.scroll = UniformListScrollHandle::new();
        }
        self.browser.rows = Some(rows);
    }

    /// Scrolls the tree to the shown file's row when the shown file has
    /// changed (picked, restored): opening it splits the panel, which may
    /// hide the row. A file in a closed folder stays out of sight.
    fn reveal_shown_file(&mut self) {
        let browser = &mut self.browser;
        let (Some(rows), Some(listing)) = (&browser.rows, browser.listing.value()) else {
            return;
        };
        if !std::mem::take(&mut browser.reveal) {
            return;
        }
        let Some(path) = browser.shown.as_ref().map(|shown| shown.path.as_str()) else {
            return;
        };
        let row = rows.rows.iter().position(|row| {
            matches!(row, TreeRow::File { ix, .. }
                if listing.files.get(*ix).is_some_and(|file| file.path == path))
        });
        if let Some(row) = row {
            browser.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    /// The worktree's changed files and the folders holding them.
    fn update_browser_marks(&mut self, info: &WorktreeInfo) {
        let browser = &mut self.browser;
        browser.marks.clear();
        browser.changed_dirs.clear();
        let Ok(status) = &info.status else {
            return;
        };
        for file in &status.files {
            browser.marks.insert(file.path.clone(), file.state());
            let mut dir = file.path.as_str();
            while let Some((parent, _)) = dir.rsplit_once('/') {
                if !browser.changed_dirs.insert(parent.to_string()) {
                    break;
                }
                dir = parent;
            }
        }
    }

    // ---- rendering ---------------------------------------------------------

    /// The plugin's panel: the tree, keeping its saved width, and right of
    /// it the file picked in it under the file's bar, level with the tree's
    /// search (its first button shows or hides the tree). With the tree
    /// hidden the file and its bar take the width.
    pub(super) fn render_files(
        &mut self,
        info: &WorktreeInfo,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_files(cx);
        if let Some(query) = self.browser.query.take() {
            self.browser
                .search
                .update(cx, |search, cx| search.set_value(query, window, cx));
        }
        self.ensure_versions(info, cx);
        let tree_open = self.repository_view().files_tree_open;
        let file_width = if tree_open {
            width - self.repository_view().files_width
        } else {
            width
        };
        let bar = self.render_file_bar(tree_open, cx);
        let versions = self.render_versions_bar(cx);
        let content = self.render_file_content(tree_open, file_width, window, cx);
        let file = v_flex()
            .size_full()
            .min_w_0()
            .child(bar)
            .children(versions)
            .child(div().flex_1().min_h_0().min_w_0().child(elastic(content)))
            .into_any_element();
        if tree_open {
            let tree = self.render_file_tree(info, cx);
            let max = (width - 180.).clamp(140., 600.);
            h_resizable("files-layout")
                .with_state(&self.browser.layout)
                .on_resize(cx.listener(|this, state, _, cx| {
                    this.remember_layout(LayoutPanel::Files, state, cx)
                }))
                .child(
                    resizable_panel()
                        .size(px(self.repository_view().files_width.min(max)))
                        .size_range(px(140.)..px(max))
                        .fixed()
                        .child(tree),
                )
                .child(
                    resizable_panel()
                        .size_range(px(180.)..Pixels::MAX)
                        .child(elastic(file)),
                )
                .into_any_element()
        } else {
            file
        }
    }

    /// Shows or hides the tree beside the file.
    fn toggle_file_tree(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.repository_view_mut() else {
            return;
        };
        view.files_tree_open = !view.files_tree_open;
        self.queue_persist(cx);
        cx.notify();
    }

    /// The search bar over the tree, then its rows (only those on screen
    /// are drawn: a repository may hold a hundred thousand files).
    fn render_file_tree(&mut self, info: &WorktreeInfo, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        self.update_browser_rows(info.path(), cx);
        self.reveal_shown_file();
        self.update_browser_marks(info);
        let searching = self
            .browser
            .rows
            .as_ref()
            .and_then(|rows| rows.matched)
            .zip(self.browser.listing.value().map(|l| l.files.len()));
        let bar = toolbar(&theme).gap_1().child(
            div().flex_1().min_w_0().child(
                Input::new(&self.browser.search)
                    .small()
                    .cleanable(true)
                    .prefix(
                        Icon::new(IconName::Search)
                            .small()
                            .text_color(theme.muted_foreground),
                    )
                    // In the field: the bar keeps its height.
                    .when_some(searching, |input, (matched, total)| {
                        input.suffix(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{matched} of {total}")),
                        )
                    }),
            ),
        );
        let column = v_flex().size_full().min_w_0().child(bar);
        let listing = self.browser.listing.value().cloned();
        let error = self.browser.listing.error().map(str::to_string);
        let Some(listing) = listing else {
            let notice = match &error {
                Some(error) => self.render_data_notice("Files unavailable", Some(error), false, cx),
                None => self.render_data_notice("Listing files…", None, false, cx),
            };
            return column.child(notice).into_any_element();
        };
        let stale = error.map(|error| {
            self.render_data_notice(
                "Files may be out of date — showing the last successful list",
                Some(&error),
                false,
                cx,
            )
        });
        let truncated = listing.truncated.then(|| {
            div()
                .flex_none()
                .px_3()
                .py_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .border_b_1()
                .border_color(theme.border)
                .child(format!("Showing the first {} files", sg_git::MAX_FILES))
        });
        let count = self.browser.rows.as_ref().map_or(0, |rows| rows.rows.len());
        let body = if count == 0 {
            div()
                .p_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(if searching.is_some() {
                    "No files match"
                } else {
                    "No files in this worktree"
                })
                .into_any_element()
        } else {
            uniform_list(
                "files-tree",
                count,
                cx.processor(|this, range: Range<usize>, _, cx| this.render_file_rows(range, cx)),
            )
            .track_scroll(&self.browser.scroll)
            .flex_1()
            .min_h_0()
            .pb_2()
            .into_any_element()
        };
        column
            .children(stale)
            .children(truncated)
            .child(v_flex().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_file_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let (Some(rows), Some(listing), Some(worktree)) = (
            self.browser.rows.as_ref(),
            self.browser.listing.value().cloned(),
            self.selected.clone(),
        ) else {
            return Vec::new();
        };
        let searching = rows.matched.is_some();
        let shown = self.browser_file(&worktree);
        let range = range.start.min(rows.rows.len())..range.end.min(rows.rows.len());
        rows.rows[range.clone()]
            .iter()
            .zip(range)
            .map(|(row, ix)| match row {
                TreeRow::Dir {
                    path,
                    name,
                    depth,
                    collapsed,
                    entry,
                    ..
                } => {
                    let changed = self.browser.changed_dirs.contains(path);
                    let ignore = entry
                        .and_then(|entry| listing.files.get(entry))
                        .map_or(Ignore::No, |file| listing.ignore(file));
                    let target = path.clone();
                    let row = folder_row(
                        ix, name, *depth, *collapsed, changed, ignore, searching, &theme,
                    )
                    .when(!searching, |row| {
                        row.on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_folder(target.clone(), ignore != Ignore::No, cx)
                        }))
                    });
                    self.file_menu_for(row, &worktree, path, cx)
                }
                TreeRow::File {
                    ix: file,
                    name,
                    depth,
                } => {
                    let Some(entry) = listing.files.get(*file) else {
                        return div().into_any_element();
                    };
                    let selected = shown.as_deref() == Some(entry.path.as_str());
                    let mark = self.browser.marks.get(&entry.path).copied();
                    let ignore = listing.ignore(entry);
                    let target = entry.path.clone();
                    let row = file_row(ix, entry, name, *depth, selected, mark, ignore, &theme)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.pick_file(target.clone(), cx)),
                        );
                    self.file_menu_for(row, &worktree, &entry.path, cx)
                }
            })
            .collect()
    }

    /// A row's context menu: open, reveal, copy its path.
    fn file_menu_for(
        &self,
        row: Stateful<Div>,
        worktree: &Path,
        path: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = cx.entity().downgrade();
        let absolute = worktree.join(path);
        let relative = path.to_string();
        row.context_menu(move |menu, _, _| {
            let (editor, reveal) = (absolute.clone(), absolute.clone());
            menu.item(item(&owner, "Open in Editor", move |this, _, cx| {
                let result = launch::open_in_editor(&editor);
                this.report(result, "Opened in editor", cx);
            }))
            .item(item(
                &owner,
                format!("Reveal in {}", launch::FILE_MANAGER),
                move |this, _, cx| {
                    let result = launch::reveal_file(&reveal);
                    this.report(result, &format!("Shown in {}", launch::FILE_MANAGER), cx);
                },
            ))
            .separator()
            .item(copy_item(
                &owner,
                "Copy Path",
                Some(absolute.display().to_string()),
                "Path copied",
            ))
            .item(copy_item(
                &owner,
                "Copy Relative Path",
                Some(relative.clone()),
                "Relative path copied",
            ))
        })
        .into_any_element()
    }

    /// The bar over the file, right of the tree and as tall as its search
    /// bar: the tree's toggle, then the shown file's path, view options,
    /// blame and versions (in a repository), open and close.
    fn render_file_bar(&self, tree_open: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let toggle = Button::new("files-tree-toggle")
            .icon(IconName::PanelLeft)
            .xsmall()
            .ghost()
            .selected(tree_open)
            .tooltip(if tree_open {
                "Hide the file tree: the file takes the width"
            } else {
                "Show the file tree beside the file"
            })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_file_tree(cx)));
        let bar = toolbar(&theme).w_full().min_w_0().gap_1().child(toggle);
        let Some(shown) = &self.browser.shown else {
            return bar.into_any_element();
        };
        let path = shown.path.clone();
        let absolute = shown.worktree.join(&path);
        let read = self.shown_read().read;
        let preview = Preview::of(&path);
        let text = matches!(
            read.as_deref(),
            Some(Read {
                content: Content::Text { text, .. },
                ..
            }) if !text.is_empty()
        );
        let blame = self.blame_shown(read.as_deref());
        let rendered = preview.is_some() && !self.browser.source && !blame;
        let history = self
            .folder
            .is_none()
            .then(|| self.render_history_toggles(read.as_deref(), cx));
        // The folders muted, the name in full color.
        let name_start = path.rfind('/').map_or(0, |slash| slash + 1);
        let highlights = vec![(
            0..name_start,
            HighlightStyle {
                color: Some(theme.muted_foreground),
                ..Default::default()
            },
        )];
        let editor_path = absolute.clone();
        bar.child(
            Icon::new(file_icon(&path, FileKind::Tracked))
                .small()
                .text_color(theme.muted_foreground),
        )
        .child(
            div()
                .id("file-path")
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_sm()
                .px_1()
                .child(crate::selectable::SelectableLabel::new(
                    "file-path-text",
                    self.browser.path_selection.clone(),
                    path.clone(),
                    highlights,
                )),
        )
        // Always there, so switching Markdown or CSV between rendered and
        // source moves nothing.
        .child({
            let table = rendered && preview == Some(Preview::Table);
            let finds = text && !table;
            let open = finds && rendered && self.browser.find.open;
            Button::new("file-find")
                .icon(IconName::Search)
                .xsmall()
                .ghost()
                .disabled(!finds)
                .selected(open)
                .tooltip(if table && text {
                    "A table has no find; show the source to search it".to_string()
                } else if !finds {
                    "Only text can be searched".to_string()
                } else {
                    format!("Find in the file ({MOD}-f)")
                })
                .on_click(cx.listener(|this, _, window, cx| this.find_in_file(window, cx)))
        })
        .child({
            let wraps = text && !rendered && !blame;
            Button::new("file-wrap")
                .icon(IconName::TextWrap)
                .xsmall()
                .ghost()
                .disabled(!wraps)
                .selected(wraps && self.browser.wrap)
                .tooltip(if rendered && text {
                    match preview {
                        Some(Preview::Table) => "A table does not wrap; show the source to choose",
                        _ => "Rendered Markdown wraps; show the source to choose",
                    }
                } else if blame && text {
                    "Blame shows lines unwrapped, level with its column"
                } else if !wraps {
                    "Only text has lines to wrap"
                } else if self.browser.wrap {
                    "Show long lines unwrapped"
                } else {
                    "Wrap long lines"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.browser.wrap = !this.browser.wrap;
                    cx.notify();
                }))
        })
        .when_some(preview, |bar, preview| {
            let (rendered_tip, source_tip) = match preview {
                Preview::Markdown => ("Show the Markdown rendered", "Show the Markdown source"),
                Preview::Table => ("Show the CSV as a table", "Show the CSV source"),
            };
            let (rendered_tip, source_tip) = if blame {
                ("Blame shows the source", "Blame shows the source")
            } else {
                (rendered_tip, source_tip)
            };
            bar.child(
                ButtonGroup::new("file-preview-view")
                    .xsmall()
                    .ghost()
                    .disabled(!text || blame)
                    .child(
                        Button::new("file-preview")
                            .icon(IconName::Eye)
                            .selected(text && rendered)
                            .tooltip(rendered_tip),
                    )
                    .child(
                        Button::new("file-source")
                            .icon(IconName::Code)
                            .selected(text && !rendered)
                            .tooltip(source_tip),
                    )
                    .on_click(cx.listener(|this, selected: &Vec<usize>, _, cx| {
                        this.browser.source = selected.first() == Some(&1);
                        cx.notify();
                    })),
            )
        })
        .when_some(history, |bar, toggles| bar.children(toggles))
        .child(
            Button::new("file-open-editor")
                .icon(IconName::ExternalLink)
                .xsmall()
                .ghost()
                .tooltip("Open the file in the editor")
                .on_click(cx.listener(move |this, _, _, cx| {
                    let result = launch::open_in_editor(&editor_path);
                    this.report(result, "Opened in editor", cx);
                })),
        )
        .child(
            Button::new("file-close")
                .icon(IconName::Close)
                .xsmall()
                .ghost()
                .tooltip("Close the file")
                .on_click(cx.listener(|this, _, _, cx| this.close_file(cx))),
        )
        .into_any_element()
    }

    /// The shown file's content (or a note in its place): code in the
    /// editor (with its blame beside it), Markdown rendered and CSV as a
    /// table, or as source; the working tree's file or the version picked.
    fn render_file_content(
        &mut self,
        tree_open: bool,
        file_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(shown) = &self.browser.shown else {
            return file_note(
                "No file open",
                Some(if tree_open {
                    "Pick a file in the tree to see it here."
                } else {
                    "Show the file tree to pick one."
                }),
                &theme,
            );
        };
        let worktree = shown.worktree.clone();
        let path = shown.path.clone();
        let absolute = worktree.join(&path);
        let shown_read = self.shown_read();
        let id = shown_read.id();
        let versions::ShownRead {
            read,
            error,
            commit,
        } = shown_read;
        let version = commit.is_some();
        let blame = self.blame_shown(read.as_deref());
        let rendered = Preview::of(&path).is_some() && !self.browser.source && !blame;
        let stale = error.as_ref().filter(|_| read.is_some()).map(|error| {
            self.render_data_notice(
                if version {
                    "This version may be out of date — showing the last read"
                } else {
                    "The file may be out of date — showing the last read"
                },
                Some(error),
                false,
                cx,
            )
        });
        let body = match (read, id) {
            (Some(read), Some(id)) => match &read.content {
                Content::Folder => file_note(
                    "A submodule",
                    Some("Its files belong to its own repository."),
                    &theme,
                ),
                Content::Binary { size } => file_note(
                    "Binary file",
                    Some(&format!("{} — open it in another app.", format_size(*size))),
                    &theme,
                ),
                Content::TooLarge { size } => file_note(
                    "Too large to show here",
                    Some(&format!(
                        "{}; files up to {} are shown. Open it in the editor.",
                        format_size(*size),
                        format_size(MAX_PREVIEW_BYTES)
                    )),
                    &theme,
                ),
                Content::Text { text, .. } if text.is_empty() => {
                    file_note("Empty file", None, &theme)
                }
                Content::Text {
                    table: Some(table), ..
                } if rendered => self.render_csv_table(&path, id, table.clone(), window, cx),
                Content::Text { text, .. } if rendered => {
                    let base = absolute.parent().map(Path::to_path_buf).unwrap_or_default();
                    self.render_markdown(&path, id.clone(), text, base, window, cx)
                }
                Content::Text { text, language, .. } => {
                    let wrap = self.browser.wrap && !blame;
                    self.fill_editor(&path, id.clone(), text, *language, wrap, window, cx);
                    self.select_linked_lines(&path, text, window, cx);
                    let code = Editor::new(&self.browser.editor)
                        // The theme's code size, zoomed as the rest.
                        .text_size(px(cx.theme().mono_font_size.as_f32()))
                        .readonly(true)
                        .bordered(false)
                        .h_full()
                        .into_any_element();
                    if blame {
                        let key = (worktree, path.clone(), id);
                        self.render_blamed(code, key, text, commit, file_width, cx)
                    } else {
                        code
                    }
                }
            },
            _ => match error {
                Some(error) => self.render_data_notice(
                    if version {
                        "Version unavailable"
                    } else {
                        "File unavailable"
                    },
                    Some(&error),
                    false,
                    cx,
                ),
                None => file_note(
                    if version {
                        "Reading this version…"
                    } else {
                        "Reading the file…"
                    },
                    None,
                    &theme,
                ),
            },
        };
        v_flex()
            .size_full()
            .min_w_0()
            .children(stale)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// Puts the shown read's text into the editor once per read, and wraps
    /// its lines or not. Another read of the same file (it changed on disk,
    /// another version) keeps its scroll.
    #[expect(
        clippy::too_many_arguments,
        reason = "the read's identity, text and the editor's view state"
    )]
    fn fill_editor(
        &mut self,
        path: &str,
        id: ReadId,
        text: &SharedString,
        language: Option<&'static str>,
        wrap: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(worktree) = self.browser.shown.as_ref().map(|s| s.worktree.clone()) else {
            return;
        };
        let key = (worktree, path.to_string(), id);
        if self.browser.in_editor.as_ref() == Some(&key) {
            if self.browser.editor_wrap != wrap {
                self.browser.editor_wrap = wrap;
                self.browser
                    .editor
                    .update(cx, |state, cx| state.set_soft_wrap(wrap, window, cx));
            }
            return;
        }
        let same_file = self
            .browser
            .in_editor
            .as_ref()
            .is_some_and(|(worktree, path, _)| *worktree == key.0 && *path == key.1);
        self.browser.editor.update(cx, |state, cx| {
            let offset = state.scroll_offset();
            state.set_highlighter(language.unwrap_or("text"), cx);
            state.set_value(text.clone(), window, cx);
            state.set_soft_wrap(wrap, window, cx);
            if same_file {
                state.set_scroll_offset(offset, cx);
            }
        });
        self.browser.editor_wrap = wrap;
        self.browser.in_editor = Some(key);
    }

    /// Selects the lines a link named, now that the editor holds its file,
    /// the first a few rows under the top (by the editor's line height:
    /// known once it has laid text out, else on the next frame). The
    /// editor takes the focus: the selection shows, `MOD-c` copies it.
    fn select_linked_lines(
        &mut self,
        path: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let browser = &mut self.browser;
        let Some(shown) = &browser.shown else {
            return;
        };
        if !browser
            .goto
            .as_ref()
            .is_some_and(|goto| goto.worktree == shown.worktree && goto.path == path)
        {
            return;
        }
        let Some(line_height) = browser.editor.read(cx).line_height() else {
            window.request_animation_frame();
            return;
        };
        let Some(goto) = browser.goto.take() else {
            return;
        };
        let (row, range) = line_range(text, goto.lines);
        let wrap = browser.editor_wrap;
        browser.editor.update(cx, |state, cx| {
            // The caret at the first line: the editor scrolls to it.
            state.set_selected_range_with_direction(range, true, cx);
            // A selection shows only in a focused editor.
            state.focus(window, cx);
            // Without wrapping a row is a line: a few above it show too.
            if !wrap {
                let top = row.saturating_sub(LINES_ABOVE_LINK) as f32;
                state.set_scroll_offset(point(px(0.), -(line_height * top)), cx);
            }
        });
    }

    /// `SUPERGIT_DEBUG_FILE=<path>` (screenshot builds): shows that file of
    /// the worktree once, its folders open.
    #[cfg(feature = "screenshot")]
    fn debug_file_once(&mut self, worktree: &Path, cx: &mut Context<Self>) {
        static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let Some(path) = std::env::var("SUPERGIT_DEBUG_FILE")
            .ok()
            .filter(|path| !path.is_empty())
        else {
            return;
        };
        if DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let Some(view) = self.repository_view_mut() else {
            return;
        };
        let view = view.worktrees.entry(worktree.to_path_buf()).or_default();
        open_folders_of(&mut view.browser_dirs, &path);
        view.browser_file = Some(path.clone());
        self.browser.rows = None;
        self.debug_history_once(worktree, path);
        cx.notify();
    }
}

/// Opens the folders holding `path` in the tree.
fn open_folders_of(open: &mut BTreeSet<String>, path: &str) {
    let mut dir = path;
    while let Some((parent, _)) = dir.rsplit_once('/') {
        open.insert(parent.to_string());
        dir = parent;
    }
}

/// The row (0-based) of `lines`' first line in `text` and the bytes from
/// its start to the end of the last one, line break excluded. Lines past
/// the end: the last line.
fn line_range(text: &str, lines: Lines) -> (usize, Range<usize>) {
    let mut spans = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        spans.push(at..at + line.trim_end_matches(['\n', '\r']).len());
        at += line.len();
    }
    let Some(last_row) = spans.len().checked_sub(1) else {
        return (0, 0..0);
    };
    let row = |line: u32| (line as usize).saturating_sub(1).min(last_row);
    let (first, last) = (row(lines.first), row(lines.last));
    (first, spans[first].start..spans[last].end)
}

/// A folder's row: chevron, folder, name, and a dot when it holds changes
/// (an ignored one: the name dimmed, see [`ignored_mark`]). While
/// searching every folder is open and a click does nothing.
#[expect(
    clippy::too_many_arguments,
    reason = "one row's facts, drawn in one place"
)]
fn folder_row(
    ix: usize,
    name: &str,
    depth: usize,
    collapsed: bool,
    changed: bool,
    ignore: Ignore,
    searching: bool,
    theme: &gpui_kit::component::Theme,
) -> Stateful<Div> {
    let muted = theme.muted_foreground;
    h_flex()
        .id(("files-row", ix))
        .w_full()
        .pl(tree_indent(depth))
        .pr_3()
        .py_1()
        .gap_2()
        .text_sm()
        .when(!searching, |row| {
            row.cursor_pointer().hover(|el| el.bg(theme.list_hover))
        })
        .child(
            div().w(px(14.)).flex_none().child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .small()
                .text_color(muted),
            ),
        )
        .child(
            Icon::new(if collapsed {
                IconName::Folder
            } else {
                IconName::FolderOpen
            })
            .small()
            .text_color(muted),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(ignore != Ignore::No, |name| name.text_color(muted))
                .child(name.to_string()),
        )
        .when(ignore == Ignore::Marked, |row| {
            row.child(ignored_mark(
                ix,
                "Git ignores this folder: its files list when it is open",
                theme,
            ))
        })
        .when(changed, |row| {
            row.child(
                div()
                    .id(("files-row-changed", ix))
                    .flex_none()
                    .size(px(6.))
                    .rounded_full()
                    .bg(theme.warning)
                    .tooltip(|window, cx| Tooltip::new("Holds changed files").build(window, cx))
                    .tooltip_show_delay(crate::TOOLTIP_DELAY),
            )
        })
}

/// A file's row: its icon under the folders' icons, the name, and the
/// status letter of a changed file (an ignored one: the name dimmed, see
/// [`ignored_mark`]). `selected`: the one shown.
#[expect(
    clippy::too_many_arguments,
    reason = "one row's facts, drawn in one place"
)]
fn file_row(
    ix: usize,
    file: &WorktreeFile,
    name: &str,
    depth: usize,
    selected: bool,
    mark: Option<FileState>,
    ignore: Ignore,
    theme: &gpui_kit::component::Theme,
) -> Stateful<Div> {
    h_flex()
        .id(("files-row", ix))
        .w_full()
        .pl(tree_indent(depth))
        .pr_3()
        .py_1()
        .gap_2()
        .text_sm()
        .cursor_pointer()
        .when(selected, |row| row.bg(theme.list_active))
        .hover(|el| {
            el.bg(if selected {
                theme.list_active
            } else {
                theme.list_hover
            })
        })
        // Where a folder has its chevron.
        .child(div().w(px(14.)).flex_none())
        .child(
            Icon::new(file_icon(&file.path, file.kind))
                .small()
                .text_color(theme.muted_foreground),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(ignore != Ignore::No, |name| {
                    name.text_color(theme.muted_foreground)
                })
                .child(name.to_string()),
        )
        .when(ignore == Ignore::Marked, |row| {
            row.child(ignored_mark(ix, "Git ignores this file", theme))
        })
        .when_some(mark, |row, state| {
            row.child(
                div()
                    .flex_none()
                    .w(px(14.))
                    .font_family(theme.mono_font_family.clone())
                    .text_color(file_state_color(state, theme))
                    .child(state.letter()),
            )
        })
}

/// The mark at the end of a row Git ignores (where the ignoring starts),
/// besides its dimmed name: color is not the only sign.
fn ignored_mark(
    ix: usize,
    tip: &'static str,
    theme: &gpui_kit::component::Theme,
) -> impl IntoElement {
    div()
        .id(("files-row-ignored", ix))
        .flex_none()
        .child(
            Icon::new(IconName::EyeOff)
                .small()
                .text_color(theme.muted_foreground),
        )
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .tooltip_show_delay(crate::TOOLTIP_DELAY)
}

fn file_icon(path: &str, kind: FileKind) -> IconName {
    match kind {
        FileKind::Submodule => IconName::FolderGit2,
        _ if is_markdown(path) => IconName::FileText,
        _ if csv::is_table(path) => IconName::Sheet,
        _ => IconName::File,
    }
}

/// A note in place of the file's content.
fn file_note(title: &str, detail: Option<&str>, theme: &gpui_kit::component::Theme) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_1()
        .p_4()
        .text_sm()
        .child(
            div()
                .text_color(theme.muted_foreground)
                .child(title.to_string()),
        )
        .when_some(detail.map(str::to_string), |el, detail| {
            el.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(detail),
            )
        })
        .into_any_element()
}

fn is_markdown(path: &str) -> bool {
    let extension = path.rsplit_once('.').map(|(_, extension)| extension);
    extension.is_some_and(|extension| {
        ["md", "markdown", "mdx"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// A file shown rendered unless the bar asks for its source.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Preview {
    Markdown,
    /// CSV or TSV, as a table.
    Table,
}

impl Preview {
    fn of(path: &str) -> Option<Self> {
        if is_markdown(path) {
            Some(Self::Markdown)
        } else if csv::is_table(path) {
            Some(Self::Table)
        } else {
            None
        }
    }
}

/// An image in a Markdown file: a relative link is a file beside it.
fn markdown_image(base: &Path, uri: &SharedUri) -> ImageSource {
    let link = uri.to_string();
    if link.contains("://") || link.starts_with("data:") {
        return ImageSource::from(uri.clone());
    }
    let relative = link.split(['?', '#']).next().unwrap_or_default();
    ImageSource::from(base.join(relative.trim_start_matches("./")))
}

/// `1.2 MB`, `640 KB`, `12 bytes`.
fn format_size(size: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    if size >= MB {
        format!("{:.1} MB", size as f64 / MB as f64)
    } else if size >= KB {
        format!("{} KB", size.div_ceil(KB))
    } else {
        format!("{size} bytes")
    }
}

/// Reads the file at `file` (`path` from the worktree's top names its
/// language), unless its stamp is still `known`: `Ok(None)`.
fn read_file(file: &Path, path: &str, known: Option<Stamp>) -> Result<Option<Read>, String> {
    let describe = |error: std::io::Error| match error.kind() {
        std::io::ErrorKind::NotFound => "The file is no longer in the worktree".to_string(),
        _ => error.to_string(),
    };
    let meta = std::fs::metadata(file).map_err(describe)?;
    let stamp = Stamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    };
    if known == Some(stamp) {
        return Ok(None);
    }
    let content = if meta.is_dir() {
        Content::Folder
    } else if meta.len() > MAX_PREVIEW_BYTES {
        Content::TooLarge { size: meta.len() }
    } else {
        classify(std::fs::read(file).map_err(describe)?, path)
    };
    Ok(Some(Read { stamp, content }))
}

/// A file's bytes as shown: binary or text (`path` names its language).
fn classify(bytes: Vec<u8>, path: &str) -> Content {
    if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) {
        return Content::Binary {
            size: bytes.len() as u64,
        };
    }
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
    let language = crate::syntax::language_name(path, text.lines().next());
    let table = csv::is_table(path).then(|| Arc::new(csv::Table::parse(path, &text)));
    Content::Text {
        text: text.into(),
        language,
        table,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use gpui_kit::{ImageSource, Resource, SharedUri};

    use super::{
        Content, Ignore, Lines, Listing, format_size, line_range, markdown_image, read_file,
    };
    use crate::file_tree::Tree;
    use sg_git::{FileKind, WorktreeFile};

    #[test]
    fn only_where_the_ignoring_starts_is_marked() {
        let file = |path: &str, kind| WorktreeFile {
            path: path.into(),
            kind,
        };
        let listing = Listing {
            files: Vec::new(),
            truncated: false,
            tree: Tree::default(),
            ignored_dirs: ["target", "target/debug"].map(String::from).into(),
        };
        let ignore = |path, kind| listing.ignore(&file(path, kind));
        assert!(ignore("src/main.rs", FileKind::Tracked) == Ignore::No);
        assert!(ignore("notes.txt", FileKind::Untracked) == Ignore::No);
        assert!(ignore("build.log", FileKind::Ignored) == Ignore::Marked);
        assert!(ignore("src/.env", FileKind::Ignored) == Ignore::Marked);
        assert!(ignore("target/", FileKind::IgnoredDir) == Ignore::Marked);
        assert!(ignore("target/debug/", FileKind::IgnoredDir) == Ignore::Inside);
        assert!(ignore("target/debug/app", FileKind::Ignored) == Ignore::Inside);
    }

    #[test]
    fn reads_text_binary_and_unchanged_files() {
        let dir = std::env::temp_dir().join(format!("supergit_files_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = dir.join("main.rs");
        std::fs::write(&text, "fn main() {}\n").unwrap();
        let read = read_file(&text, "src/main.rs", None).unwrap().unwrap();
        let Content::Text {
            text: code,
            language,
            ..
        } = &read.content
        else {
            panic!("not text");
        };
        assert_eq!(code.as_ref(), "fn main() {}\n");
        assert_eq!(*language, Some("Rust"));
        // Unchanged since: nothing to read again.
        assert!(
            read_file(&text, "src/main.rs", Some(read.stamp))
                .unwrap()
                .is_none()
        );

        let binary = dir.join("logo.png");
        std::fs::write(&binary, [0x89, b'P', b'N', b'G', 0, 1, 2]).unwrap();
        let read = read_file(&binary, "logo.png", None).unwrap().unwrap();
        assert!(matches!(read.content, Content::Binary { size: 7 }));

        let gone = read_file(&dir.join("gone"), "gone", None);
        assert_eq!(
            gone.err().as_deref(),
            Some("The file is no longer in the worktree")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_images_resolve_beside_the_file() {
        let base = Path::new("/repo/docs");
        let local = markdown_image(base, &SharedUri::from("./img/shot.png?raw=1"));
        assert!(matches!(
            local,
            ImageSource::Resource(Resource::Path(path)) if *path == *Path::new("/repo/docs/img/shot.png")
        ));
        let remote = markdown_image(base, &SharedUri::from("https://example.com/a.png"));
        assert!(matches!(remote, ImageSource::Resource(Resource::Uri(_))));
    }

    #[test]
    fn linked_lines_select_whole_lines() {
        let lines = |first, last| Lines { first, last };
        let text = "one\ntwo\r\nthree\n";
        assert_eq!(line_range(text, lines(1, 1)), (0, 0..3));
        assert_eq!(line_range(text, lines(2, 3)), (1, 4..14));
        // Past the end: the last line.
        assert_eq!(line_range(text, lines(9, 12)), (2, 9..14));
        assert_eq!(line_range("", lines(3, 3)), (0, 0..0));
    }

    #[test]
    fn sizes_read_as_people_write_them() {
        assert_eq!(format_size(12), "12 bytes");
        assert_eq!(format_size(1500), "2 KB");
        assert_eq!(format_size(3 * 1024 * 1024 + 300_000), "3.3 MB");
    }
}
