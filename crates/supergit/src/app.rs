//! The main window: worktrees on the left, the selected worktree's changes,
//! history, agent sessions, pull requests and issues on the right.

mod sync;

mod base;
mod commit_pane;
mod drill;
pub(crate) use drill::BACK_KEYS;
mod edit;
mod files;
pub(crate) use files::{
    CloseFindInFile, CopyTableSelection, FindInFile, MARKDOWN_KEY_CONTEXT, NewerFileVersion,
    OlderFileVersion, SelectAllCells, TABLE_KEY_CONTEXT, ToggleBlame, ToggleFileVersions,
    ToggleFiles,
};
mod issue_worktree;
mod issues;
mod limits;
mod pinned_header;
mod projects;
mod pulls;
mod radio;
pub(crate) use radio::{RadioNextTrack, RadioPlayPause, RadioPreviousTrack, ToggleRadio};
pub(crate) mod settings_window;
mod sidebar;
mod staged_commit;
mod staging;
mod terminal_panel;
mod tree_menus;
mod tree_rename;
mod update_check;
mod worktrees;

mod clone_repository;

use crate::MOD;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable as _, Selectable as _};
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::diff::{
    Diff, DiffAnnotation, DiffEvent, DiffFile, DiffFileStatus, DiffLinePosition, DiffMode,
    DiffSide, DiffState,
};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use sg_agents::{AgentState, Provider, Session};
use sg_git::{
    ChangeScope, Commit, CommitDetails, FileChange, FileState, RefKind, RefLabel, Repo,
    SubmoduleChange, relative_time,
};
use sg_github::{PrState, PullRequest};

use crate::agent_context::{self, Attachment};
// Layout lengths scale with the app's zoom; `gpui_kit::px` where they must
// not (window geometry, the native window buttons, synthetic events).
use crate::attention::Kind;
use crate::avatars;
use crate::chat::{ChatEvent, ChatSession};
use crate::difft_view::{self, DifftView};
use crate::file_tree::{self, TreeRow};
use crate::graph;
use crate::launch;
use crate::model::{self, Details, History, LoadState, SharedSessionIndex, WorktreeInfo};
use crate::notifications;
use crate::settings::DiffLayout;
use crate::switcher::{self, Destination, Entry};
use crate::workspace::{
    self, Member, RepositoryView, ReviewPosition, ReviewTab, TreeGroup, WindowRect,
};
use crate::zoom::{self, px};

const POLL_INTERVAL: Duration = Duration::from_secs(3);
/// Network requests run independently so they cannot delay local refreshes.
const PR_POLL_INTERVAL: Duration = Duration::from_secs(60);
/// Worktrees whose review state (diffs, history) stays loaded besides the
/// shown one: switching back to them is instant, others reload.
const CACHED_REVIEWS: usize = 6;

actions!(
    supergit,
    [
        Refresh,
        OpenRepository,
        CloseRepository,
        ToggleClaude,
        ToggleSidebar,
        ToggleTerminal,
        ToggleHistory,
        NewClaudeChat,
        OpenSwitcher,
        CloseSwitcher,
        SwitcherNext,
        SwitcherPrevious,
        OpenSettings,
        AskAgent,
        AskAgentNewConversation,
        ToggleKeepWorktree,
        CleanUpWorktree,
        UpdateBase,
        CheckForUpdates,
        ReviewBack,
        /// `MOD-enter` in an issue's comment or description: send it.
        SubmitText
    ]
);

mod stashes;

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

mod cherry_pick;

impl ReviewTab {
    fn from_name(name: &str) -> Self {
        match name {
            "changes" => Self::Changes,
            "prs" | "pr" => Self::PullRequests,
            "issues" | "issue" => Self::Issues,
            "files" => Self::Files,
            _ => Self::History,
        }
    }

    /// The panel's name, as its header and the rail's labels say it.
    fn title(self) -> &'static str {
        match self {
            Self::History => "History",
            Self::Changes => "Changes",
            Self::PullRequests => "Pull requests",
            Self::Issues => "Issues",
            Self::Files => "Files",
        }
    }
}

#[derive(Clone, Copy)]
enum LayoutPanel {
    /// The review panel's width beside the conversation.
    Review,
    /// The terminal panel's height (under the review).
    Terminal,
    Changes,
    /// The commit tree's height above a commit's details.
    History,
    CommitFiles,
    /// The file tree's width beside the file it shows.
    Files,
}

/// The project a sidebar row belongs to: the active one (live data, every
/// action) or another one, shown from its last snapshot.
#[derive(Clone, Copy)]
struct Scope<'a> {
    view: &'a RepositoryView,
    prs: &'a [PullRequest],
    /// The pull requests tell merged branches apart (completed worktrees).
    prs_fresh: bool,
    active: bool,
}

impl<'a> Scope<'a> {
    fn kept(&self, path: &Path) -> bool {
        self.view.worktrees.get(path).is_some_and(|view| view.kept)
    }

    fn pr_for_branch(&self, branch: Option<&str>) -> Option<&'a PullRequest> {
        let branch = branch?;
        // Open pull requests come first, so one wins over an old merged one.
        self.prs
            .iter()
            .find(|pr| pr.head_branch == branch && sg_github::head_in_same_repository(pr))
    }
}

/// A file list beside a diff: the Changes tab's, the selected commit's, or
/// the selected pull request's.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FileList {
    Changes,
    Commit,
    Pull,
}

#[derive(Clone, Copy)]
enum ContextScope {
    Auto,
    Hunk,
    File,
}

/// A worktree's review state while another worktree is shown. Each holds
/// its patches parsed and highlighted, so only the most recent are kept.
struct ReviewView {
    cached_at: Instant,
    details: Details,
    history: History,
    selected_commit: Option<String>,
    commit_patch: LoadState<String>,
    commit_submodules: Vec<SubmoduleChange>,
    changes_diff: Entity<DiffState>,
    commit_diff: Entity<DiffState>,
    changes_difft: Entity<DifftView>,
    commit_difft: Entity<DifftView>,
}

struct Switcher {
    previous_focus: Option<FocusHandle>,
    entries: Vec<Entry>,
    selected: usize,
    scroll: ScrollHandle,
}

pub struct SuperGitApp {
    worktree_dialog: Option<issue_worktree::WorktreeDialog>,
    worktree_dialog_handle: FocusHandle,
    cherry_pick: Option<cherry_pick::CherryPickDialog>,
    cherry_pick_handle: FocusHandle,
    creation_base: LoadState<sg_git::BaseInfo>,
    creation_base_task: Option<Task<()>>,
    base_update_error: Option<String>,
    sync_dialog: Option<sync::SyncDialog>,
    sync_focus: FocusHandle,
    base_update_paths: std::collections::HashSet<PathBuf>,
    cleanup_task: Option<Task<()>>,
    cleanup_paths: std::collections::HashSet<PathBuf>,
    cleanup_results: Vec<worktrees::CleanupResult>,
    cleanup_results_open: bool,
    stash_dialog: Option<stashes::StashDialog>,
    stash_handle: FocusHandle,
    observed_open_prs: HashMap<u64, worktrees::ObservedPr>,
    cleanup_attempted: std::collections::HashSet<String>,
    cleanup_preview: Option<worktrees::CleanupPreview>,
    cleanup_handle: FocusHandle,
    rebase_dialog: Option<base::RebaseDialog>,
    rebase_handle: FocusHandle,
    prs_fetched_at: Option<std::time::Instant>,
    focus_handle: FocusHandle,
    /// The header's repository and worktree names: selectable, `cmd-c`.
    header_selection: gpui_kit::base::TextSelectionHandle,
    /// Where the window buttons were last put (`None`: not yet).
    window_buttons_at: Option<Point<Pixels>>,
    /// A press on the header that may become a window drag.
    window_drag: bool,
    /// The conversation last picked in the tree: while it is on screen, it
    /// — not its worktree — shows selected in the tree.
    tree_agent: Option<String>,
    /// A conversation or a group being renamed in the tree (`tree_rename`).
    renaming: Option<tree_rename::Rename>,
    /// Projects whose saved view changed while they may not be open (a
    /// group, a fold): the next save writes them with the open one.
    views_changed: HashSet<PathBuf>,
    notified: HashMap<String, u64>,
    pending_notification: Option<notifications::Target>,
    /// Turns the sidebar's spinners a step at a time (`sidebar::SpinnerClock`).
    spinner: sidebar::SpinnerClock,
    base_inputs: HashMap<PathBuf, Entity<InputState>>,
    switcher_input: Entity<InputState>,
    switcher: Option<Switcher>,
    /// The active project's Git repository. Neither this nor `folder`
    /// shows the welcome screen (e.g. first launch from the Dock).
    repo: Option<Repo>,
    /// The active project when it is a plain folder: agents and the
    /// terminal work in it; everything Git (`repo`) stays off.
    folder: Option<PathBuf>,
    recent: Vec<PathBuf>,
    clone_repository: Option<clone_repository::CloneForm>,
    clone_focus: FocusHandle,
    launch_dir: PathBuf,
    index: SharedSessionIndex,

    worktrees: Vec<WorktreeInfo>,
    load_error: Option<String>,
    prs: Vec<PullRequest>,
    prs_error: Option<String>,
    prs_loaded: bool,
    /// The Pull requests tab: search, scope, details, merging.
    pulls: pulls::Pulls,
    /// The Issues tab: the list, search, scope, an issue in depth.
    issues: issues::Issues,
    /// The Files panel: the worktree's file tree and the file shown.
    browser: files::Browser,

    selected: Option<PathBuf>,
    /// What the review panel shows (or shows again when it opens); saved
    /// per project as `RepositoryView::review_tab`.
    tab: ReviewTab,
    details: Details,
    history: History,
    changes_diff: Entity<DiffState>,
    /// The sidebar's width (window-wide, not per project).
    sidebar_layout: Entity<ResizableState>,
    /// The sidebar's tree: its top project's row stays in sight.
    sidebar_scroll: ScrollHandle,
    /// The line diffs' pinned file headers, by `FileList`.
    diff_pins: [std::rc::Rc<crate::sticky::DiffPin>; 3],
    /// The conversation and the review panel right of it.
    review_layout: Entity<ResizableState>,
    changes_layout: Entity<ResizableState>,
    history_layout: Entity<ResizableState>,
    /// The commit tree's scroll: kept when a commit's details open under it.
    history_scroll: ScrollHandle,
    /// The selected commit's pane under the tree, scrolling as one.
    commit_chain: std::rc::Rc<commit_pane::ScrollChain>,
    history_search: Entity<InputState>,
    selected_commit: Option<String>,
    commit_diff: Entity<DiffState>,
    /// The same diffs through difftastic, loaded only while it is on.
    changes_difft: Entity<DifftView>,
    commit_difft: Entity<DifftView>,
    /// Unified or Split, for every diff (Settings).
    diff_layout: DiffLayout,
    /// What New / Resume open: SuperGIT's chat or the agent's TUI.
    agent_view: crate::settings::AgentView,
    /// Show diffs through difftastic (Settings); needs `difft` on PATH.
    difftastic: bool,
    /// `None` until looked up; then the installed version, if any.
    difft_version: Option<Option<String>>,
    commit_patch: LoadState<String>,
    /// The submodules the selected commit moves, inlined in its patch.
    commit_submodules: Vec<SubmoduleChange>,
    /// The selected commit's card (full message, dates); matched by sha.
    commit_details: Option<CommitDetails>,
    details_generation: u64,
    commit_generation: u64,

    git_editor: edit::GitEditor,
    /// Filters the Changes tab's file list by path.
    staged_commit: Option<staged_commit::StagedCommit>,
    staged_commit_handle: FocusHandle,
    changes_filter: Entity<InputState>,
    /// Folders collapsed in the Changes tab's tree view.
    changes_collapsed: HashSet<String>,
    /// Filters the selected commit's file list in the History tab.
    commit_filter: Entity<InputState>,
    commit_collapsed: HashSet<String>,
    commit_files_layout: Entity<ResizableState>,
    /// Inactive projects' last worktrees and PRs, for the sidebar and
    /// instant switching.
    project_cache: HashMap<PathBuf, projects::ProjectSnapshot>,
    /// Background reads of inactive projects that have no snapshot yet.
    project_loads: HashMap<PathBuf, projects::ProjectLoad>,

    /// Native agent conversations (Claude, Codex) per worktree (rows in the
    /// sidebar's tree, one on screen under the worktree's header).
    /// They keep running while other worktrees, or projects, are selected.
    chats: HashMap<PathBuf, Vec<Entity<ChatSession>>>,
    active_chat: HashMap<PathBuf, usize>,
    /// The repository root each conversation's worktree belongs to.
    chat_projects: HashMap<PathBuf, PathBuf>,
    chat_open: bool,
    /// Shells per worktree under the review (`cmd-j`).
    terminal_panel: terminal_panel::TerminalPanel,
    /// The radio (one for the app) and its player's state.
    radio: radio::RadioView,
    /// The agents' usage limits at the sidebar's foot.
    limits: limits::LimitsView,
    message: Option<(String, bool)>,

    persisted: workspace::Store,
    review_views: HashMap<PathBuf, ReviewView>,
    persist_task: Option<Task<()>>,
    window_rect: Option<WindowRect>,
    poll_task: Option<Task<()>>,
    prs_task: Option<Task<()>>,
    details_task: Option<Task<()>>,
    history_task: Option<Task<()>>,
    history_generation: u64,
    commit_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    /// Commit authors' GitHub avatars, loaded once per repository.
    avatars: avatars::Avatars,
    avatars_root: Option<PathBuf>,
    avatars_task: Option<Task<()>>,
    /// Other projects' avatars, shown at once when they become active again.
    project_avatars: HashMap<PathBuf, avatars::Avatars>,
    /// A release newer than this build, from the last update check.
    update: Option<sg_github::Release>,
    update_task: Option<Task<()>>,
    /// Downloading or installing `update`, or installed and awaiting a restart.
    update_job: Option<update_check::UpdateJob>,
    update_job_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SuperGitApp {
    pub fn new(
        project: Option<model::Project>,
        launch_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let switcher_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Branch, PR number, conversation or project…")
        });
        let switcher_subscription = cx.subscribe_in(
            &switcher_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.filter_switcher(cx),
                InputEvent::PressEnter { .. } => this.accept_switcher(window, cx),
                _ => {}
            },
        );
        let changes_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files"));
        let commit_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files"));
        let history_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search commits"));
        let history_search_subscription = cx.subscribe_in(
            &history_search,
            window,
            |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.open_history_match(cx),
                _ => {}
            },
        );
        let filter_subscriptions = [&changes_filter, &commit_filter].map(|input| {
            cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
        });
        // In "System" mode the theme follows macOS light/dark live.
        let appearance_subscription = cx.observe_window_appearance(window, |_, window, cx| {
            crate::appearance::system_appearance_changed(window, cx);
        });
        let settings = crate::settings::load();
        let diff_layout = settings.diff_layout;
        let agent_view = settings.agent_view;
        let changes_diff = new_diff_state(diff_layout, cx);
        let commit_diff = new_diff_state(diff_layout, cx);
        let changes_difft = cx.new(|cx| DifftView::new(diff_mode(diff_layout), cx));
        let commit_difft = cx.new(|cx| DifftView::new(diff_mode(diff_layout), cx));
        let pulls = pulls::Pulls::new(window, diff_layout, cx);
        let issues = issues::Issues::new(window, cx);

        let mut persisted = workspace::load();
        if let Some(project) = &project {
            persisted.projects.add(project.root());
            persisted
                .projects
                .set_folder(project.root(), matches!(project, model::Project::Folder(_)));
        }
        let chat_open = project
            .as_ref()
            .and_then(|project| persisted.repositories.get(project.root()))
            .map(|view| view.chat_open)
            .unwrap_or(true);
        let (repo, folder) = match project {
            Some(model::Project::Repo(repo)) => (Some(repo), None),
            Some(model::Project::Folder(root)) => (None, Some(root)),
            None => (None, None),
        };
        // `SUPERGIT_TAB` opens the review panel on that tab (a folder
        // project's only plugin is Files).
        let tab = match repo.as_ref().map(|repo| &repo.root).or(folder.as_ref()) {
            Some(root) => {
                let view = persisted.repositories.entry(root.clone()).or_default();
                if let Some(tab) =
                    initial_tab().filter(|tab| repo.is_some() || *tab == ReviewTab::Files)
                {
                    view.review_tab = tab;
                    view.review_open = true;
                }
                if repo.is_some() {
                    view.review_tab
                } else {
                    ReviewTab::Files
                }
            }
            None => initial_tab().unwrap_or_default(),
        };
        let quit_subscription = cx.on_app_quit(|this, cx| {
            this.persist_workspace(cx);
            async {}
        });
        let release_subscription = cx.on_release(|this, cx| this.persist_workspace(cx));
        let focus_handle = cx.focus_handle();
        let (radio, radio_subscriptions) = radio::RadioView::new(&settings, &focus_handle, cx);
        let (limits, limits_subscription) = limits::LimitsView::new(
            Provider::parse(&settings.agent).unwrap_or_default(),
            &focus_handle,
            cx,
        );
        let browser = files::Browser::new(window, &focus_handle, cx);
        // A selection in the header focuses the app, so `cmd-c` reaches the
        // window's copy (not, say, the chat's composer).
        let header_selection = gpui_kit::base::TextSelectionHandle::new("", cx);
        header_selection.focus_with(
            {
                let focus = focus_handle.clone();
                move |window, cx| window.focus(&focus, cx)
            },
            cx,
        );
        let bounds_subscription = cx.observe_window_bounds(window, |this, window, cx| {
            let bounds = window.window_bounds().get_bounds();
            this.window_rect = Some(WindowRect {
                x: bounds.origin.x.as_f32(),
                y: bounds.origin.y.as_f32(),
                width: bounds.size.width.as_f32(),
                height: bounds.size.height.as_f32(),
            });
            this.queue_persist(cx);
        });
        let mut this = Self {
            worktree_dialog: None,
            worktree_dialog_handle: cx.focus_handle(),
            cherry_pick: None,
            cherry_pick_handle: cx.focus_handle(),
            creation_base: LoadState::Loading,
            creation_base_task: None,
            base_update_error: None,
            sync_dialog: None,
            sync_focus: cx.focus_handle(),
            base_update_paths: Default::default(),
            cleanup_task: None,
            cleanup_paths: Default::default(),
            cleanup_results: Vec::new(),
            cleanup_results_open: false,
            stash_dialog: None,
            stash_handle: cx.focus_handle(),
            observed_open_prs: HashMap::new(),
            cleanup_attempted: Default::default(),
            cleanup_preview: None,
            cleanup_handle: cx.focus_handle(),
            rebase_dialog: None,
            rebase_handle: cx.focus_handle(),
            prs_fetched_at: None,
            focus_handle,
            header_selection,
            window_buttons_at: None,
            window_drag: false,
            tree_agent: None,
            renaming: None,
            views_changed: HashSet::new(),
            notified: HashMap::new(),
            pending_notification: None,
            spinner: Default::default(),
            base_inputs: HashMap::new(),
            switcher_input,
            switcher: None,
            repo,
            folder,
            recent: crate::recent::load(),
            clone_repository: None,
            clone_focus: cx.focus_handle(),
            launch_dir,
            index: Default::default(),
            worktrees: Vec::new(),
            load_error: None,
            prs: Vec::new(),
            prs_error: None,
            prs_loaded: false,
            pulls,
            issues,
            browser,
            selected: None,
            tab,
            details: Details::default(),
            history: History::default(),
            changes_diff,
            sidebar_layout: cx.new(|_| ResizableState::default()),
            sidebar_scroll: ScrollHandle::new(),
            diff_pins: Default::default(),
            review_layout: cx.new(|_| ResizableState::default()),
            changes_layout: cx.new(|_| ResizableState::default()),
            history_layout: cx.new(|_| ResizableState::default()),
            history_scroll: ScrollHandle::new(),
            commit_chain: std::rc::Rc::new(commit_pane::ScrollChain::new()),
            history_search,
            selected_commit: None,
            commit_diff,
            changes_difft,
            commit_difft,
            diff_layout,
            agent_view,
            difftastic: settings.difftastic,
            difft_version: None,
            commit_patch: LoadState::Loading,
            commit_submodules: Vec::new(),
            commit_details: None,
            details_generation: 0,
            commit_generation: 0,
            git_editor: Default::default(),
            staged_commit: None,
            staged_commit_handle: cx.focus_handle(),
            changes_filter,
            changes_collapsed: HashSet::new(),
            commit_filter,
            commit_collapsed: HashSet::new(),
            commit_files_layout: cx.new(|_| ResizableState::default()),
            project_cache: HashMap::new(),
            project_loads: HashMap::new(),
            chats: HashMap::new(),
            active_chat: HashMap::new(),
            chat_projects: HashMap::new(),
            chat_open,
            terminal_panel: terminal_panel::TerminalPanel::new(cx),
            radio,
            limits,
            message: None,
            persisted,
            review_views: HashMap::new(),
            persist_task: None,
            window_rect: None,
            poll_task: None,
            prs_task: None,
            details_task: None,
            history_task: None,
            history_generation: 0,
            commit_task: None,
            action_task: None,
            avatars: avatars::Avatars::new(),
            avatars_root: None,
            avatars_task: None,
            project_avatars: HashMap::new(),
            update: None,
            update_task: None,
            update_job: None,
            update_job_task: None,
            _subscriptions: vec![
                switcher_subscription,
                appearance_subscription,
                quit_subscription,
                release_subscription,
                bounds_subscription,
                history_search_subscription,
                limits_subscription,
            ],
        };
        this._subscriptions.extend(filter_subscriptions);
        this._subscriptions.extend(radio_subscriptions);
        #[cfg(feature = "screenshot")]
        {
            this.debug_radio(cx);
            this.debug_limits(cx);
        }
        // A focused element leaving the screen (the chat's text box when its
        // panel closes) sends keys to the window's root, which knows none of
        // the app's actions: the next ⌘L would do nothing. Take focus back.
        let focus_lost = cx.on_focus_lost(window, |this, window, cx| {
            this.focus_handle.focus(window, cx);
        });
        this._subscriptions.push(focus_lost);
        let zoomed = cx.observe_global::<zoom::Zoom>(|this, cx| this.zoom_changed(cx));
        this._subscriptions.push(zoomed);
        this.detect_difftastic(cx);
        this.focus_handle.focus(window, cx);
        this.start_polling(cx);
        this.load_inactive_projects(cx);
        this.start_update_checks(cx);
        this
    }

    /// The review panel's widest size beside the conversation, and its
    /// width now: what it keeps beside the conversation, or all the room
    /// between the sidebar and the rail while the conversation is hidden.
    fn pane_widths(&self, window: &Window, cx: &App) -> (f32, f32) {
        let total = self.body_width(window, cx);
        let review_max = (total - CHAT_MIN).max(REVIEW_MIN);
        let review = if self.chat_shown() {
            self.review_layout
                .read(cx)
                .sizes()
                .get(1)
                .map(|v| zoom::units(*v))
                .unwrap_or(self.repository_view().review_width)
                .clamp(REVIEW_MIN, review_max)
        } else {
            total.max(REVIEW_MIN)
        };
        (review_max, review)
    }

    /// The room left of the worktree's rail: the conversation's column
    /// and the review panel's share it.
    fn body_width(&self, window: &Window, cx: &App) -> f32 {
        // A worktree's rail stays at the right edge, panel open or not.
        let rail = if self.selected.is_some() && self.project_open() {
            RAIL_WIDTH
        } else {
            0.
        };
        zoom::units(window.viewport_size().width) - self.sidebar_width(cx) - rail
    }

    /// The review panel is on screen: right of the conversation, or in its
    /// place while the conversation is hidden (`cmd-l`).
    fn review_shown(&self) -> bool {
        self.selected.is_some() && self.review_open()
    }

    /// The review panel is open on one of the project's plugins.
    fn review_open(&self) -> bool {
        self.has_plugin(self.tab) && self.repository_view().review_open
    }

    /// The active project has this plugin: a repository has every one, a
    /// folder without Git the Files plugin alone.
    fn has_plugin(&self, tab: ReviewTab) -> bool {
        self.repo.is_some() || (self.folder.is_some() && tab == ReviewTab::Files)
    }

    /// The conversation is on screen under the worktree's header: always,
    /// unless it gave its room to the review panel (`cmd-l`).
    fn chat_shown(&self) -> bool {
        self.selected.is_some() && (self.chat_open || !self.review_open())
    }

    fn repository_view(&self) -> &RepositoryView {
        match self.active_root() {
            Some(root) => self.view_of(root),
            None => empty_view(),
        }
    }

    /// The active project's saved view, to change it.
    fn repository_view_mut(&mut self) -> Option<&mut RepositoryView> {
        let root = self.active_root()?.to_path_buf();
        Some(self.persisted.repositories.entry(root).or_default())
    }

    /// A project's saved view (the defaults until it has one).
    fn view_of(&self, root: &Path) -> &RepositoryView {
        self.persisted
            .repositories
            .get(root)
            .unwrap_or_else(|| empty_view())
    }

    /// Change `root`'s saved view and save it, also when that project is
    /// not the open one.
    fn change_view<R>(
        &mut self,
        root: &Path,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut RepositoryView) -> R,
    ) -> R {
        let view = self
            .persisted
            .repositories
            .entry(root.to_path_buf())
            .or_default();
        let result = change(view);
        self.views_changed.insert(root.to_path_buf());
        self.queue_persist(cx);
        cx.notify();
        result
    }

    fn queue_persist(&mut self, cx: &mut Context<Self>) {
        self.persist_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |this, cx| this.persist_workspace(cx));
        }));
    }

    fn capture_saved_review(&mut self, cx: &App) {
        let (Some(repo), Some(path)) = (&self.repo, &self.selected) else {
            return;
        };
        let position = |state: &Entity<DiffState>| {
            state.read(cx).selected_lines().map(|range| ReviewPosition {
                path: range.path().to_string(),
                line: range.start(),
                original: range.side() == DiffSide::Original,
            })
        };
        let changes = position(&self.changes_diff);
        let commit = position(&self.commit_diff);
        let view = self
            .persisted
            .repositories
            .entry(repo.root.clone())
            .or_default()
            .worktrees
            .entry(path.clone())
            .or_default();
        view.commit = self.selected_commit.clone();
        if changes.is_some() {
            view.changes_position = changes;
        }
        if commit.is_some() {
            view.commit_position = commit;
        }
    }

    fn persist_workspace(&mut self, cx: &App) {
        self.capture_saved_review(cx);
        let current = self.active_root().map(Path::to_path_buf);
        if let Some(root) = &current
            && !self.worktrees.is_empty()
        {
            let view = self.persisted.repositories.entry(root.clone()).or_default();
            view.selected = self.selected.clone();
            view.chat_open = self.chat_open;
            view.review_tab = self.tab;
        }
        // Conversations of every project, including those running in the
        // background while another project is shown.
        let mut touched: Vec<PathBuf> = current.into_iter().collect();
        for root in self.views_changed.drain() {
            if !touched.contains(&root) {
                touched.push(root);
            }
        }
        for (path, chats) in &self.chats {
            let Some(root) = self.chat_projects.get(path) else {
                continue;
            };
            let view = self.persisted.repositories.entry(root.clone()).or_default();
            let mut snapshots: Vec<_> = chats
                .iter()
                .map(|chat| chat.read(cx).snapshot(cx))
                .collect();
            if let Some(saved) = view.conversations.get(path) {
                snapshots.extend(
                    saved
                        .iter()
                        .filter(|conversation| !native_provider(&conversation.provider))
                        .cloned(),
                );
            }
            view.conversations.insert(path.clone(), snapshots);
            view.active_conversations.insert(
                path.clone(),
                self.active_chat.get(path).copied().unwrap_or(0),
            );
            if !touched.contains(root) {
                touched.push(root.clone());
            }
        }
        let views: Vec<_> = touched
            .iter()
            .filter_map(|root| {
                self.persisted
                    .repositories
                    .get(root)
                    .map(|view| (root.as_path(), view))
            })
            .collect();
        workspace::save(&views, &self.persisted.projects, self.window_rect);
    }

    fn cache_review(&mut self, cx: &App) {
        self.capture_saved_review(cx);
        if let Some(path) = &self.selected {
            self.review_views.insert(
                path.clone(),
                ReviewView {
                    cached_at: Instant::now(),
                    details: self.details.clone(),
                    history: self.history.clone(),
                    selected_commit: self.selected_commit.clone(),
                    commit_patch: self.commit_patch.clone(),
                    commit_submodules: self.commit_submodules.clone(),
                    changes_diff: self.changes_diff.clone(),
                    commit_diff: self.commit_diff.clone(),
                    changes_difft: self.changes_difft.clone(),
                    commit_difft: self.commit_difft.clone(),
                },
            );
            while self.review_views.len() > CACHED_REVIEWS {
                let oldest = self
                    .review_views
                    .iter()
                    .min_by_key(|(_, view)| view.cached_at)
                    .map(|(path, _)| path.clone());
                if let Some(oldest) = oldest {
                    self.review_views.remove(&oldest);
                }
            }
        }
    }

    fn restore_review(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if let Some(cached) = self.review_views.remove(&path) {
            self.details = cached.details;
            self.history = cached.history;
            self.selected_commit = cached.selected_commit;
            self.commit_patch = cached.commit_patch;
            self.commit_submodules = cached.commit_submodules;
            self.changes_diff = cached.changes_diff;
            self.commit_diff = cached.commit_diff;
            self.changes_difft = cached.changes_difft;
            self.commit_difft = cached.commit_difft;
            return;
        }
        let saved = self
            .repository_view()
            .worktrees
            .get(&path)
            .cloned()
            .unwrap_or_default();
        self.selected_commit = saved.commit;
        for (commit, entity) in [
            (false, self.changes_diff.clone()),
            (true, self.commit_diff.clone()),
        ] {
            let subscription = cx.subscribe(&entity, move |this, source, event: &DiffEvent, cx| {
                let active = if commit {
                    &this.commit_diff
                } else {
                    &this.changes_diff
                };
                if *active != source {
                    return;
                }
                if let DiffEvent::SelectionChanged(range) = event {
                    if !commit {
                        cx.notify();
                    }
                    let Some(range) = range else {
                        return;
                    };
                    this.remember_position(
                        ReviewPosition {
                            path: range.path().to_string(),
                            line: range.start(),
                            original: range.side() == DiffSide::Original,
                        },
                        commit,
                        cx,
                    );
                }
            });
            self._subscriptions.push(subscription);
        }
    }

    fn remember_position(
        &mut self,
        position: ReviewPosition,
        commit: bool,
        cx: &mut Context<Self>,
    ) {
        let (Some(repo), Some(path)) = (&self.repo, &self.selected) else {
            return;
        };
        let view = self
            .persisted
            .repositories
            .entry(repo.root.clone())
            .or_default()
            .worktrees
            .entry(path.clone())
            .or_default();
        if commit {
            view.commit_position = Some(position);
        } else {
            view.changes_position = Some(position);
        }
        self.queue_persist(cx);
    }

    fn restore_position(&mut self, commit: bool, cx: &mut Context<Self>) {
        let saved = self
            .selected
            .as_ref()
            .and_then(|path| self.repository_view().worktrees.get(path));
        let position = saved.and_then(|view| {
            if commit {
                view.commit_position.clone()
            } else {
                view.changes_position.clone()
            }
        });
        if let Some(position) = position {
            let (state, list) = if commit {
                (&self.commit_diff, FileList::Commit)
            } else {
                (&self.changes_diff, FileList::Changes)
            };
            self.diff_jumped_to(list, &position.path, cx);
            state.update(cx, |state, cx| {
                state.scroll_to_line(
                    DiffLinePosition::new(
                        position.path,
                        if position.original {
                            DiffSide::Original
                        } else {
                            DiffSide::Modified
                        },
                        position.line,
                    ),
                    cx,
                )
            });
        }
    }

    /// Flat paths or a folder tree in the Changes tab (remembered per repository).
    fn set_history_scope(&mut self, scope: model::history::HistoryScope, cx: &mut Context<Self>) {
        let Some(repo) = &self.repo else { return };
        self.persisted
            .repositories
            .entry(repo.root.clone())
            .or_default()
            .history_scope = scope;
        self.queue_persist(cx);
        // A walk of the other scope may be under way: this one replaces it.
        self.history_task = None;
        self.reload_history(cx);
        cx.notify();
    }

    fn set_changes_tree(&mut self, tree: bool, cx: &mut Context<Self>) {
        let Some(repo) = &self.repo else { return };
        self.persisted
            .repositories
            .entry(repo.root.clone())
            .or_default()
            .changes_tree = tree;
        self.queue_persist(cx);
        cx.notify();
    }

    /// Click handler for a file in `list`: scroll its diff to the file.
    fn open_file(list: FileList, path: String, cx: &mut Context<Self>) -> ClickHandler {
        Box::new(cx.listener(move |this, _: &ClickEvent, _, cx| {
            let (diff, difft) = match list {
                FileList::Pull => (this.pulls.diff.clone(), this.pulls.difft.clone()),
                FileList::Changes | FileList::Commit => {
                    let commit = list == FileList::Commit;
                    this.remember_position(
                        ReviewPosition {
                            path: path.clone(),
                            line: 1,
                            original: false,
                        },
                        commit,
                        cx,
                    );
                    if commit {
                        (this.commit_diff.clone(), this.commit_difft.clone())
                    } else {
                        (this.changes_diff.clone(), this.changes_difft.clone())
                    }
                }
            };
            diff.update(cx, |state, cx| state.scroll_to_file(&path, cx));
            difft.update(cx, |view, cx| view.scroll_to_file(&path, cx));
        }))
    }

    /// Right-click on a file row: ask an agent about that file.
    fn file_menu(
        &self,
        row: Stateful<Div>,
        path: String,
        list: FileList,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let viewed = if list == FileList::Pull {
            self.pr_file_checkbox(&path, cx)
        } else {
            None
        };
        let owner = cx.entity().downgrade();
        row.children(viewed)
            .context_menu(move |menu, _, cx| {
                let Some(owner) = owner.upgrade() else {
                    return menu;
                };
                owner.update(cx, |this, cx| this.context_menu(menu, Some(&path), cx))
            })
            .into_any_element()
    }

    fn toggle_dir(&mut self, list: FileList, path: String, cx: &mut Context<Self>) {
        let collapsed = match list {
            FileList::Changes => &mut self.changes_collapsed,
            FileList::Commit => &mut self.commit_collapsed,
            FileList::Pull => &mut self.pulls.files_collapsed,
        };
        if !collapsed.remove(&path) {
            collapsed.insert(path);
        }
        cx.notify();
    }

    fn remember_layout(
        &mut self,
        panel: LayoutPanel,
        state: &Entity<ResizableState>,
        cx: &mut Context<Self>,
    ) {
        // The review panel (right of the conversation) and the terminal come
        // second in their groups.
        let ix = if matches!(panel, LayoutPanel::Review | LayoutPanel::Terminal) {
            1
        } else {
            0
        };
        let Some(width) = state
            .read(cx)
            .sizes()
            .get(ix)
            .map(|width| zoom::units(*width))
        else {
            return;
        };
        let Some(view) = self.repository_view_mut() else {
            return;
        };
        match panel {
            LayoutPanel::Review => view.review_width = width,
            LayoutPanel::Terminal => view.terminal_height = width,
            LayoutPanel::Changes => view.changes_width = width,
            LayoutPanel::History => view.history_height = width,
            LayoutPanel::CommitFiles => view.commit_files_width = width,
            LayoutPanel::Files => view.files_width = width,
        }
        view.sanitize();
        self.queue_persist(cx);
    }

    fn navigation_entries(&self, cx: &App) -> Vec<Entry> {
        let mut entries = Vec::new();
        for info in self
            .worktrees
            .iter()
            .filter(|info| info.status.is_ok() && !info.wt.is_bare && info.wt.prunable.is_none())
        {
            let path = info.wt.path.clone();
            // A folder project's place is named after the folder.
            let name = info.name();
            let branch = match &info.wt.branch {
                _ if info.folder => name.as_str(),
                Some(branch) => branch.as_str(),
                None => "Detached HEAD",
            };
            let pr = self
                .pr_for_branch(info.wt.branch.as_deref())
                .map(|pr| format!(" #{} {}", pr.number, pr.title))
                .unwrap_or_default();
            let detail = path.display().to_string();
            let search = format!("{branch}{pr} {detail}");
            let kind = if info.folder { "Folder" } else { "Worktree" };
            entries.push(Entry {
                key: format!("worktree:{}", path.display()),
                path: path.clone(),
                title: format!("{branch}{pr}"),
                detail: format!("{kind} · {detail}"),
                search: search.clone(),
                destination: Destination::Worktree,
            });
            let mut opened_sessions = std::collections::HashSet::new();
            if let Some(chats) = self.chats.get(&path) {
                for chat in chats {
                    let chat = chat.read(cx);
                    let provider = chat.provider();
                    if let Some(id) = chat.session_id() {
                        opened_sessions.insert((provider, id.to_string()));
                    }
                    entries.push(Entry {
                        key: format!("chat:{}:{}", path.display(), chat.local_id()),
                        path: path.clone(),
                        title: chat.title(),
                        detail: format!("{} · {branch} · {}", provider.label(), path.display()),
                        search: format!("{} {search} {}", chat.title(), provider.as_str()),
                        destination: Destination::Conversation(chat.local_id().into()),
                    });
                }
            } else if let Some(chats) = self.repository_view().conversations.get(&path) {
                for chat in chats.iter() {
                    let Some(provider) = Provider::parse(&chat.provider) else {
                        continue;
                    };
                    if let Some(id) = &chat.session_id {
                        opened_sessions.insert((provider, id.clone()));
                    }
                    entries.push(Entry {
                        key: format!("chat:{}:{}", path.display(), chat.local_id),
                        path: path.clone(),
                        title: chat.display_title().to_string(),
                        detail: format!("{} · {branch} · {}", provider.label(), path.display()),
                        search: format!("{} {search} {}", chat.display_title(), provider.as_str()),
                        destination: Destination::Conversation(chat.local_id.clone()),
                    });
                }
            }
            for session in info
                .sessions
                .iter()
                .filter(|s| !opened_sessions.contains(&(s.provider, s.id.clone())))
            {
                let provider = session.provider;
                entries.push(Entry {
                    key: format!("session:{}:{}", provider.as_str(), session.id),
                    path: path.clone(),
                    title: session.title.clone(),
                    detail: format!("{} · {branch} · {}", provider.label(), path.display()),
                    search: format!("{} {search} {}", session.title, provider.as_str()),
                    destination: Destination::Transcript(session.clone()),
                });
            }
        }
        for root in self
            .persisted
            .projects
            .roots
            .iter()
            .filter(|root| self.active_root() != Some(root.as_path()))
        {
            let name = root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            entries.push(Entry {
                key: format!("project:{}", root.display()),
                path: root.clone(),
                title: name.clone(),
                detail: format!("Project · {}", root.display()),
                search: format!("{name} {} project", root.display()),
                destination: Destination::Project,
            });
        }
        entries
    }

    fn remember_target(&mut self, key: String, cx: &mut Context<Self>) {
        if let Some(view) = self.repository_view_mut() {
            let recent = &mut view.recent_targets;
            recent.retain(|previous| previous != &key);
            recent.insert(0, key);
            recent.truncate(50);
            self.queue_persist(cx);
        }
    }

    pub(crate) fn open_switcher(
        &mut self,
        _: &OpenSwitcher,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cleanup_preview.is_some() {
            self.close_cleanup_preview(window, cx);
        }
        self.close_rebase_dialog(window, cx);
        if self.switcher.is_some() {
            return;
        }
        self.switcher = Some(Switcher {
            previous_focus: window.focused(cx),
            entries: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
        });
        self.switcher_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.filter_switcher(cx);
    }

    fn filter_switcher(&mut self, cx: &mut Context<Self>) {
        let entries = switcher::ranked(
            &self.navigation_entries(cx),
            &self.switcher_input.read(cx).value(),
            &self.repository_view().recent_targets,
        );
        if let Some(switcher) = &mut self.switcher {
            switcher.entries = entries;
            switcher.selected = 0;
            switcher.scroll.scroll_to_item(0);
            cx.notify();
        }
    }

    fn close_switcher(&mut self, _: &CloseSwitcher, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(switcher) = self.switcher.take() {
            if let Some(focus) = switcher.previous_focus {
                focus.focus(window, cx);
            } else {
                self.focus_handle.focus(window, cx);
            }
            cx.notify();
        }
    }

    fn move_switcher(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(switcher) = &mut self.switcher {
            if switcher.entries.is_empty() {
                return;
            }
            switcher.selected = (switcher.selected as isize + delta)
                .rem_euclid(switcher.entries.len() as isize)
                as usize;
            switcher.scroll.scroll_to_item(switcher.selected);
            cx.notify();
        }
    }

    fn switcher_next(&mut self, _: &SwitcherNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_switcher(1, cx);
    }

    fn switcher_previous(&mut self, _: &SwitcherPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.move_switcher(-1, cx);
    }

    fn accept_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entry = self
            .switcher
            .as_ref()
            .and_then(|switcher| switcher.entries.get(switcher.selected))
            .cloned();
        let Some(entry) = entry else {
            return;
        };
        self.close_switcher(&CloseSwitcher, window, cx);
        self.open_destination(entry, window, cx);
    }

    fn open_destination(&mut self, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(entry.destination, Destination::Project) {
            self.remember_target(entry.key, cx);
            self.switch_project(entry.path, cx);
            return;
        }
        if self.cleanup_paths.contains(&entry.path) || self.base_update_paths.contains(&entry.path)
        {
            self.flash("A Git operation is in progress for this worktree", true, cx);
            return;
        }
        self.cleanup_results_open = false;
        if self.cleanup_preview.is_some() {
            self.close_cleanup_preview(window, cx);
        }
        self.close_rebase_dialog(window, cx);
        // A worktree can disappear between the search and Return.
        if !entry.path.is_dir() || !self.worktrees.iter().any(|info| info.path() == entry.path) {
            self.flash(
                "This worktree is no longer available. Refresh and try again.",
                true,
                cx,
            );
            return;
        }
        self.select_worktree(entry.path.clone(), cx);
        match entry.destination {
            Destination::Worktree | Destination::Project => {}
            Destination::Conversation(id) => {
                self.ensure_chats(&entry.path, window, cx);
                if let Some(ix) = self
                    .chats
                    .get(&entry.path)
                    .and_then(|chats| chats.iter().position(|chat| chat.read(cx).local_id() == id))
                {
                    self.active_chat.insert(entry.path, ix);
                    self.chat_open = true;
                    if let Some(chat) = self.active_chat_entity() {
                        chat.update(cx, |chat, cx| chat.focus_attention(window, cx));
                    }
                } else {
                    self.flash("This conversation is no longer available", true, cx);
                }
            }
            Destination::Transcript(session) => self.open_session_chat(session, window, cx),
        }
        self.remember_target(entry.key, cx);
        cx.notify();
    }

    fn render_switcher(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(switcher) = &self.switcher else {
            return div().into_any_element();
        };
        let theme = cx.theme().clone();
        let rows = switcher.entries.iter().enumerate().map(|(ix, entry)| {
            v_flex()
                .id(("switcher-entry", ix))
                .px_3()
                .py_2()
                .gap_1()
                .cursor_pointer()
                .bg(if ix == switcher.selected {
                    theme.list_active
                } else {
                    theme.background
                })
                .hover(|el| el.bg(theme.list_hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(switcher) = &mut this.switcher {
                        switcher.selected = ix;
                    }
                    this.accept_switcher(window, cx);
                }))
                .child(div().truncate().child(entry.title.clone()))
                .child(
                    div()
                        .text_xs()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(entry.detail.clone()),
                )
        });
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(64.))
            .bg(gpui_kit::black().opacity(0.35))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close_switcher(&CloseSwitcher, window, cx);
                }),
            )
            .child(
                v_flex()
                    .key_context("Switcher")
                    .w(px(620.))
                    .max_w_full()
                    .h_auto()
                    .bg(theme.background)
                    .border_1()
                    .border_color(theme.border)
                    .rounded_lg()
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_action(cx.listener(Self::close_switcher))
                    .on_action(cx.listener(Self::switcher_next))
                    .on_action(cx.listener(Self::switcher_previous))
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "up" => this.move_switcher(-1, cx),
                            "down" => this.move_switcher(1, cx),
                            "escape" => this.close_switcher(&CloseSwitcher, window, cx),
                            "enter" => this.accept_switcher(window, cx),
                            _ => return,
                        }
                        cx.stop_propagation();
                    }))
                    .child(div().p_2().child(Input::new(&self.switcher_input)))
                    .child(
                        v_flex()
                            .id("switcher-results")
                            .max_h(px(400.))
                            .overflow_y_scroll()
                            .track_scroll(&switcher.scroll)
                            .children(rows)
                            .when(switcher.entries.is_empty(), |el| {
                                el.child(
                                    div()
                                        .p_4()
                                        .text_color(theme.muted_foreground)
                                        .child("No matching worktrees or conversations"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("↑ ↓ Navigate    Return Open    Esc Cancel"),
                    ),
            )
            .into_any_element()
    }

    /// Where an agent in `info`'s worktree works, for its initial prompt.
    /// `root`: the project's (the main checkout, or a folder project's
    /// folder).
    fn place(root: &Path, info: &WorktreeInfo) -> crate::initial_prompt::Place {
        crate::initial_prompt::Place {
            worktree: info.wt.path.clone(),
            branch: info.wt.branch.clone(),
            repo: root.to_path_buf(),
            linked: !info.wt.is_main,
            folder: info.folder,
        }
    }

    // ---- data flow -------------------------------------------------------

    /// (Re)start the refresh loop. Restarting refreshes immediately, PRs included.
    fn start_polling(&mut self, cx: &mut Context<Self>) {
        self.start_base_polling(cx);
        if !self.project_open() {
            self.poll_task = None;
            self.prs_task = None;
            return;
        }
        self.poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some((project, index))) = this.read_with(cx, |this, _| {
                    this.active_project().map(|p| (p, this.index.clone()))
                }) else {
                    return;
                };
                let result = cx
                    .background_executor()
                    .spawn(async move { project.load(&index) })
                    .await;
                if this
                    .update(cx, |this, cx| this.apply_worktrees(result, cx))
                    .is_err()
                {
                    return;
                }
                cx.background_executor().timer(POLL_INTERVAL).await;
            }
        }));
        // Avatars and pull requests are GitHub's: a folder has neither.
        if self.repo.is_some() {
            self.load_avatars(cx);
            self.start_pr_polling(cx);
        } else {
            self.prs_task = None;
        }
    }

    /// (Re)start the pull request refresh loop; it fetches right away.
    fn start_pr_polling(&mut self, cx: &mut Context<Self>) {
        self.prs_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some(root)) =
                    this.read_with(cx, |this, _| this.repo.as_ref().map(|r| r.root.clone()))
                else {
                    return;
                };
                let prs = cx
                    .background_executor()
                    .spawn(async move {
                        if sg_github::gh_available() {
                            sg_github::list_prs(&root, 100, 30).map_err(|e| e.to_string())
                        } else {
                            Err("gh CLI not found — install it for pull requests".into())
                        }
                    })
                    .await;
                if this.update(cx, |this, cx| this.apply_prs(prs, cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(PR_POLL_INTERVAL).await;
            }
        }));
    }

    fn apply_worktrees(
        &mut self,
        result: anyhow::Result<Vec<WorktreeInfo>>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(list) => {
                self.load_error = None;
                self.worktrees = list;
                if let Some(root) = self.active_root().map(Path::to_path_buf) {
                    let places = self.worktrees.iter().map(|info| Self::place(&root, info));
                    crate::initial_prompt::Places::set_repo(&root, places, cx);
                    // Worktrees removed outside SuperGIT leave their groups:
                    // a new one at the same path starts in none. Only a whole
                    // list (the main checkout in it) says what is gone.
                    let worktrees = &self.worktrees;
                    let exists = |path: &Path| worktrees.iter().any(|info| info.path() == path);
                    if worktrees.iter().any(|info| info.wt.is_main)
                        && self
                            .persisted
                            .repositories
                            .get_mut(&root)
                            .is_some_and(|view| view.retain_grouped(exists))
                    {
                        self.queue_persist(cx);
                    }
                }
            }
            Err(e) => {
                self.load_error = Some(model::git_error_message(e));
                cx.notify();
                return;
            }
        }
        // Terminal conversations learn their titles from their sessions.
        for info in &self.worktrees {
            for chat in self.chats.get(info.path()).into_iter().flatten() {
                chat.update(cx, |chat, cx| chat.adopt_session_title(&info.sessions, cx));
            }
        }
        let previous = self.selected.clone();
        let valid = self
            .selected
            .as_ref()
            .is_some_and(|p| self.worktrees.iter().any(|w| &w.wt.path == p));
        if !valid {
            self.cache_review(cx);
            let preferred = self.active_root().and_then(|root| {
                (self.launch_dir == root)
                    .then(|| {
                        self.persisted
                            .repositories
                            .get(root)
                            .and_then(|view| view.selected.clone())
                    })
                    .flatten()
            });
            self.selected = preferred
                .filter(|path| {
                    self.worktrees.iter().any(|info| {
                        info.path() == path && info.path().is_dir() && info.wt.prunable.is_none()
                    })
                })
                .or_else(|| {
                    self.worktrees
                        .iter()
                        .filter(|w| {
                            !w.wt.is_bare
                                && w.wt.prunable.is_none()
                                && w.status.is_ok()
                                && !self.cleanup_paths.contains(w.path())
                        })
                        .filter(|w| self.launch_dir.starts_with(&w.wt.path))
                        .max_by_key(|w| w.wt.path.as_os_str().len())
                        .or_else(|| {
                            self.worktrees.iter().find(|w| {
                                !w.wt.is_bare
                                    && w.wt.prunable.is_none()
                                    && w.status.is_ok()
                                    && !self.cleanup_paths.contains(w.path())
                            })
                        })
                        .map(|w| w.wt.path.clone())
                });
        }
        if self.selected != previous {
            self.reset_details(cx);
            self.restore_review(cx);
            self.queue_persist(cx);
        }
        self.reload_details(cx);
        self.reload_history(cx);
        self.ensure_files(cx);
        if let Some(target) = self.pending_notification.take() {
            let this = cx.entity();
            if let Some(window) = cx.windows().first().copied() {
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.open_notification(target, window, cx));
                    });
                });
            }
        }
        #[cfg(feature = "screenshot")]
        self.debug_chat_once(cx);
        #[cfg(feature = "screenshot")]
        self.debug_rebase_once(cx);
        #[cfg(feature = "screenshot")]
        self.debug_cleanup_once(cx);
        #[cfg(feature = "screenshot")]
        self.debug_commit_once(cx);
        #[cfg(feature = "screenshot")]
        self.debug_drag_once(cx);
        #[cfg(feature = "screenshot")]
        self.debug_scroll_once(cx);
        #[cfg(feature = "screenshot")]
        self.debug_right_click_once(cx);
        cx.notify();
    }

    /// Screenshot builds only: `SUPERGIT_DEBUG_DRAG=x1,y1,x2,y2` drags the
    /// mouse between two window points five seconds after startup (press,
    /// move, release), then prints the window's selected text, which is
    /// what `cmd-c` copies: for checking text selection (diffs, chat).
    #[cfg(feature = "screenshot")]
    fn debug_drag_once(&mut self, cx: &mut Context<Self>) {
        let Ok(spec) = std::env::var("SUPERGIT_DEBUG_DRAG") else {
            return;
        };
        if std::env::var_os("SUPERGIT_DEBUG_DRAG_DONE").is_some() {
            return;
        }
        let coords: Vec<f32> = spec
            .split(',')
            .filter_map(|value| value.trim().parse().ok())
            .collect();
        let [x1, y1, x2, y2] = coords[..] else {
            return;
        };
        // SAFETY: isolated screenshot builds only, on the main thread.
        unsafe { std::env::set_var("SUPERGIT_DEBUG_DRAG_DONE", "1") };
        let Some(window) = cx.windows().first().copied() else {
            return;
        };
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            let px = gpui_kit::px;
            let (from, to) = (point(px(x1), px(y1)), point(px(x2), px(y2)));
            let middle = point((from.x + to.x) / 2., (from.y + to.y) / 2.);
            let move_to = |position, pressed_button| {
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button,
                    modifiers: Modifiers::default(),
                })
            };
            // As a hand would: hover, press, drag in steps, release, with
            // frames in between (hover and hit tests come from the last one).
            let steps = [
                move_to(from, None),
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: from,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                move_to(middle, Some(MouseButton::Left)),
                move_to(to, Some(MouseButton::Left)),
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: to,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }),
            ];
            for step in steps {
                // An unfocused window draws no frames of its own: draw each
                // one, so hit tests see the text that is on screen.
                let _ = window.update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.dispatch_event(step, cx);
                });
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
            }
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let _ = window.update(cx, |_, window, cx| {
                // Plain text projects its copy when painted.
                window.draw(cx).clear(cx);
                let text = gpui_kit::base::TextSelection::selected_text(window, cx);
                eprintln!("SUPERGIT_DEBUG_DRAG selected:\n{text}");
            });
        })
        .detach();
    }

    /// Screenshot builds only: `SUPERGIT_DEBUG_SCROLL=x,y,dy[,count]` turns
    /// the wheel at a window point (= PNG pixels) `count` times (default 1)
    /// by `dy` pixels each (negative: down the content) five seconds after
    /// startup, drawing a frame per turn: for checking nested scrolling.
    /// Several runs, one after another, separated by `;`.
    #[cfg(feature = "screenshot")]
    fn debug_scroll_once(&mut self, cx: &mut Context<Self>) {
        let Ok(spec) = std::env::var("SUPERGIT_DEBUG_SCROLL") else {
            return;
        };
        if std::env::var_os("SUPERGIT_DEBUG_SCROLL_DONE").is_some() {
            return;
        }
        let runs: Vec<(f32, f32, f32, usize)> = spec
            .split(';')
            .filter_map(|run| {
                let values: Vec<f32> = run
                    .split(',')
                    .filter_map(|value| value.trim().parse().ok())
                    .collect();
                match values[..] {
                    [x, y, dy] => Some((x, y, dy, 1)),
                    [x, y, dy, count] => Some((x, y, dy, count.max(1.) as usize)),
                    _ => None,
                }
            })
            .collect();
        // SAFETY: isolated screenshot builds only, on the main thread.
        unsafe { std::env::set_var("SUPERGIT_DEBUG_SCROLL_DONE", "1") };
        let Some(window) = cx.windows().first().copied() else {
            return;
        };
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            for (x, y, dy, count) in runs {
                let position = point(gpui_kit::px(x), gpui_kit::px(y));
                let _ = window.update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position,
                            pressed_button: None,
                            modifiers: Modifiers::default(),
                        }),
                        cx,
                    );
                });
                for _ in 0..count {
                    let _ = window.update(cx, |_, window, cx| {
                        window.draw(cx).clear(cx);
                        window.dispatch_event(
                            PlatformInput::Scroll(ScrollEvent {
                                position,
                                delta: ScrollDelta::Pixels(point(
                                    gpui_kit::px(0.),
                                    gpui_kit::px(dy),
                                )),
                                ..Default::default()
                            }),
                            cx,
                        );
                    });
                    cx.background_executor()
                        .timer(Duration::from_millis(60))
                        .await;
                }
            }
        })
        .detach();
    }

    /// Screenshot builds only: `SUPERGIT_DEBUG_COMMIT=<sha prefix>` selects
    /// that History commit two seconds after startup, as a click would.
    #[cfg(feature = "screenshot")]
    fn debug_commit_once(&mut self, cx: &mut Context<Self>) {
        let Ok(prefix) = std::env::var("SUPERGIT_DEBUG_COMMIT") else {
            return;
        };
        let Some(sha) = self
            .history
            .commits
            .value()
            .and_then(|commits| commits.iter().find(|c| c.sha.starts_with(&prefix)))
            .map(|c| c.sha.clone())
        else {
            return;
        };
        if std::env::var_os("SUPERGIT_DEBUG_COMMIT_DONE").is_some() {
            return;
        }
        // SAFETY: isolated screenshot builds only, on the main thread.
        unsafe { std::env::set_var("SUPERGIT_DEBUG_COMMIT_DONE", "1") };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = this.update(cx, |this, cx| this.select_commit(sha, cx));
        })
        .detach();
    }

    /// Screenshot builds only: `SUPERGIT_DEBUG_KEYS="h i escape b"` (with
    /// `SUPERGIT_DEBUG_CHAT=new`) types those keystrokes into the new
    /// conversation's composer three seconds later, a frame after each
    /// (`в:d`: `в` typed on `d`'s key, as in another layout), and prints
    /// the composer then.
    #[cfg(feature = "screenshot")]
    fn debug_type_keys(&self, keys: String, cx: &mut Context<Self>) {
        let (Some(chat), Some(window)) = (self.active_chat_entity(), cx.windows().first().copied())
        else {
            return;
        };
        // Once per screenshot run; `Keystroke::parse` wants it for good.
        let keys: &'static str = keys.leak();
        let keystrokes: Vec<Keystroke> = keys
            .split_whitespace()
            .filter_map(|token| match token.split_once(':') {
                Some((typed, key)) if !typed.is_empty() && !key.is_empty() => Some(Keystroke {
                    modifiers: Modifiers::default(),
                    key: key.to_string(),
                    key_char: Some(typed.to_string()),
                }),
                _ => Keystroke::parse(token)
                    .inspect_err(|error| eprintln!("SUPERGIT_DEBUG_KEYS: {token}: {error}"))
                    .ok(),
            })
            .collect();
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let _ = window.update(cx, |_, window, cx| {
                chat.update(cx, |chat, cx| chat.focus(window, cx));
                window.draw(cx).clear(cx);
                for keystroke in keystrokes {
                    window.dispatch_keystroke(keystroke, cx);
                    window.draw(cx).clear(cx);
                }
                eprintln!(
                    "SUPERGIT_DEBUG_KEYS composer: {}",
                    chat.read(cx).debug_composer(cx)
                );
            });
        })
        .detach();
    }

    /// Screenshot builds only: `SUPERGIT_DEBUG_CHAT=resume` opens the latest
    /// session in the panel, `SUPERGIT_DEBUG_CHAT=prompt:<text>` sends a turn.
    #[cfg(feature = "screenshot")]
    fn debug_chat_once(&mut self, cx: &mut Context<Self>) {
        if let Ok(query) = std::env::var("SUPERGIT_DEBUG_SWITCHER")
            && std::env::var_os("SUPERGIT_DEBUG_SWITCHER_DONE").is_none()
        {
            // SAFETY: isolated screenshot builds only, on the main thread.
            unsafe { std::env::set_var("SUPERGIT_DEBUG_SWITCHER_DONE", "1") };
            if let Some(window) = cx.windows().first().copied() {
                let this = cx.entity();
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| {
                            this.open_switcher(&OpenSwitcher, window, cx);
                            this.switcher_input
                                .update(cx, |input, cx| input.set_value(query, window, cx));
                            this.filter_switcher(cx);
                        });
                    });
                });
            }
        }
        // `SUPERGIT_DEBUG_TERMINAL_PANEL=1`: the terminal panel (`cmd-j`).
        if std::env::var_os("SUPERGIT_DEBUG_TERMINAL_PANEL").is_some()
            && std::env::var_os("SUPERGIT_DEBUG_TERMINAL_PANEL_DONE").is_none()
            && self.selected.is_some()
            && let Some(window) = cx.windows().first().copied()
        {
            // SAFETY: isolated screenshot builds only, on the main thread.
            unsafe { std::env::set_var("SUPERGIT_DEBUG_TERMINAL_PANEL_DONE", "1") };
            let this = cx.entity();
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        this.toggle_terminal(&ToggleTerminal, window, cx)
                    });
                });
            });
        }
        let Ok(spec) = std::env::var("SUPERGIT_DEBUG_CHAT") else {
            return;
        };
        if self.worktrees.is_empty() || std::env::var_os("SUPERGIT_DEBUG_CHAT_DONE").is_some() {
            return;
        }
        // SAFETY: screenshot/debug builds only; set once on the main thread.
        unsafe { std::env::set_var("SUPERGIT_DEBUG_CHAT_DONE", "1") };
        let Some(window) = cx.windows().first().copied() else {
            return;
        };
        let this = cx.entity();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                this.update(cx, |app, cx| {
                    // `SUPERGIT_DEBUG_AGENT=codex|claude` picks the agent.
                    let agent = std::env::var("SUPERGIT_DEBUG_AGENT")
                        .ok()
                        .and_then(|a| Provider::parse(&a));
                    if spec == "new" {
                        app.new_chat_with(agent.unwrap_or_else(default_provider), window, cx);
                        if let Ok(keys) = std::env::var("SUPERGIT_DEBUG_KEYS") {
                            app.debug_type_keys(keys, cx);
                        }
                    } else if spec == "resume" {
                        if let Some(s) = app.selected_info().and_then(|i| {
                            i.sessions
                                .iter()
                                .find(|s| agent.is_none_or(|a| s.provider == a))
                                .cloned()
                        }) {
                            app.open_session_chat(s, window, cx);
                        }
                    } else if let Some(prompt) = spec.strip_prefix("prompt:") {
                        // As the user does: a new conversation, the message
                        // in its composer, Send.
                        app.open_new_chat(
                            agent.unwrap_or_else(default_provider),
                            false,
                            window,
                            cx,
                        );
                        // `SUPERGIT_DEBUG_POLICY=read-only|auto|full-access` (Codex).
                        let policy = std::env::var("SUPERGIT_DEBUG_POLICY")
                            .ok()
                            .and_then(|p| sg_codex::Policy::parse(&p));
                        if let Some(chat) = app.active_chat_entity() {
                            chat.update(cx, |chat, cx| {
                                if let Some(policy) = policy {
                                    chat.set_policy(policy, cx);
                                }
                                chat.set_draft(prompt.into(), window, cx);
                                chat.send(window, cx);
                            });
                        }
                    }
                })
            });
        });
    }

    fn apply_prs(&mut self, result: Result<Vec<PullRequest>, String>, cx: &mut Context<Self>) {
        let was_loaded = self.prs_loaded;
        self.prs_loaded = true;
        match result {
            Ok(prs) => {
                self.prs_fetched_at = Some(std::time::Instant::now());
                self.prs = prs;
                self.prs_error = None;
                self.observe_cleanup_prs(cx);
            }
            Err(e) => self.prs_error = Some(e),
        }
        if !was_loaded
            && self
                .selected_info()
                .is_some_and(|info| self.is_completed(info, cx))
        {
            self.set_completed_collapsed(false, cx);
        }
        #[cfg(feature = "screenshot")]
        if std::env::var_os("SUPERGIT_DEBUG_CLEANUP").is_some()
            && std::env::var_os("SUPERGIT_DEBUG_CLEANUP_DONE").is_none()
        {
            let paths: Vec<_> = self
                .worktrees
                .iter()
                .filter(|info| self.is_completed(info, cx))
                .map(|info| info.wt.path.clone())
                .collect();
            if !paths.is_empty() {
                // SAFETY: isolated screenshot builds only, on the main thread.
                unsafe { std::env::set_var("SUPERGIT_DEBUG_CLEANUP_DONE", "1") };
                let owner = cx.entity();
                if let Some(window) = cx.windows().first().copied() {
                    cx.defer(move |cx| {
                        let _ = window.update(cx, |_, window, cx| {
                            owner.update(cx, |this, cx| {
                                this.open_cleanup_preview(paths, window, cx)
                            });
                        });
                    });
                }
            }
        }
        cx.notify();
    }

    fn selected_info(&self) -> Option<&WorktreeInfo> {
        let path = self.selected.as_ref()?;
        self.worktrees.iter().find(|w| &w.wt.path == path)
    }

    fn pr_for_branch(&self, branch: Option<&str>) -> Option<&PullRequest> {
        let branch = branch?;
        // `prs` lists open ones first, so an open PR wins over an old merged one.
        self.prs
            .iter()
            .find(|pr| pr.head_branch == branch && sg_github::head_in_same_repository(pr))
    }

    fn reload_details(&mut self, cx: &mut Context<Self>) {
        // Let a slow read finish instead of canceling it on every poll. A
        // folder project has no Git to read.
        if self.details_task.is_some() || self.repo.is_none() {
            return;
        }
        let Some(info) = self.selected_info() else {
            return;
        };
        let path = info.wt.path.clone();
        let status = info.status.clone();
        let base = self.comparison_base();
        let scope = self.change_scope();
        self.details_generation += 1;
        let generation = self.details_generation;
        self.details_task = Some(cx.spawn(async move |this, cx| {
            let details = cx
                .background_executor()
                .spawn(async move { model::load_details(&path, status, base, scope) })
                .await;
            this.update(cx, |this, cx| {
                if generation == this.details_generation {
                    this.details_task = None;
                    this.apply_details(details, cx);
                }
            })
            .ok();
        }));
    }

    fn apply_details(&mut self, mut details: Details, cx: &mut Context<Self>) {
        if self.selected.as_ref() != Some(&details.path)
            || self.comparison_base() != details.base
            || self.change_scope() != details.scope
        {
            return;
        }
        let mut patch_changed = false;
        if let LoadState::Ready(patch) = &details.patch
            && (self.details.patch.value() != Some(patch) || details.path != self.details.path)
        {
            match crate::syntax::parse_patch(patch) {
                Ok(files) => {
                    self.changes_diff
                        .update(cx, |state, cx| state.set_files(files, cx));
                    self.restore_position(false, cx);
                    patch_changed = true;
                }
                Err(error) => {
                    details.patch =
                        LoadState::from_result(Err(format!("Cannot display diff: {error}")));
                }
            }
        }
        self.details.update(details);
        if patch_changed {
            self.refresh_difft(FileList::Changes, cx);
        }
        #[cfg(feature = "screenshot")]
        if std::env::var_os("SUPERGIT_DEBUG_CONTEXT").is_some()
            && std::env::var_os("SUPERGIT_DEBUG_CONTEXT_DONE").is_none()
            && self.details.patch.value().is_some()
        {
            // SAFETY: isolated screenshot builds only, on the main thread.
            unsafe { std::env::set_var("SUPERGIT_DEBUG_CONTEXT_DONE", "1") };
            if let Some(window) = cx.windows().first().copied() {
                let owner = cx.entity();
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        owner.update(cx, |this, cx| this.ask_agent(&AskAgent, window, cx));
                    });
                });
            }
        }
        cx.notify();
    }

    fn reload_history(&mut self, cx: &mut Context<Self>) {
        self.load_history(self.history.limit(), cx);
    }

    fn load_history(&mut self, limit: usize, cx: &mut Context<Self>) {
        let shown = self.tab == ReviewTab::History && self.review_shown();
        if !shown || self.history_task.is_some() {
            return;
        }
        let Some(path) = self.selected.clone() else {
            return;
        };
        let source = self.repo.as_ref().and_then(|repo| {
            let status = self.selected_info()?.status.as_ref().ok()?;
            Some(model::HistorySource::new(&repo.common_dir, status))
        });
        let previous = self.history.clone();
        let scope = self.repository_view().history_scope;
        self.history_generation += 1;
        let generation = self.history_generation;
        self.history_task = Some(cx.spawn(async move |this, cx| {
            let selected = path.clone();
            let history = cx
                .background_executor()
                .spawn(async move { previous.load_in(&path, source.as_ref(), limit, scope) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if generation == this.history_generation
                    && this.selected.as_ref() == Some(&selected)
                {
                    this.history_task = None;
                    this.apply_history(history, cx);
                }
            });
        }));
    }

    fn apply_history(&mut self, history: History, cx: &mut Context<Self>) {
        // A failed history refresh must not clear the current review selection.
        if let LoadState::Ready(commits) = &history.commits
            && let Some(sha) = &self.selected_commit
            && !commits.iter().any(|c| &c.sha == sha)
        {
            self.selected_commit = None;
            self.commit_task = None;
            self.commit_generation += 1;
            self.commit_patch = LoadState::Loading;
            self.commit_submodules.clear();
            self.commit_diff
                .update(cx, |state, cx| state.set_files(Vec::new(), cx));
            self.commit_difft.update(cx, |view, cx| view.clear(cx));
        }
        self.history.update(history);
        // A commit restored for this worktree loads its details; none is
        // picked for the user: History opens on the tree alone.
        if self.tab == ReviewTab::History
            && self.commit_task.is_none()
            && self.commit_patch.is_loading()
            && let Some(sha) = self.selected_commit.clone()
        {
            self.select_commit(sha, cx);
        }
        cx.notify();
    }

    fn open_history_match(&mut self, cx: &mut Context<Self>) {
        let terms = model::history::search_terms(&self.history_search.read(cx).value());
        let Some(sha) = self.history.commits.value().and_then(|commits| {
            commits
                .iter()
                .find(|commit| model::history::matches_commit(commit, &terms))
                .map(|commit| commit.sha.clone())
        }) else {
            return;
        };
        self.select_commit(sha, cx);
    }

    fn reset_details(&mut self, cx: &mut Context<Self>) {
        self.reset_edit_selection();
        self.details_generation += 1;
        self.commit_generation += 1;
        self.history_generation += 1;
        self.details_task = None;
        self.history_task = None;
        self.commit_task = None;
        self.details = Details::default();
        self.history = History::default();
        self.selected_commit = None;
        self.commit_patch = LoadState::Loading;
        self.commit_submodules.clear();
        self.changes_diff = new_diff_state(self.diff_layout, cx);
        self.commit_diff = new_diff_state(self.diff_layout, cx);
        let mode = diff_mode(self.diff_layout);
        self.changes_difft = cx.new(|cx| DifftView::new(mode, cx));
        self.commit_difft = cx.new(|cx| DifftView::new(mode, cx));
    }

    fn select_worktree(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.selected.as_ref() != Some(&path) {
            self.reset_edit_selection();
        }
        if self.cleanup_paths.contains(&path) || self.base_update_paths.contains(&path) {
            self.flash("A Git operation is in progress for this worktree", true, cx);
            return;
        }
        if self
            .worktrees
            .iter()
            .find(|info| info.path() == path)
            .is_some_and(|info| self.is_completed(info, cx))
        {
            self.set_completed_collapsed(false, cx);
        }
        self.remember_target(format!("worktree:{}", path.display()), cx);
        if self.selected.as_ref() == Some(&path) {
            return;
        }
        self.cache_review(cx);
        self.selected = Some(path);
        self.reset_details(cx);
        self.restore_review(cx);
        // A restored review may predate turning difftastic on.
        self.refresh_difft(FileList::Changes, cx);
        self.refresh_difft(FileList::Commit, cx);
        self.reload_details(cx);
        self.reload_history(cx);
        self.queue_persist(cx);
        cx.notify();
    }

    fn select_commit(&mut self, sha: String, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if self.selected_commit.as_ref() != Some(&sha) {
            self.capture_saved_review(cx);
            if let (Some(repo), Some(path)) = (&self.repo, &self.selected) {
                self.persisted
                    .repositories
                    .entry(repo.root.clone())
                    .or_default()
                    .worktrees
                    .entry(path.clone())
                    .or_default()
                    .commit_position = None;
            }
            self.commit_patch = LoadState::Loading;
            self.commit_submodules.clear();
            self.commit_diff
                .update(cx, |state, cx| state.set_files(Vec::new(), cx));
            self.commit_difft.update(cx, |view, cx| view.clear(cx));
            self.commit_chain.reset();
        }
        self.selected_commit = Some(sha.clone());
        self.commit_generation += 1;
        let generation = self.commit_generation;
        self.commit_task = Some(cx.spawn(async move |this, cx| {
            let request_path = path.clone();
            let request_sha = sha.clone();
            let (patch, details) = cx
                .background_executor()
                .spawn(async move {
                    let (patch, details) = sg_git::parallel::join(
                        || sg_git::commit_patch(&request_path, &request_sha),
                        || sg_git::commit_details(&request_path, &request_sha),
                    );
                    // The card is extra: without it the diff still shows.
                    (patch.map_err(model::git_error_message), details.ok())
                })
                .await;
            this.update(cx, |this, cx| {
                if generation != this.commit_generation
                    || this.selected.as_ref() != Some(&path)
                    || this.selected_commit.as_ref() != Some(&sha)
                {
                    return;
                }
                let patch = patch.and_then(|patch| {
                    let files = crate::syntax::parse_patch(&patch.text)
                        .map_err(|e| format!("Cannot display commit diff: {e}"))?;
                    this.commit_diff
                        .update(cx, |state, cx| state.set_files(files, cx));
                    this.commit_submodules = patch.submodules;
                    Ok(patch.text)
                });
                this.commit_patch.update(LoadState::from_result(patch));
                this.commit_details = details;
                this.commit_task = None;
                this.refresh_difft(FileList::Commit, cx);
                this.restore_position(true, cx);
                this.queue_persist(cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The app's zoom changed (`zoom.rs`). Split panels keep their sizes in
    /// the window's points: they take their saved sizes again, at the new
    /// zoom.
    fn zoom_changed(&mut self, cx: &mut Context<Self>) {
        for layout in [
            &mut self.sidebar_layout,
            &mut self.review_layout,
            &mut self.changes_layout,
            &mut self.history_layout,
            &mut self.commit_files_layout,
            &mut self.pulls.files_layout,
        ] {
            *layout = cx.new(|_| ResizableState::default());
        }
        self.terminal_panel.reset_layout(cx);
        self.browser.rezoom(cx);
        self.flash(format!("Zoom {}%", zoom::percent()), false, cx);
    }

    fn flash(&mut self, message: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        let message = message
            .into()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        self.message = Some((message, is_error));
        cx.notify();
    }

    fn report(&mut self, result: anyhow::Result<()>, ok: &str, cx: &mut Context<Self>) {
        match result {
            Ok(()) => self.flash(ok, false, cx),
            Err(e) => self.flash(format!("{e:#}"), true, cx),
        }
    }

    /// Open the repository containing `path`, else `path` as a folder
    /// project (from the dialog, a recent entry, the sidebar, a folder
    /// dropped on the Dock icon or `open -a SuperGIT <dir>`) and add it to
    /// the sidebar's projects. The previous project keeps its conversations
    /// running. Returns whether it opened.
    pub fn open_path(&mut self, path: PathBuf, cx: &mut Context<Self>) -> bool {
        // Git's quick `rev-parse`, or a stat or two for a folder.
        let project = match model::Project::open(&path) {
            Ok(project) => project,
            Err(e) => {
                self.flash(format!("{e:#}"), true, cx);
                return false;
            }
        };
        let root = project.root().to_path_buf();
        let same_root = self.active_root() == Some(root.as_path());
        // A folder turned repository (`git init`), or the other way round,
        // opens afresh.
        let same = same_root && self.repo.is_some() == matches!(project, model::Project::Repo(_));
        if !same && self.git_operation_running() {
            self.flash(
                "Wait for the running Git operation before switching projects",
                true,
                cx,
            );
            return false;
        }
        self.persist_workspace(cx);
        self.cache_review(cx);
        crate::recent::remember(&root);
        self.recent = crate::recent::load();
        self.persisted.projects.add(&root);
        self.persisted
            .projects
            .set_folder(&root, matches!(project, model::Project::Folder(_)));
        self.launch_dir = path;
        if !same {
            if same_root {
                // Its places were the other kind's: nothing to keep.
                self.worktrees.clear();
            }
            self.stash_project();
            (self.repo, self.folder) = match project {
                model::Project::Repo(repo) => (Some(repo), None),
                model::Project::Folder(root) => (None, Some(root)),
            };
            self.reset_view(cx);
            self.review_layout = cx.new(|_| ResizableState::default());
            self.terminal_panel.reset_layout(cx);
            self.changes_layout = cx.new(|_| ResizableState::default());
            self.history_layout = cx.new(|_| ResizableState::default());
            self.commit_files_layout = cx.new(|_| ResizableState::default());
            self.chat_open = self.repository_view().chat_open;
            self.tab = self.repository_view().review_tab;
            if !self.has_plugin(self.tab) {
                self.tab = ReviewTab::Files;
            }
            self.restore_project(cx);
        } else {
            self.selected = None; // re-pick the worktree containing `path`
        }
        self.message = None;
        self.start_polling(cx);
        self.queue_persist(cx);
        cx.notify();
        true
    }

    /// GitHub avatars for the commit list, once per repository.
    fn load_avatars(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.repo.as_ref().map(|repo| repo.root.clone()) else {
            return;
        };
        if self.avatars_root.as_ref() == Some(&root) {
            return;
        }
        if let Some(previous) = self.avatars_root.replace(root.clone()) {
            let avatars = std::mem::take(&mut self.avatars);
            self.project_avatars.insert(previous, avatars);
        }
        // Shown until the refresh (cached, so quick) brings new authors.
        self.avatars = self.project_avatars.remove(&root).unwrap_or_default();
        self.avatars_task = Some(cx.spawn(async move |this, cx| {
            let request = root.clone();
            let avatars = cx
                .background_executor()
                .spawn(async move { avatars::load(&request) })
                .await;
            this.update(cx, |this, cx| {
                if this.avatars_root.as_ref() == Some(&root) {
                    this.avatars = avatars;
                    this.avatars_task = None;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn reset_view(&mut self, cx: &mut Context<Self>) {
        self.worktree_dialog = None;
        self.cherry_pick = None;
        self.creation_base = LoadState::Loading;
        self.base_update_error = None;
        self.sync_dialog = None;
        self.observed_open_prs.clear();
        self.cleanup_attempted.clear();
        self.cleanup_results.clear();
        self.cleanup_results_open = false;
        self.cleanup_preview = None;
        self.rebase_dialog = None;
        self.stash_dialog = None;
        self.prs_fetched_at = None;
        self.worktrees.clear();
        self.load_error = None;
        self.prs.clear();
        self.prs_error = None;
        self.prs_loaded = false;
        self.pulls.reset(cx);
        self.issues.reset();
        self.browser.reset(cx);
        self.staged_commit = None;
        self.selected = None;
        self.reset_details(cx);
    }

    pub fn open_repository(&mut self, _: &OpenRepository, _: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| this.open_path(path, cx)).ok();
            }
        })
        .detach();
    }

    /// Back to the welcome screen with the recent repositories.
    pub fn close_repository(
        &mut self,
        _: &CloseRepository,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_project(cx);
    }

    fn leave_project(&mut self, cx: &mut Context<Self>) {
        if self.git_operation_running() {
            self.flash("Wait for the running Git operation first", true, cx);
            return;
        }
        self.persist_workspace(cx);
        self.cache_review(cx);
        self.stash_project();
        self.repo = None;
        self.folder = None;
        self.poll_task = None;
        self.prs_task = None;
        self.reset_view(cx);
        self.recent = crate::recent::load();
        cx.notify();
    }

    // ---- agent panel -------------------------------------------------------

    fn watch_chat(&mut self, path: PathBuf, chat: &Entity<ChatSession>, cx: &mut Context<Self>) {
        let Some(repository) = self.active_root().map(Path::to_path_buf) else {
            return;
        };
        self.chat_projects.insert(path.clone(), repository.clone());
        let key = format!(
            "{}:{}:{}",
            repository.display(),
            path.display(),
            chat.read(cx).local_id()
        );
        self.notified
            .insert(key.clone(), chat.read(cx).attention().revision);
        cx.observe(chat, move |this, chat, cx| {
            let revision = chat.read(cx).attention().revision;
            let revision_changed = this.notified.insert(key.clone(), revision) != Some(revision);
            let focused = this.chat_focused(&repository, &path, &chat, cx);
            if focused && chat.read(cx).follows_tail(cx) {
                chat.update(cx, |chat, cx| chat.mark_seen(cx));
            }
            if revision_changed {
                this.announce(&repository, &path, &chat, focused, cx);
                this.limits_turn_ended(chat.read(cx).provider(), cx);
            }
            this.queue_persist(cx);
            cx.notify();
        })
        .detach();
        cx.subscribe(chat, |this, _, event: &ChatEvent, cx| match event {
            ChatEvent::PickedView(view) => this.remember_agent_view(*view, cx),
            ChatEvent::OpenFile {
                worktree,
                cwd,
                target,
            } => this.open_file_link(worktree.clone(), cwd.clone(), target, cx),
        })
        .detach();
    }

    /// The user is looking at this conversation: it is the selected
    /// worktree's chat on screen, with nothing over it, in the active window.
    fn chat_focused(
        &self,
        repository: &Path,
        path: &Path,
        chat: &Entity<ChatSession>,
        cx: &mut App,
    ) -> bool {
        self.active_root() == Some(repository)
            && self.selected.as_deref() == Some(path)
            && self.chat_shown()
            && !self.cleanup_results_open
            && self.switcher.is_none()
            && self.cleanup_preview.is_none()
            && self.rebase_dialog.is_none()
            && self
                .active_chat_entity()
                .is_some_and(|active| active == *chat)
            && cx.windows().first().is_some_and(|window| {
                window
                    .update(cx, |_, window, _| window.is_window_active())
                    .unwrap_or(false)
            })
    }

    /// A conversation's new attention state, announced: its sound and a
    /// banner saying where (project / worktree), what happened, and in a
    /// sentence what the agent did or wants. The sentence may take a few
    /// seconds (Haiku sums up a finished turn): the sound waits for the
    /// banner, and neither comes if the user got to the conversation first.
    fn announce(
        &mut self,
        repository: &Path,
        path: &Path,
        chat: &Entity<ChatSession>,
        focused: bool,
        cx: &mut Context<Self>,
    ) {
        let state = chat.read(cx).attention().clone();
        let settings = crate::settings::load();
        let needs_you = matches!(state.kind, Kind::Approval | Kind::Question);
        let sound = state
            .should_notify(focused, true, true)
            .then(|| settings.sound(needs_you).map(str::to_string))
            .flatten();
        if !state.should_notify(
            focused,
            settings.notify_approvals,
            settings.notify_completions,
        ) {
            if let Some(sound) = sound {
                crate::sound::play(&sound);
            }
            return;
        }
        let session = chat.read(cx);
        let provider = session.provider();
        let target = notifications::Target {
            repository: repository.to_path_buf(),
            worktree: path.to_path_buf(),
            provider: provider.as_str().into(),
            conversation: session.local_id().to_string(),
        };
        let source = session.notice_source(state.kind);
        // With nothing to say, the conversation's name at least.
        let fallback = session.title();
        let title = self.place_label(repository, path);
        let subtitle = match state.kind {
            Kind::Approval => format!("{} needs your approval", provider.label()),
            Kind::Question => format!("{} has a question", provider.label()),
            Kind::Failed => format!("{} failed", provider.label()),
            _ => format!("{} finished", provider.label()),
        };
        // A thread of its own: summing up waits seconds on `claude`.
        let (tx, rx) = futures::channel::oneshot::channel();
        let _ = std::thread::Builder::new()
            .name("notification".into())
            .spawn(move || {
                let _ = tx.send(source.body());
            });
        let (repository, path) = (repository.to_path_buf(), path.to_path_buf());
        let chat = chat.downgrade();
        let revision = state.revision;
        cx.spawn(async move |this, cx| {
            let body = rx.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                let Some(chat) = chat.upgrade() else {
                    return;
                };
                let now = chat.read(cx).attention();
                if now.revision != revision
                    || !now.unread
                    || this.chat_focused(&repository, &path, &chat, cx)
                {
                    return;
                }
                if let Some(sound) = sound {
                    crate::sound::play(&sound);
                }
                let message = notifications::Message {
                    title,
                    subtitle,
                    body: body.unwrap_or(fallback),
                };
                notifications::deliver(&target, revision, &message, cx);
            });
        })
        .detach();
    }

    /// Where a conversation runs, in its notifications: "repo / worktree"
    /// as the header says it, a folder project's name alone.
    fn place_label(&self, root: &Path, worktree: &Path) -> String {
        let project = projects::project_name(root);
        if self.is_folder_project(root) {
            return project;
        }
        let worktrees = if self.active_root() == Some(root) {
            Some(self.worktrees.as_slice())
        } else {
            self.snapshot_scope(root).map(|(_, worktrees)| worktrees)
        };
        let name = worktrees
            .and_then(|list| list.iter().find(|info| info.path() == worktree))
            .map(WorktreeInfo::name)
            .unwrap_or_else(|| projects::project_name(worktree));
        format!("{project} / {name}")
    }

    pub fn open_notification(
        &mut self,
        target: notifications::Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !native_provider(&target.provider) {
            self.flash(
                "This provider does not support notification navigation yet",
                true,
                cx,
            );
            return;
        }
        if self.active_root() != Some(target.repository.as_path()) {
            // A cached project restores its worktrees at once and takes the
            // pending destination right away; otherwise the first poll does.
            let repository = target.repository.clone();
            self.pending_notification = Some(target);
            if !self.open_path(repository, cx) {
                self.pending_notification = None;
            }
            return;
        }
        if self.worktrees.is_empty() {
            self.pending_notification = Some(target);
            return;
        }
        self.open_destination(
            Entry {
                key: format!("chat:{}:{}", target.worktree.display(), target.conversation),
                path: target.worktree,
                title: String::new(),
                detail: String::new(),
                search: String::new(),
                destination: Destination::Conversation(target.conversation),
            },
            window,
            cx,
        );
        window.activate_window();
        cx.activate(true);
    }

    fn add_chat(
        &mut self,
        path: PathBuf,
        chat: Entity<ChatSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        chat.update(cx, |chat, cx| {
            chat.set_git_busy(self.base_update_paths.contains(&path), cx)
        });
        // Re-render (sidebar dots, title counts) whenever a conversation changes.
        self.watch_chat(path.clone(), &chat, cx);
        let list = self.chats.entry(path.clone()).or_default();
        list.push(chat.clone());
        self.active_chat.insert(path, list.len() - 1);
        self.chat_open = true;
        self.queue_persist(cx);
        chat.update(cx, |chat, cx| chat.focus(window, cx));
        cx.notify();
    }

    /// New (`+`, MOD-n): a new conversation for the selected worktree, with
    /// the agent and the view picked last, both switchable on its screen
    /// until the first message, which starts the agent (a terminal one
    /// also starts with Start).
    pub fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_chat(default_provider(), false, window, cx);
    }

    /// A new conversation with this agent that starts at once: its TUI in
    /// the terminal view (Start {agent} here, context or a draft to type in).
    pub fn new_chat_with(
        &mut self,
        provider: Provider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_new_chat(provider, true, window, cx);
    }

    fn open_new_chat(
        &mut self,
        provider: Provider,
        start: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if self.cleanup_paths.contains(&path) || self.base_update_paths.contains(&path) {
            return;
        }
        // Reuse an untouched empty conversation instead of piling up tabs.
        if let Some(ix) = self.chats.get(&path).and_then(|list| {
            list.iter().position(|c| {
                let c = c.read(cx);
                c.is_fresh() && !c.has_draft(cx)
            })
        }) {
            self.active_chat.insert(path.clone(), ix);
            self.chat_open = true;
            let chat = self.chats[&path][ix].clone();
            let view = self.agent_view;
            chat.update(cx, |chat, cx| {
                chat.set_provider(provider, window, cx);
                chat.set_view(view, cx);
                if start {
                    chat.start(window, cx);
                } else {
                    chat.focus(window, cx);
                }
            });
            cx.notify();
            return;
        }
        let chat = cx.new(|cx| ChatSession::new(path.clone(), provider, window, cx));
        self.add_chat(path, chat.clone(), window, cx);
        if start {
            chat.update(cx, |chat, cx| chat.start(window, cx));
        }
    }

    pub fn new_chat_action(
        &mut self,
        _: &NewClaudeChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.new_chat(window, cx);
    }

    /// Open an existing agent session in the panel (history + resume), as
    /// the panel's Chat | Terminal switch says.
    fn open_session_chat(&mut self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        self.open_session(session, self.agent_view, window, cx);
    }

    /// Open an existing agent session in the panel as a chat or as the
    /// agent's TUI; one already open is shown as it is.
    fn open_session(
        &mut self,
        session: Session,
        view: crate::settings::AgentView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        if let Some(ix) = self.chats.get(&path).and_then(|list| {
            list.iter().position(|c| {
                let c = c.read(cx);
                c.provider() == session.provider && c.session_id() == Some(session.id.as_str())
            })
        }) {
            self.active_chat.insert(path, ix);
            self.chat_open = true;
            cx.notify();
            return;
        }
        if view == crate::settings::AgentView::Terminal {
            let chat =
                cx.new(|cx| ChatSession::resume_terminal(path.clone(), &session, window, cx));
            self.add_chat(path, chat.clone(), window, cx);
            chat.update(cx, |chat, cx| chat.start_terminal(window, cx));
            return;
        }
        let chat = cx.new(|cx| ChatSession::resume(path.clone(), &session, window, cx));
        self.add_chat(path, chat, window, cx);
    }

    /// `cmd-l`: hides the conversation, so the review panel takes its room
    /// (opening on its tab if it was hidden), or shows it again.
    pub fn toggle_claude(&mut self, _: &ToggleClaude, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_shown() {
            // A folder project's only plugin is Files.
            if !self.has_plugin(self.tab) {
                self.tab = ReviewTab::Files;
            }
            self.chat_open = false;
            let tab = self.tab;
            let opened = self.repository_view_mut().is_some_and(|view| {
                let opened = !view.review_open;
                view.review_open = true;
                view.review_tab = tab;
                opened
            });
            // History opens on the commit tree alone.
            if opened && tab == ReviewTab::History {
                self.close_commit(cx);
            }
            self.reload_history(cx);
        } else {
            self.chat_open = true;
            if let Some(chat) = self.active_chat_entity() {
                chat.update(cx, |chat, cx| chat.focus(window, cx));
            }
        }
        self.queue_persist(cx);
        cx.notify();
    }

    fn active_chat_entity(&self) -> Option<Entity<ChatSession>> {
        let path = self.selected.as_ref()?;
        let list = self.chats.get(path)?;
        let ix = self.active_chat.get(path).copied().unwrap_or(0);
        list.get(ix).or(list.last()).cloned()
    }

    /// The conversation the header names in the worktree at `path`: its
    /// active one, live, else as saved (a hidden conversation is set up only
    /// once it shows).
    fn header_conversation(&self, path: &Path, cx: &App) -> Option<(Provider, SharedString)> {
        if let Some(chats) = self.chats.get(path) {
            let ix = self.active_chat.get(path).copied().unwrap_or(0);
            let chat = chats.get(ix).or(chats.last())?.read(cx);
            return Some((chat.provider(), chat.title().into()));
        }
        // As `ensure_chats` restores them.
        let view = self.repository_view();
        let saved: Vec<_> = view
            .conversations
            .get(path)?
            .iter()
            .filter(|c| native_provider(&c.provider))
            .collect();
        let last = saved.len().checked_sub(1)?;
        let ix = view.active_conversations.get(path).copied().unwrap_or(0);
        let saved = saved.get(ix.min(last))?;
        let title = match saved.display_title() {
            "" => "New conversation",
            title => title,
        };
        Some((Provider::parse(&saved.provider)?, title.to_string().into()))
    }

    /// State of the native conversations in a worktree, if any is active.
    fn live_agent_state(&self, path: &Path, cx: &App) -> Option<AgentState> {
        self.chats
            .get(path)?
            .iter()
            .filter_map(|c| match c.read(cx).status() {
                sg_agents::chat::Status::NeedsPermission | sg_agents::chat::Status::NeedsInput => {
                    Some(AgentState::NeedsAttention)
                }
                sg_agents::chat::Status::Working | sg_agents::chat::Status::Starting => {
                    Some(AgentState::Working)
                }
                _ => None,
            })
            .min()
    }

    /// Estimates apply only to transcripts not owned by the native UI.
    fn external_agent_state(&self, info: &WorktreeInfo, cx: &App) -> Option<AgentState> {
        self.external_agent(info, cx).map(|(state, _)| state)
    }

    /// The most urgent estimated state of sessions running outside SuperGIT,
    /// with the agent behind it.
    fn external_agent(&self, info: &WorktreeInfo, cx: &App) -> Option<(AgentState, Provider)> {
        let ids: std::collections::HashSet<(Provider, String)> = self
            .chats
            .get(info.path())
            .into_iter()
            .flatten()
            .filter_map(|chat| {
                let chat = chat.read(cx);
                Some((chat.provider(), chat.session_id()?.to_string()))
            })
            .chain(
                self.repository_view()
                    .conversations
                    .get(info.path())
                    .into_iter()
                    .flatten()
                    .filter_map(|chat| {
                        Some((Provider::parse(&chat.provider)?, chat.session_id.clone()?))
                    }),
            )
            .collect();
        info.sessions
            .iter()
            .filter(|session| !ids.contains(&(session.provider, session.id.clone())))
            .filter(|session| session.state.is_active())
            .map(|session| (session.state, session.provider))
            .min()
    }

    /// The most urgent attention among a worktree's conversations in a
    /// project (`view` is its saved view), with the agent and local id of the
    /// first conversation that has it.
    fn native_attention_in(
        &self,
        view: &RepositoryView,
        path: &Path,
        cx: &App,
    ) -> Option<(Kind, Provider, String)> {
        let states: Vec<(&crate::attention::Attention, Provider, &str)> =
            if let Some(chats) = self.chats.get(path) {
                chats
                    .iter()
                    .map(|chat| {
                        let chat = chat.read(cx);
                        (chat.attention(), chat.provider(), chat.local_id())
                    })
                    .collect()
            } else {
                view.conversations
                    .get(path)
                    .into_iter()
                    .flatten()
                    .filter_map(|chat| {
                        Some((
                            &chat.attention,
                            Provider::parse(&chat.provider)?,
                            chat.local_id.as_str(),
                        ))
                    })
                    .collect()
            };
        projects::ATTENTION_ORDER.into_iter().find_map(|kind| {
            states.iter().find_map(|(state, provider, id)| {
                (state.kind == kind && (kind.is_live() || state.unread))
                    .then(|| (kind, *provider, (*id).to_string()))
            })
        })
    }

    /// Exact native activity and explicitly labeled external estimates.
    fn agent_state_for(&self, info: &WorktreeInfo, cx: &App) -> Option<AgentState> {
        [
            self.external_agent_state(info, cx),
            self.live_agent_state(info.path(), cx),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.flash("Refreshing…", false, cx);
        self.history.invalidate();
        for review in self.review_views.values_mut() {
            review.history.invalidate();
        }
        self.history_generation += 1;
        self.history_task = None;
        self.issues.invalidate();
        self.browser.invalidate();
        self.start_polling(cx);
    }

    // ---- actions ---------------------------------------------------------

    /// Run a blocking git operation off the main thread, then refresh.
    fn run_git_action(
        &mut self,
        label: String,
        select_after: Option<PathBuf>,
        op: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.action_task.is_some() || self.cleanup_task.is_some() {
            self.flash("Another Git operation is in progress", true, cx);
            return;
        }
        let root = self.repo.as_ref().map(|repo| repo.root.clone());
        self.flash(format!("{label}…"), false, cx);
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { op() }).await;
            this.update(cx, |this, cx| {
                this.action_task = None;
                match result {
                    Ok(()) => {
                        this.flash(format!("{label} — done"), false, cx);
                        if let Some(path) = select_after
                            && this.repo.as_ref().map(|repo| &repo.root) == root.as_ref()
                        {
                            this.select_worktree(path, cx);
                        }
                    }
                    Err(e) => this.flash(format!("{label} failed: {e:#}"), true, cx),
                }
                this.start_polling(cx);
            })
            .ok();
        }));
    }

    fn checkout_pr(&mut self, pr: &PullRequest, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.pr_worktree(pr) {
            self.select_worktree(path, cx);
            return;
        }
        if !sg_github::head_in_same_repository(pr) {
            self.open_fork_pr_worktree(pr, window, cx);
            return;
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let branch = pr.head_branch.clone();
        let path = model::default_worktree_path(&repo, &branch);
        let root = repo.root.clone();
        let target = path.clone();
        self.run_git_action(
            format!("Checking out #{} into a worktree", pr.number),
            Some(path),
            move || {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let local = sg_git::git(
                    &root,
                    [
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("refs/heads/{branch}"),
                    ],
                )
                .is_ok();
                if !local {
                    // Updates origin/<branch>; `worktree add` then creates a tracking branch.
                    sg_git::git(&root, ["fetch", "origin", &branch])?;
                }
                sg_git::add_worktree(&root, &target, None, Some(&branch))
            },
            cx,
        );
    }

    // ---- rendering -------------------------------------------------------

    /// macOS, outside full screen, with the sidebar collapsed: its rail is
    /// too narrow for the window buttons, so they sit beside it, at the
    /// start of the main column's first row.
    fn window_buttons_beside_rail(&self, window: &Window) -> bool {
        FULL_HEIGHT_PANELS
            && !window.is_fullscreen()
            && self.projects_visible()
            && self.persisted.projects.collapsed
    }

    /// macOS: the window buttons sit at the left of the window's first row:
    /// in the sidebar's header, or with the sidebar collapsed in the main
    /// column's, just past the rail. Applied only when the place changes.
    fn sync_window_buttons(&mut self, window: &Window) {
        if !FULL_HEIGHT_PANELS {
            return;
        }
        let home = window_buttons_home();
        let at = if self.window_buttons_beside_rail(window) {
            point(home.x + px(RAIL_WIDTH), home.y)
        } else {
            home
        };
        if self.window_buttons_at != Some(at) {
            self.window_buttons_at = Some(at);
            // gpui has this method on macOS only; `FULL_HEIGHT_PANELS` is a
            // plain `false` elsewhere, so the call must not be compiled there.
            #[cfg(target_os = "macos")]
            window.set_traffic_light_position(at);
        }
    }

    /// The main column's first row where it has no header of its own (no
    /// worktree, the welcome screen) while the window buttons sit there
    /// (`window_buttons_beside_rail`): empty, it keeps their place and moves
    /// the window as a header does.
    fn render_window_buttons_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let row = div()
            .h(px(RAIL_WIDTH))
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().border);
        self.window_drag_area(row, cx)
    }

    /// macOS full-height layout: dragging the row moves the window and a
    /// double click zooms it, as on a title bar (a press on one of its
    /// buttons stays a click: buttons prevent the default).
    fn window_drag_area(&self, row: impl IntoElement, cx: &mut Context<Self>) -> AnyElement {
        if !FULL_HEIGHT_PANELS {
            return row.into_any_element();
        }
        div()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, _| {
                    if window.default_prevented() {
                        return;
                    }
                    if event.click_count == 2 {
                        window.titlebar_double_click();
                    } else {
                        this.window_drag = true;
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| this.window_drag = false),
            )
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, window, _| {
                if std::mem::take(&mut this.window_drag) {
                    window.start_window_move();
                }
            }))
            .child(row)
            .into_any_element()
    }

    /// A title bar across the window: outside macOS (menus, window buttons),
    /// and on macOS only while there is no sidebar to hold the window
    /// buttons. `title`: show the app's name (the sidebar shows it
    /// otherwise). Its actions live in the sidebar's "⋯" menu.
    fn render_title_bar(
        &self,
        title: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let menu_bar = crate::menu_bar(cx);
        TitleBar::new()
            // On macOS as tall as the sidebar's header, which the window
            // buttons are placed for.
            .when(FULL_HEIGHT_PANELS, |bar| bar.h(px(RAIL_WIDTH)))
            // The bar keeps 80px on the left for the window buttons, which a
            // full-screen window does not show: start at the edge there (the
            // bar's own 12px inset remains).
            .when(window.is_fullscreen(), |bar| bar.pl(px(0.)))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .when_some(menu_bar, |el, bar| el.child(div().h_full().child(bar)))
                    .when(title, |el| {
                        el.child(div().font_weight(FontWeight::BOLD).child("SuperGIT"))
                    }),
            )
    }

    fn render_main(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        // macOS, the sidebar collapsed: the window buttons sit at the start
        // of this column's first row.
        let window_buttons = self.window_buttons_beside_rail(window);
        let Some(info) = self.selected_info().cloned() else {
            let folder = self.folder.is_some();
            let body = if let Some(error) = &self.load_error {
                let title = if folder {
                    "Folder unavailable"
                } else {
                    "Worktrees unavailable"
                };
                self.render_data_notice(title, Some(error), false, cx)
            } else {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.muted_foreground)
                    .child(match (self.worktrees.is_empty(), folder) {
                        (true, true) => "Loading…",
                        (true, false) => "Loading worktrees…",
                        (false, _) => "Select a worktree",
                    })
                    .into_any_element()
            };
            if !window_buttons {
                return body;
            }
            // No worktree, no header: an empty row in its place.
            return v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.render_window_buttons_row(cx))
                .child(body)
                .into_any_element();
        };

        let body = self.render_worktree_body(&info, window_buttons, window, cx);
        let rail = self.render_review_rail(&info, window, cx);
        // The rail at the right edge from the column's top, as the collapsed
        // sidebar's at the left: the headers end at it. Elastic: wide
        // content (a long commit message, a diff line) must not push the
        // rail off-screen.
        h_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(div().flex_1().min_w_0().h_full().child(body))
            .child(rail)
            .into_any_element()
    }

    /// Left of the rail: the conversation's column and, right of it, the
    /// review panel's, each a header (what it shows) over a bar (its tools)
    /// over its content. While the conversation is hidden (`cmd-l`) the
    /// panel's column fills the room. The panel keeps its width when the
    /// window resizes; the conversation takes the room left.
    /// `window_buttons`: they sit at the start of the first column's header.
    fn render_worktree_body(
        &mut self,
        info: &WorktreeInfo,
        window_buttons: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (review_max, review_width) = self.pane_widths(window, cx);
        let total = self.body_width(window, cx);
        match (self.chat_shown(), self.review_shown()) {
            (true, true) => {
                let chat =
                    self.render_chat_column(info, window_buttons, total - review_width, window, cx);
                let review = self.render_review_column(info, review_width, false, window, cx);
                h_resizable("review-layout")
                    .with_state(&self.review_layout)
                    .on_resize(cx.listener(|this, state, _, cx| {
                        this.remember_layout(LayoutPanel::Review, state, cx)
                    }))
                    .child(
                        resizable_panel()
                            .size_range(px(CHAT_MIN)..Pixels::MAX)
                            .child(elastic(chat)),
                    )
                    .child(
                        resizable_panel()
                            .size(px(self.repository_view().review_width.min(review_max)))
                            .size_range(px(REVIEW_MIN)..px(review_max))
                            .fixed()
                            .child(elastic(review)),
                    )
                    .into_any_element()
            }
            (false, true) => {
                elastic(self.render_review_column(info, review_width, window_buttons, window, cx))
                    .into_any_element()
            }
            _ => elastic(self.render_chat_column(info, window_buttons, total, window, cx))
                .into_any_element(),
        }
    }

    /// The conversation's column: the worktree's header, the Git bar (none
    /// in a folder project), the conversation. `width`: the column's.
    fn render_chat_column(
        &mut self,
        info: &WorktreeInfo,
        window_buttons: bool,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let git_bar = self
            .repo
            .is_some()
            .then(|| self.render_git_bar(info, width, cx));
        // The conversation first: it sets up the worktree's conversations,
        // whose title the header shows live.
        let chat = self.render_conversation(git_bar, window, cx);
        let theme = cx.theme().clone();
        let header = self
            .render_header(info, window_buttons, &theme, cx)
            .into_any_element();
        v_flex()
            .size_full()
            .min_w_0()
            .child(self.window_drag_area(header, cx))
            .child(div().flex_1().min_h_0().child(chat))
            .into_any_element()
    }

    /// The review panel's column: its header (what it shows, the way back
    /// from an opened item), then the panel, whose first bar holds its
    /// tools. `width`: the column's.
    fn render_review_column(
        &mut self,
        info: &WorktreeInfo,
        width: f32,
        window_buttons: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = self.render_review_panel(info, width, window, cx);
        let header = self.render_review_header(info, window_buttons, cx);
        v_flex()
            .size_full()
            .min_w_0()
            .child(self.window_drag_area(header, cx))
            .child(div().flex_1().min_h_0().child(elastic(panel)))
            .into_any_element()
    }

    /// The review panel's header, beside the worktree's and as tall: the
    /// panel's name, or for an opened pull request or issue Back, the list's
    /// name and the item, and the steps to its neighbours in the list.
    /// `window_buttons`: they sit at its start (macOS, the sidebar collapsed
    /// and the conversation hidden), so it begins past them.
    fn render_review_header(
        &self,
        info: &WorktreeInfo,
        window_buttons: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let drill = match self.tab {
            ReviewTab::PullRequests => self
                .opened_pr(info.path())
                .map(|number| self.pr_drill(info, number, window_buttons, cx)),
            ReviewTab::Issues => self
                .opened_issue(info.path())
                .map(|number| self.issue_drill(info, number, window_buttons, cx)),
            ReviewTab::History | ReviewTab::Changes | ReviewTab::Files => None,
        };
        if let Some(header) = drill {
            return header;
        }
        let theme = cx.theme();
        header_row(theme)
            .px_4()
            .when(window_buttons, |row| {
                row.pl(gpui_kit::px(WINDOW_BUTTONS_INSET))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.tab.title()),
            )
            .into_any_element()
    }

    /// The review panel: what the rail's selected button shows. History is
    /// the commit tree with the commit picked in it beside; Changes, Pull
    /// requests and Issues fill the panel (an opened PR or issue takes its
    /// list's place). `width` is the panel's.
    fn render_review_panel(
        &mut self,
        info: &WorktreeInfo,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        match self.tab {
            ReviewTab::Changes => {
                #[cfg(feature = "screenshot")]
                self.debug_staging_once(cx);
                let switch = self.render_staging_switch(cx).into_any_element();
                let body = if self.git_editor.staging {
                    self.render_index_editor(info, window, cx)
                } else {
                    v_flex()
                        .size_full()
                        .child(self.render_comparison(window, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .child(self.render_changes(info, width, &theme, cx)),
                        )
                        .into_any_element()
                };
                v_flex()
                    .size_full()
                    .child(switch)
                    .child(div().flex_1().min_h_0().child(body))
                    .into_any_element()
            }
            ReviewTab::History => {
                // The tree alone until a commit is picked; then the commit
                // under it, the tree keeping its saved height.
                let tree = self.render_history_tree(width, &theme, cx);
                if self.selected_commit.is_none() {
                    return tree;
                }
                // The commit pane keeps at least 160px.
                let max =
                    (zoom::units(window.viewport_size().height) - RAIL_WIDTH - 200.).max(120.);
                let commit = self.render_commit_pane(width, cx);
                v_resizable("history-layout")
                    .with_state(&self.history_layout)
                    .on_resize(cx.listener(|this, state, _, cx| {
                        this.remember_layout(LayoutPanel::History, state, cx)
                    }))
                    .child(
                        resizable_panel()
                            .size(px(self.repository_view().history_height.min(max)))
                            .size_range(px(120.)..px(max))
                            .fixed()
                            .child(tree),
                    )
                    .child(
                        resizable_panel()
                            .size_range(px(160.)..Pixels::MAX)
                            .child(elastic(commit)),
                    )
                    .into_any_element()
            }
            ReviewTab::PullRequests => {
                self.ensure_pulls(cx);
                self.render_pulls(info, width, cx)
            }
            ReviewTab::Issues => {
                self.ensure_issues(window, cx);
                self.render_issues(info, width, cx)
            }
            ReviewTab::Files => self.render_files(info, width, window, cx),
        }
    }

    /// Shows the review panel on `tab`, opening it if it is hidden.
    fn set_tab(&mut self, tab: ReviewTab, cx: &mut Context<Self>) {
        if !self.has_plugin(tab) {
            return;
        }
        let Some(view) = self.repository_view_mut() else {
            return;
        };
        let shown = view.review_open && view.review_tab == tab;
        view.review_open = true;
        view.review_tab = tab;
        if !shown || self.tab != tab {
            self.tab = tab;
            self.reload_history(cx);
            self.queue_persist(cx);
            cx.notify();
        }
    }

    /// A rail button: shows the review panel on `tab`, or hides it when it
    /// already shows `tab` (the conversation then takes the room again).
    fn toggle_review(&mut self, tab: ReviewTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_plugin(tab) {
            if self.folder.is_some() {
                let what = tab.title().to_lowercase();
                self.flash(format!("A folder without Git has no {what}"), false, cx);
            }
            return;
        }
        let current = self.tab;
        let Some(view) = self.repository_view_mut() else {
            return;
        };
        let hide = view.review_open && current == tab;
        view.review_open = !hide;
        view.review_tab = tab;
        self.tab = tab;
        // History opens on the commit tree alone.
        if !hide && tab == ReviewTab::History {
            self.close_commit(cx);
        }
        if hide && !self.chat_open {
            self.chat_open = true;
            if let Some(chat) = self.active_chat_entity() {
                chat.update(cx, |chat, cx| chat.focus(window, cx));
            }
        }
        self.reload_history(cx);
        self.ensure_files(cx);
        self.queue_persist(cx);
        cx.notify();
    }

    /// Shows or hides History in the review panel (`cmd-shift-h`).
    fn toggle_history(&mut self, _: &ToggleHistory, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_review(ReviewTab::History, window, cx);
    }

    /// The worktree's header: what is on screen, `repo / worktree /` and the
    /// conversation (its agent's mark and title). The branch's state and
    /// actions sit in the Git bar under it. `window_buttons`: they sit at
    /// its start (macOS, the sidebar collapsed), so it begins past them.
    fn render_header(
        &self,
        info: &WorktreeInfo,
        window_buttons: bool,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let path = info.wt.path.clone();
        let conversation = self.header_conversation(&path, cx);
        // The title may be clipped: its tooltip has the whole name and the path.
        let shown_path = SharedString::from(format!("{}\n{}", info.name(), path.display()));
        // "repo / worktree", the repository's part muted; a folder's name.
        let worktree = info.name();
        let (title, highlights) = match &self.repo {
            Some(repo) => {
                let prefix = format!("{} / ", projects::project_name(&repo.root));
                let muted = HighlightStyle {
                    color: Some(theme.muted_foreground),
                    ..Default::default()
                };
                let bold = HighlightStyle {
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                };
                let end = prefix.len() + worktree.len();
                (
                    format!("{prefix}{worktree}"),
                    vec![(0..prefix.len(), muted), (prefix.len()..end, bold)],
                )
            }
            None => {
                let bold = HighlightStyle {
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                };
                (worktree.clone(), vec![(0..worktree.len(), bold)])
            }
        };

        header_row(theme)
            .px_4()
            .when(window_buttons, |row| {
                row.pl(gpui_kit::px(WINDOW_BUTTONS_INSET))
            })
            .gap_4()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        // Selectable like any text (drag, double click,
                        // `cmd-c`); in the window's drag area a press on it
                        // selects instead of moving the window. Clipped, not
                        // ellipsized: an ellipsis turns selection off.
                        div()
                            .id("header-title")
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_base()
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .tooltip(move |window, cx| {
                                Tooltip::new(shown_path.clone()).build(window, cx)
                            })
                            .tooltip_show_delay(crate::TOOLTIP_DELAY)
                            .child(crate::selectable::SelectableLabel::new(
                                "header-title-text",
                                self.header_selection.clone(),
                                title,
                                highlights,
                            )),
                    )
                    .when_some(conversation, |row, (provider, title)| {
                        row.child(
                            div()
                                .flex_none()
                                .px_1p5()
                                .text_base()
                                .text_color(theme.muted_foreground)
                                .child("/"),
                        )
                        .child(
                            crate::icons::agent_icon(provider)
                                .with_size(gpui_kit::component::Size::Small)
                                .flex_none()
                                .mr_1p5(),
                        )
                        .child(
                            // Gives way, down to its ellipsis, before the
                            // names do; the tooltip has it whole.
                            div()
                                .id("header-conversation")
                                .min_w_0()
                                .flex_shrink(1000.)
                                .truncate()
                                .text_base()
                                .tooltip({
                                    let title = title.clone();
                                    move |window, cx| Tooltip::new(title.clone()).build(window, cx)
                                })
                                .tooltip_show_delay(crate::TOOLTIP_DELAY)
                                .child(title),
                        )
                    }),
            )
    }

    /// Inline feedback keeps errors actionable without a modal or a focus change.
    fn render_data_notice(
        &self,
        title: &str,
        detail: Option<&str>,
        retry_commit: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        v_flex()
            .w_full()
            .min_w_0()
            .p_3()
            .gap_2()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.to_string()),
            )
            .when_some(detail.map(str::to_string), |el, detail| {
                el.child(div().text_color(theme.muted_foreground).child(detail))
                    .child(
                        Button::new(if retry_commit {
                            "retry-commit"
                        } else {
                            "retry-git-data"
                        })
                        .label("Retry")
                        .small()
                        .ghost()
                        .tooltip(if retry_commit {
                            "Load this commit's diff again"
                        } else {
                            "Read the repository from Git again"
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if retry_commit {
                                if let Some(sha) = this.selected_commit.clone() {
                                    this.select_commit(sha, cx);
                                }
                            } else {
                                this.start_polling(cx);
                            }
                        })),
                    )
            })
            .into_any_element()
    }

    fn context_snapshot(
        &self,
        explicit_file: Option<&str>,
        scope: ContextScope,
        cx: &App,
    ) -> anyhow::Result<Attachment> {
        let path = self
            .selected
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Select a worktree first"))?;
        // A hidden panel's diff is not what the user is looking at.
        if !self.review_shown() {
            anyhow::bail!("Open Changes, History or a pull request's files first");
        }
        let (state, patch, comparison, anchor) = match self.tab {
            ReviewTab::Changes => (
                &self.changes_diff,
                &self.details.patch,
                self.details
                    .base
                    .as_ref()
                    .map(|base| {
                        format!(
                            "Branch changes vs merge base of {base} ({})",
                            self.details
                                .merge_base
                                .as_deref()
                                .map(|oid| &oid[..oid.len().min(8)])
                                .unwrap_or("unavailable")
                        )
                    })
                    .unwrap_or_else(|| scope_description(self.details.scope).into()),
                self.repository_view()
                    .worktrees
                    .get(&path)
                    .and_then(|view| view.changes_position.as_ref()),
            ),
            ReviewTab::History => (
                &self.commit_diff,
                &self.commit_patch,
                format!(
                    "Commit {}",
                    self.selected_commit.as_deref().unwrap_or("unavailable")
                ),
                self.repository_view()
                    .worktrees
                    .get(&path)
                    .and_then(|view| view.commit_position.as_ref()),
            ),
            ReviewTab::PullRequests => {
                let (state, patch, comparison) = self.pr_diff_context()?;
                (state, patch, comparison, None)
            }
            ReviewTab::Issues | ReviewTab::Files => {
                anyhow::bail!("Open Changes, History or a pull request's files first")
            }
        };
        let patch_text = patch.value().ok_or_else(|| {
            anyhow::anyhow!("Wait for an available diff before attaching context")
        })?;
        let state = state.read(cx);
        let selected = state
            .selected_lines()
            .filter(|range| explicit_file.is_none_or(|file| range.path().as_ref() == file));
        let relative = explicit_file
            .map(str::to_string)
            .or_else(|| selected.as_ref().map(|range| range.path().to_string()))
            .or_else(|| anchor.map(|anchor| anchor.path.clone()))
            .or_else(|| (state.files().len() == 1).then(|| state.files()[0].path().to_string()))
            .ok_or_else(|| anyhow::anyhow!("Select lines or a file in the diff first"))?;
        let file = state
            .files()
            .iter()
            .find(|file| file.path().as_ref() == relative)
            .ok_or_else(|| {
                anyhow::anyhow!("The selected file is no longer in this diff. Select it again.")
            })?;
        let raw = agent_context::file_patch(patch_text, &relative)
            .ok_or_else(|| anyhow::anyhow!("The selected diff snapshot is no longer available"))?;
        let anchor = anchor.filter(|anchor| anchor.path == relative);
        let original = selected
            .as_ref()
            .map(|range| range.side() == DiffSide::Original)
            .or_else(|| anchor.map(|anchor| anchor.original))
            .unwrap_or(file.modified_path().is_none());
        let line = selected
            .as_ref()
            .map(|range| range.start())
            .or_else(|| anchor.map(|anchor| anchor.line))
            .unwrap_or(1);
        let (selection, body) = if matches!(scope, ContextScope::Hunk) {
            (
                format!(
                    "Hunk containing {} line {line}",
                    if original { "original" } else { "modified" }
                ),
                agent_context::hunk_patch(raw, original, line)
                    .ok_or_else(|| anyhow::anyhow!("Select a source line inside the hunk first"))?,
            )
        } else if !matches!(scope, ContextScope::File)
            && explicit_file.is_none()
            && let Some(range) = selected
        {
            (
                format!(
                    "{} {} → {} {}",
                    if range.side() == DiffSide::Original {
                        "Original"
                    } else {
                        "Modified"
                    },
                    range.start(),
                    if range.end_side() == DiffSide::Original {
                        "original"
                    } else {
                        "modified"
                    },
                    range.end()
                ),
                state.selected_text(cx),
            )
        } else {
            ("File diff".into(), raw.to_string())
        };
        Ok(Attachment {
            kind: agent_context::AttachmentKind::Diff,
            worktree: path,
            path: relative,
            comparison: format!(
                "{comparison}{}",
                if patch.error().is_some()
                    || (self.tab == ReviewTab::Changes
                        && (self.load_error.is_some() || self.details.status.error().is_some()))
                {
                    " · stale, last successful snapshot"
                } else {
                    ""
                }
            ),
            selection,
            body,
            truncated: file.is_truncated(),
            unavailable: file.is_binary(),
        }
        .bounded())
    }

    fn attach_context(
        &mut self,
        item: Attachment,
        new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected.as_ref() != Some(&item.worktree) {
            self.flash(
                "This context belongs to another worktree. Switch back before attaching it.",
                true,
                cx,
            );
            return;
        }
        self.ensure_chats(&item.worktree, window, cx);
        if new {
            // The context is typed in at once: no screen to pick on first.
            self.new_chat_with(default_provider(), window, cx);
        }
        if let Some(chat) = self.active_chat_entity() {
            match chat.update(cx, |chat, cx| chat.attach(item, window, cx)) {
                Ok(()) => {
                    self.chat_open = true;
                    self.queue_persist(cx);
                    cx.notify();
                }
                Err(error) => self.flash(error.to_string(), true, cx),
            }
        }
    }

    /// The open issue's text, or the diff selection on screen.
    fn ask_agent(&mut self, _: &AskAgent, window: &mut Window, cx: &mut Context<Self>) {
        if self.review_shown() && self.tab == ReviewTab::Issues {
            self.ask_agent_about_issue(false, window, cx);
            return;
        }
        match self.context_snapshot(None, ContextScope::Auto, cx) {
            Ok(item) => self.attach_context(item, false, window, cx),
            Err(error) => self.flash(error.to_string(), true, cx),
        }
    }

    fn ask_agent_new(
        &mut self,
        _: &AskAgentNewConversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.review_shown() && self.tab == ReviewTab::Issues {
            self.ask_agent_about_issue(true, window, cx);
            return;
        }
        match self.context_snapshot(None, ContextScope::Auto, cx) {
            Ok(item) => self.attach_context(item, true, window, cx),
            Err(error) => self.flash(error.to_string(), true, cx),
        }
    }

    fn context_menu(
        &self,
        mut menu: PopupMenu,
        explicit_file: Option<&str>,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let choices = if explicit_file.is_some() {
            vec![
                (ContextScope::File, "Ask agent about file", false),
                (ContextScope::File, "Ask agent in new conversation", true),
            ]
        } else {
            vec![
                (ContextScope::Auto, "Ask agent", false),
                (ContextScope::Hunk, "Ask agent about hunk", false),
                (ContextScope::File, "Ask agent about file", false),
                (ContextScope::Auto, "Ask agent in new conversation", true),
            ]
        };
        for (scope, label, new) in choices {
            let snapshot = self.context_snapshot(explicit_file, scope, cx);
            let owner = cx.entity().downgrade();
            menu = menu.item(
                PopupMenuItem::new(label)
                    .disabled(snapshot.is_err())
                    .on_click(move |_, window, cx| {
                        if let Ok(item) = &snapshot {
                            let _ = owner.update(cx, |this, cx| {
                                this.attach_context(item.clone(), new, window, cx)
                            });
                        }
                    }),
            );
        }
        menu
    }

    /// Changes beside their file list (Changes, the selected commit or pull
    /// request): the list while it shows, and right of it the diff under its
    /// bar, level with the list's filter (the bar's first button shows or
    /// hides the list). With the list hidden the diff and its bar take the
    /// width. `files` lists them, asked only then; `width` is the area's.
    fn render_review_changes(
        &self,
        list: FileList,
        width: f32,
        cx: &mut Context<Self>,
        files: impl FnOnce(&Self, &mut Context<Self>) -> Vec<FileChange>,
    ) -> AnyElement {
        let diff = v_flex()
            .size_full()
            .min_w_0()
            .child(self.render_diff_toolbar(list, cx))
            .child(self.render_diff_body(list, cx))
            .into_any_element();
        if self.files_open(list) {
            let files = files(self, cx);
            let theme = cx.theme().clone();
            let view = self.repository_view();
            let (id, layout, panel, size) = match list {
                FileList::Changes => (
                    "changes-layout",
                    &self.changes_layout,
                    LayoutPanel::Changes,
                    view.changes_width,
                ),
                FileList::Commit => (
                    "commit-files-layout",
                    &self.commit_files_layout,
                    LayoutPanel::CommitFiles,
                    view.commit_files_width,
                ),
                FileList::Pull => (
                    "pr-files-layout",
                    &self.pulls.files_layout,
                    LayoutPanel::CommitFiles,
                    view.commit_files_width,
                ),
            };
            let list_max = (width - 180.).clamp(140., 600.);
            h_resizable(id)
                .with_state(layout)
                .on_resize(
                    cx.listener(move |this, state, _, cx| this.remember_layout(panel, state, cx)),
                )
                .child(
                    resizable_panel()
                        .size(px(size.min(list_max)))
                        .size_range(px(140.)..px(list_max))
                        .fixed()
                        .child(self.render_file_list(list, &files, &theme, cx)),
                )
                .child(
                    resizable_panel()
                        .size_range(px(180.)..Pixels::MAX)
                        .child(elastic(diff)),
                )
                .into_any_element()
        } else {
            diff
        }
    }

    /// Whether `list`'s files show beside its diff.
    fn files_open(&self, list: FileList) -> bool {
        let view = self.repository_view();
        match list {
            FileList::Changes => view.changes_files_open,
            FileList::Commit => view.commit_files_open,
            FileList::Pull => view.pull_files_open,
        }
    }

    /// Shows or hides `list`'s files beside its diff.
    fn toggle_files(&mut self, list: FileList, cx: &mut Context<Self>) {
        let Some(view) = self.repository_view_mut() else {
            return;
        };
        let open = match list {
            FileList::Changes => &mut view.changes_files_open,
            FileList::Commit => &mut view.commit_files_open,
            FileList::Pull => &mut view.pull_files_open,
        };
        *open = !*open;
        self.queue_persist(cx);
        cx.notify();
    }

    /// The diff itself (difftastic's when it is on), under its bar.
    fn render_diff_body(&self, list: FileList, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        // A PR whose commits are not local keeps the line diff.
        let difftastic =
            self.difftastic_active() && !(list == FileList::Pull && self.pr_difft_unavailable());
        let pin = self.diff_pin(list).clone();
        let (content, pinned) = if difftastic {
            let content = match list {
                FileList::Changes => self.changes_difft.clone().into_any_element(),
                FileList::Commit => self.commit_difft.clone().into_any_element(),
                FileList::Pull => self.pulls.difft.clone().into_any_element(),
            };
            (content, None)
        } else {
            let state = self.diff_state(list);
            // Split wraps long lines so each side keeps half the width, as
            // on GitHub; Unified scrolls sideways instead.
            let diff = Diff::new(state)
                .line_number(true)
                .soft_wrap(self.diff_layout == DiffLayout::Split);
            let files = state.read(cx).files();
            // The file at the top keeps its header in sight: each header
            // says where it is, and a commit's pane also needs to know
            // when the diff shows its top.
            let pinned_file = pin.begin(files);
            let index: HashMap<SharedString, usize> = files
                .iter()
                .enumerate()
                .map(|(ix, file)| (file.path().clone(), ix))
                .collect();
            let chain = (list == FileList::Commit).then(|| self.commit_chain.clone());
            let probes = pin.clone();
            let diff = diff.render_header_prefix(move |file, _, _| {
                let Some(&ix) = index.get(file.path()) else {
                    return div().absolute().into_any_element();
                };
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w_0()
                    .child(crate::sticky::DiffPin::probe(&probes, ix))
                    .children(
                        chain
                            .as_ref()
                            .filter(|_| ix == 0)
                            .map(commit_pane::ScrollChain::header_probe),
                    )
                    .into_any_element()
            });
            let header =
                pinned_file.and_then(|file| self.render_pinned_diff_header(list, file, cx));
            // Inside the diff's frame, over its rows.
            let pinned = div()
                .absolute()
                .top_0()
                .left(gpui_kit::px(1.))
                .right(gpui_kit::px(1.))
                .child(crate::sticky::DiffPin::pinned(&pin, pinned_file, header));
            (
                self.with_review_cards(diff, list, cx).into_any_element(),
                Some(pinned),
            )
        };
        let line_diff = pinned.is_some();
        let keys_pin = pin.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .when(line_diff, |body| {
                body.child(crate::sticky::DiffPin::reset(&pin))
            })
            .child(content)
            .children(pinned)
            .when(list == FileList::Commit, |body| {
                body.child(commit_pane::ScrollChain::diff_top_probe(&self.commit_chain))
            })
            // Keys move the diff (arrows, pages, Home, End, a selection
            // grown): the pinned header waits for a header in sight.
            .when(line_diff, |body| {
                body.capture_key_down(move |event, _, _| {
                    let key = event.keystroke.key.as_str();
                    if matches!(key, "up" | "down" | "pageup" | "pagedown" | "home" | "end") {
                        keys_pin.forget();
                    }
                })
            })
            .context_menu(move |menu, _, cx| {
                let Some(owner) = owner.upgrade() else {
                    return menu;
                };
                owner.update(cx, |this, cx| this.context_menu(menu, None, cx))
            })
            .into_any_element()
    }

    /// The bar over a diff, as tall as the file list's filter bar beside
    /// it: the list's toggle, Unified/Split and the difftastic switch (also
    /// in Settings).
    fn render_diff_toolbar(&self, list: FileList, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let key = list as usize;
        // Icons, like the file list's view toggles beside them: a narrow
        // diff keeps all its controls.
        let layouts = [
            (
                DiffLayout::Unified,
                IconName::Rows2,
                "Unified diff: removed and added lines in one column",
                "diff-unified",
            ),
            (
                DiffLayout::Split,
                IconName::Columns2,
                "Split diff: the old and new versions side by side",
                "diff-split",
            ),
        ]
        .map(|(layout, icon, tooltip, id)| {
            Button::new((id, key))
                .icon(icon)
                .xsmall()
                .ghost()
                .selected(self.diff_layout == layout)
                .tooltip(tooltip)
                .on_click(cx.listener(move |this, _, _, cx| this.set_diff_layout(layout, cx)))
        });
        let available = self.difft_available();
        let tooltip = match &self.difft_version {
            None => "Looking for difftastic…".to_string(),
            Some(None) => "difftastic is not installed: brew install difftastic".to_string(),
            Some(Some(version)) => format!(
                "Structural diff by difftastic {version}: only changed syntax is highlighted, reformatting is ignored"
            ),
        };
        let open = self.files_open(list);
        let files_toggle = Button::new(("diff-files-toggle", key))
            .icon(IconName::PanelLeft)
            .xsmall()
            .ghost()
            .selected(open)
            .tooltip(if open {
                "Hide the file list: the diff takes the width"
            } else {
                match list {
                    FileList::Changes => "Show the changed files beside the diff",
                    FileList::Commit => "Show the commit's files beside its diff",
                    FileList::Pull => "Show the pull request's files beside its diff",
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_files(list, cx)));
        toolbar(theme)
            .w_full()
            .min_w_0()
            .gap_1()
            .child(files_toggle)
            .children(layouts)
            .children(
                (list == FileList::Pull)
                    .then(|| self.line_comment_button(cx))
                    .flatten(),
            )
            .child(div().flex_1())
            .when_some(self.hunk_action_button(list, cx), |toolbar, action| {
                toolbar.child(action)
            })
            .child(
                Button::new(("diff-difftastic", key))
                    .icon(IconName::FileDiff)
                    .xsmall()
                    .ghost()
                    .selected(self.difftastic_active())
                    .disabled(!available)
                    .tooltip(tooltip)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let on = !this.difftastic;
                        this.set_difftastic(on, cx);
                    })),
            )
    }

    fn difft_available(&self) -> bool {
        matches!(self.difft_version, Some(Some(_)))
    }

    fn difftastic_active(&self) -> bool {
        self.difftastic && self.difft_available()
    }

    /// Looks for `difft` once, off the main thread.
    fn detect_difftastic(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let version = cx
                .background_executor()
                .spawn(async { sg_git::difftastic::version() })
                .await;
            this.update(cx, |this, cx| {
                this.difft_version = Some(version);
                this.refresh_difft(FileList::Changes, cx);
                this.refresh_difft(FileList::Commit, cx);
                this.refresh_difft(FileList::Pull, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Compares `list`'s files with difftastic when it is on; a no-op when
    /// the shown result is already for this patch.
    fn refresh_difft(&mut self, list: FileList, cx: &mut Context<Self>) {
        if !self.difftastic_active() {
            return;
        }
        let Some(worktree) = self.selected.clone() else {
            return;
        };
        let (state, view, patch) = match list {
            FileList::Changes => (
                &self.changes_diff,
                self.changes_difft.clone(),
                self.details.patch.value(),
            ),
            FileList::Commit => (
                &self.commit_diff,
                self.commit_difft.clone(),
                self.commit_patch.value(),
            ),
            FileList::Pull => (
                &self.pulls.diff,
                self.pulls.difft.clone(),
                self.pr_difft_parts().map(|(patch, _, _)| patch),
            ),
        };
        let submodules = self.submodules(list).to_vec();
        let files: Vec<_> = state
            .read(cx)
            .files()
            .iter()
            .map(|file| file_request(file, &submodules))
            .collect();
        let sources = match list {
            FileList::Changes if self.details.scope == ChangeScope::Staged => Some((
                sg_git::difftastic::Source::Revision("HEAD".into()),
                sg_git::difftastic::Source::Index,
            )),
            FileList::Changes if self.details.scope == ChangeScope::Unstaged => Some((
                sg_git::difftastic::Source::Index,
                sg_git::difftastic::Source::WorkTree,
            )),
            FileList::Changes => Some((
                match (&self.details.base, &self.details.merge_base) {
                    (Some(_), Some(merge_base)) => {
                        sg_git::difftastic::Source::Revision(merge_base.clone())
                    }
                    _ => sg_git::difftastic::Source::Revision("HEAD".into()),
                },
                sg_git::difftastic::Source::WorkTree,
            )),
            // The first parent, as `git show --first-parent`; a root
            // commit's missing parent reads as empty files.
            FileList::Commit => self.selected_commit.clone().map(|sha| {
                (
                    sg_git::difftastic::Source::Revision(format!("{sha}^")),
                    sg_git::difftastic::Source::Revision(sha),
                )
            }),
            // The PR's merge base and head, when both are local.
            FileList::Pull => self.pr_difft_parts().map(|(_, old, new)| (old, new)),
        };
        let (Some((old, new)), Some(patch), false) = (sources, patch, files.is_empty()) else {
            view.update(cx, |view, cx| view.clear(cx));
            return;
        };
        // The sides too: a PR's merge base can arrive after its patch.
        let revision = {
            use std::hash::{Hash as _, Hasher as _};
            let mut hasher = std::hash::DefaultHasher::new();
            (patch, &old, &new).hash(&mut hasher);
            hasher.finish()
        };
        let request = difft_view::Request {
            worktree,
            old,
            new,
            files,
            submodules,
            revision,
        };
        view.update(cx, |view, cx| view.load(request, cx));
    }

    /// The submodules `list`'s patch changes.
    fn submodules(&self, list: FileList) -> &[SubmoduleChange] {
        match list {
            FileList::Changes => &self.details.submodules,
            FileList::Commit => &self.commit_submodules,
            FileList::Pull => self.pr_submodules(),
        }
    }

    /// Chat or terminal for new conversations. An untouched conversation on
    /// screen switches too, so the choice shows at once.
    fn set_agent_view(&mut self, view: crate::settings::AgentView, cx: &mut Context<Self>) {
        if self.agent_view == view {
            return;
        }
        self.remember_agent_view(view, cx);
        if let Some(chat) = self.active_chat_entity() {
            chat.update(cx, |chat, cx| chat.set_view(view, cx));
        }
    }

    /// The view New and Resume open from now on (`settings.json`).
    fn remember_agent_view(&mut self, view: crate::settings::AgentView, cx: &mut Context<Self>) {
        if self.agent_view == view {
            return;
        }
        self.agent_view = view;
        let mut settings = crate::settings::load();
        settings.agent_view = view;
        crate::settings::save(&settings);
        cx.notify();
    }

    fn set_diff_layout(&mut self, layout: DiffLayout, cx: &mut Context<Self>) {
        self.diff_layout = layout;
        let mut settings = crate::settings::load();
        settings.diff_layout = layout;
        crate::settings::save(&settings);
        let mode = diff_mode(layout);
        let cached = self.review_views.values();
        let states: Vec<_> = [
            self.changes_diff.clone(),
            self.commit_diff.clone(),
            self.pulls.diff.clone(),
        ]
        .into_iter()
        .chain(
            cached
                .clone()
                .flat_map(|view| [view.changes_diff.clone(), view.commit_diff.clone()]),
        )
        .collect();
        let views: Vec<_> = [
            self.changes_difft.clone(),
            self.commit_difft.clone(),
            self.pulls.difft.clone(),
        ]
        .into_iter()
        .chain(cached.flat_map(|view| [view.changes_difft.clone(), view.commit_difft.clone()]))
        .collect();
        for state in states {
            state.update(cx, |state, cx| state.set_mode(mode, cx));
        }
        for view in views {
            view.update(cx, |view, cx| view.set_mode(mode, cx));
        }
        cx.notify();
    }

    fn set_difftastic(&mut self, on: bool, cx: &mut Context<Self>) {
        self.difftastic = on;
        let mut settings = crate::settings::load();
        settings.difftastic = on;
        crate::settings::save(&settings);
        self.refresh_difft(FileList::Changes, cx);
        self.refresh_difft(FileList::Commit, cx);
        self.refresh_difft(FileList::Pull, cx);
        cx.notify();
    }

    fn comparison_base(&self) -> Option<String> {
        let view = self
            .selected
            .as_ref()
            .and_then(|path| self.repository_view().worktrees.get(path))?;
        view.branch_changes.then(|| view.base.clone())
    }

    fn change_scope(&self) -> ChangeScope {
        self.selected
            .as_ref()
            .and_then(|path| self.repository_view().worktrees.get(path))
            .filter(|view| !view.branch_changes)
            .map_or(ChangeScope::All, |view| view.change_scope)
    }

    fn change_comparison(
        &mut self,
        branch: bool,
        base: Option<String>,
        scope: ChangeScope,
        cx: &mut Context<Self>,
    ) {
        let (Some(root), Some(path)) = (
            self.repo.as_ref().map(|repo| repo.root.clone()),
            self.selected.clone(),
        ) else {
            return;
        };
        self.capture_saved_review(cx);
        let suggestion = self
            .selected_info()
            .and_then(|info| self.pr_for_branch(info.wt.branch.as_deref()))
            .map(|pr| pr.base_branch.clone())
            .or_else(|| self.details.suggested_base.clone());
        let view = self
            .persisted
            .repositories
            .entry(root)
            .or_default()
            .worktrees
            .entry(path)
            .or_default();
        view.branch_changes = branch;
        if !branch {
            view.change_scope = scope;
        }
        view.changes_position = None;
        if let Some(base) = base {
            view.base = base;
        } else if view.base.is_empty() {
            view.base = suggestion.unwrap_or_default();
        }
        self.details_generation += 1;
        self.details_task = None;
        self.details.base = self.comparison_base();
        self.details.scope = self.change_scope();
        self.details.patch = LoadState::Loading;
        self.details.files = LoadState::Loading;
        self.details.merge_base = None;
        self.changes_diff
            .update(cx, |diff, cx| diff.set_files(Vec::new(), cx));
        self.changes_difft.update(cx, |view, cx| view.clear(cx));
        self.reload_details(cx);
        self.queue_persist(cx);
        cx.notify();
    }

    fn render_comparison(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(path) = self.selected.clone() else {
            return div().into_any_element();
        };
        let base = self.comparison_base();
        let theme = cx.theme().clone();
        let mut bar = h_flex()
            .flex_wrap()
            .gap_1()
            .px_2()
            .py_1()
            .children(
                [
                    (
                        ChangeScope::All,
                        "compare-uncommitted",
                        "Uncommitted",
                        "Show everything not committed yet: staged, unstaged, untracked",
                    ),
                    (
                        ChangeScope::Staged,
                        "compare-staged",
                        "Staged",
                        "Show only what the next commit will contain",
                    ),
                    (
                        ChangeScope::Unstaged,
                        "compare-unstaged",
                        "Unstaged",
                        "Show only changes not staged yet, untracked files included",
                    ),
                ]
                .map(|(scope, id, label, tooltip)| {
                    Button::new(id)
                        .label(label)
                        .xsmall()
                        .ghost()
                        .selected(base.is_none() && self.change_scope() == scope)
                        .tooltip(tooltip)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.change_comparison(false, None, scope, cx)
                        }))
                }),
            )
            .child(
                Button::new("compare-branch")
                    .label("Branch changes")
                    .xsmall()
                    .ghost()
                    .selected(base.is_some())
                    .tooltip("Show all work since the branch left its base, uncommitted included")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.change_comparison(true, None, ChangeScope::All, cx)
                    })),
            )
            .child(
                Button::new("worktree-stashes")
                    .label("Stashes")
                    .xsmall()
                    .ghost()
                    .disabled(self.git_operation_running())
                    .tooltip(if self.git_operation_running() {
                        "Wait for the running Git operation to finish"
                    } else {
                        "Set this worktree's changes aside, or bring back saved ones"
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.open_stashes(window, cx))),
            );
        if let Some(base) = base {
            if !self.base_inputs.contains_key(&path) {
                let input = cx.new(|cx| {
                    let mut input = InputState::new(window, cx).placeholder("Base branch");
                    input.set_value(base, window, cx);
                    input
                });
                cx.subscribe(&input, |this, input, event, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        let base = input.read(cx).value().trim().to_string();
                        this.change_comparison(true, Some(base), ChangeScope::All, cx);
                    }
                })
                .detach();
                self.base_inputs.insert(path.clone(), input);
            }
            let input = self.base_inputs[&path].clone();
            bar = bar
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Base"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(80.))
                        .child(Input::new(&input).small()),
                )
                .child(
                    Button::new("apply-base")
                        .label("Compare")
                        .xsmall()
                        .ghost()
                        .tooltip("Diff against the merge base with the branch typed here (Return)")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let base = input.read(cx).value().trim().to_string();
                            this.change_comparison(true, Some(base), ChangeScope::All, cx);
                        })),
                );
        }
        bar = bar.child(
            Button::new("check-cherry-pick")
                .label("Cherry-pick status")
                .xsmall()
                .ghost()
                .disabled(self.git_operation_running())
                .tooltip(if self.git_operation_running() {
                    "Wait for the running Git operation to finish"
                } else {
                    "Check this worktree for a cherry-pick in progress"
                })
                .on_click(
                    cx.listener(|this, _, window, cx| this.open_cherry_pick(None, window, cx)),
                ),
        );
        bar = bar.child(
            Button::new("ask-agent-diff")
                .label("Ask agent")
                .xsmall()
                .ghost()
                .tooltip(format!("Attach selected lines or a file ({MOD}-shift-a)"))
                .on_click(cx.listener(|this, _, window, cx| this.ask_agent(&AskAgent, window, cx))),
        );
        if let Some(commit) = self.commit_staged_button(cx) {
            bar = bar.child(commit);
        }
        v_flex().w_full().border_b_1().border_color(theme.border).child(bar)
            .child(div().px_3().pb_1().text_xs().text_color(theme.muted_foreground)
                .child(if let Some(base) = &self.details.base {
                    format!("Working tree vs merge base of {base}{} · includes committed and uncommitted work",
                        self.details.merge_base.as_ref().map(|oid| format!(" ({})", &oid[..oid.len().min(8)])).unwrap_or_default())
                } else { scope_description(self.change_scope()).into() }))
            .into_any_element()
    }

    fn render_changes(
        &self,
        info: &WorktreeInfo,
        width: f32,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let error = self
            .load_error
            .as_deref()
            .or_else(|| info.status.as_ref().err().map(String::as_str))
            .or_else(|| self.details.status.error())
            .or_else(|| self.details.files.error())
            .or_else(|| self.details.patch.error());
        let Some(files) = self.details.files.value() else {
            return if let Some(error) = error {
                self.render_data_notice("Changes unavailable", Some(error), false, cx)
            } else {
                self.render_data_notice("Loading changes…", None, false, cx)
            };
        };
        let notice = error.map(|error| {
            self.render_data_notice(
                "Changes may be out of date — showing the last successful data",
                Some(error),
                false,
                cx,
            )
        });
        let files = files.clone();
        if files.is_empty() {
            return v_flex()
                .size_full()
                .children(notice)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(theme.muted_foreground)
                        .child(if error.is_some() {
                            "Last successful status: no changes"
                        } else {
                            if self.comparison_base().is_some() {
                                "No branch changes against this merge base"
                            } else {
                                match self.change_scope() {
                                    ChangeScope::All => "Working tree clean",
                                    ChangeScope::Staged => "No staged changes",
                                    ChangeScope::Unstaged => "No unstaged changes",
                                }
                            }
                        }),
                )
                .into_any_element();
        }
        let content = self.render_review_changes(FileList::Changes, width, cx, |_, _| files);
        v_flex()
            .size_full()
            .relative()
            .children(notice)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    /// The file list beside a diff: a filter, the flat/tree toggle, and rows
    /// that scroll the diff to their file. Shared by Changes and History.
    fn render_file_list(
        &self,
        list: FileList,
        files: &[FileChange],
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id, filter, collapsed) = match list {
            FileList::Changes => ("change-list", &self.changes_filter, &self.changes_collapsed),
            FileList::Commit => ("commit-files", &self.commit_filter, &self.commit_collapsed),
            FileList::Pull => (
                "pr-files",
                &self.pulls.files_filter,
                &self.pulls.files_collapsed,
            ),
        };
        let filter = filter.clone();
        // Screenshot builds: `SUPERGIT_CHANGES_TREE=1` shows the tree.
        let tree = self.repository_view().changes_tree
            || (cfg!(feature = "screenshot")
                && std::env::var_os("SUPERGIT_CHANGES_TREE").is_some());
        let query = filter.read(cx).value().to_string();
        let submodules = self.submodules(list);
        let submodule = |path: &str| submodules.iter().find(|s| s.path == path);
        let visible: Vec<usize> = (0..files.len())
            .filter(|&ix| file_tree::matches(&files[ix].path, &query))
            .collect();
        let rows: Vec<AnyElement> = if tree {
            // While filtering, every folder holding a match is open.
            let no_collapsed = HashSet::new();
            let collapsed = if query.trim().is_empty() {
                collapsed
            } else {
                &no_collapsed
            };
            file_tree::rows(
                visible.iter().map(|&ix| (ix, files[ix].path.as_str())),
                collapsed,
            )
            .into_iter()
            .enumerate()
            .map(|(row, entry)| match entry {
                // A submodule with changed files inside: a click shows its
                // entry, the chevron folds its files.
                TreeRow::Dir {
                    path,
                    name,
                    depth,
                    collapsed,
                    files: count,
                    entry: Some(ix),
                } => self.file_menu(
                    submodule_dir_row(
                        row,
                        &files[ix],
                        submodule(&files[ix].path),
                        name,
                        depth,
                        (collapsed, count),
                        theme,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_dir(list, path.clone(), cx)
                        }),
                    )
                    .on_click(Self::open_file(list, files[ix].path.clone(), cx))
                    .children(self.staging_buttons(list, &files[ix], cx)),
                    files[ix].path.clone(),
                    list,
                    cx,
                ),
                TreeRow::Dir {
                    path,
                    name,
                    depth,
                    collapsed,
                    files,
                    entry: None,
                } => tree_dir_row(row, name, depth, collapsed, files, theme)
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.toggle_dir(list, path.clone(), cx)),
                    )
                    .into_any_element(),
                TreeRow::File { ix, name, depth } => self.file_menu(
                    change_row(
                        ix,
                        &files[ix],
                        submodule(&files[ix].path),
                        name,
                        tree_indent(depth),
                        theme,
                    )
                    .on_click(Self::open_file(list, files[ix].path.clone(), cx))
                    .children(self.staging_buttons(list, &files[ix], cx)),
                    files[ix].path.clone(),
                    list,
                    cx,
                ),
            })
            .collect()
        } else {
            visible
                .iter()
                .map(|&ix| {
                    let file = &files[ix];
                    self.file_menu(
                        change_row(
                            ix,
                            file,
                            submodule(&file.path),
                            file.path.clone(),
                            px(12.),
                            theme,
                        )
                        .on_click(Self::open_file(list, file.path.clone(), cx))
                        .children(self.staging_buttons(list, file, cx)),
                        file.path.clone(),
                        list,
                        cx,
                    )
                })
                .collect()
        };
        let header = toolbar(theme)
            .gap_1()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&filter).small().cleanable(true).prefix(
                        Icon::new(IconName::Search)
                            .small()
                            .text_color(theme.muted_foreground),
                    ),
                ),
            )
            .children(
                [
                    (false, IconName::List, "Flat list"),
                    (true, IconName::ListTree, "Folder tree"),
                ]
                .map(|(as_tree, icon, tooltip)| {
                    Button::new(SharedString::from(format!(
                        "{id}-{}",
                        if as_tree { "tree" } else { "flat" }
                    )))
                    .icon(icon)
                    .small()
                    .ghost()
                    .selected(tree == as_tree)
                    .toggled(tree == as_tree)
                    .tooltip(tooltip)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_changes_tree(as_tree, cx)))
                }),
            );
        // No line of its own at the right: the resize handle draws it.
        v_flex()
            .size_full()
            .min_w_0()
            .child(header)
            .child(
                v_flex()
                    .id(id)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    // A commit's pane asks where its file list stands.
                    .when(list == FileList::Commit, |el| {
                        el.track_scroll(&self.commit_chain.files)
                    })
                    .when(rows.is_empty(), |el| {
                        el.child(
                            div()
                                .p_3()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child("No files match"),
                        )
                    })
                    .children(rows),
            )
            .into_any_element()
    }

    /// Every branch, or this one with what it forked from muted.
    fn history_scope_buttons(&self, cx: &mut Context<Self>) -> [Button; 2] {
        use model::history::HistoryScope;
        let current = self.repository_view().history_scope;
        [
            (
                HistoryScope::All,
                "history-all",
                IconName::GitGraph,
                "Every branch and tag",
            ),
            (
                HistoryScope::Branch,
                "history-branch",
                IconName::GitCommitVertical,
                "This branch only; commits before its fork point muted",
            ),
        ]
        .map(|(scope, id, icon, tooltip)| {
            Button::new(id)
                .icon(icon)
                .small()
                .ghost()
                .selected(current == scope)
                .toggled(current == scope)
                .tooltip(tooltip)
                .on_click(cx.listener(move |this, _, _, cx| this.set_history_scope(scope, cx)))
        })
    }

    /// The commit tree's width: the split's first panel, within its range.
    /// The commit tree in the History panel (`cmd-shift-h`): the search and scope
    /// bar, then the graph. `width` is the column's.
    fn render_history_tree(
        &self,
        width: f32,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let error = self
            .load_error
            .as_deref()
            .or_else(|| self.history.commits.error());
        let commits = self.history.commits.value();
        let terms = model::history::search_terms(&self.history_search.read(cx).value());
        let searching = !terms.is_empty();
        let matches = commits
            .map(|commits| {
                commits
                    .iter()
                    .filter(|commit| model::history::matches_commit(commit, &terms))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let count = commits
            .filter(|_| searching)
            .map(|commits| format!("{} of {}", matches.len(), commits.len()));
        let scope_buttons = self.history_scope_buttons(cx);
        // No line of its own at the right: the resize handle draws it.
        let bar = toolbar(theme)
            .gap_1()
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.history_search)
                        .small()
                        .cleanable(true)
                        .prefix(
                            Icon::new(IconName::Search)
                                .small()
                                .text_color(theme.muted_foreground),
                        )
                        // In the field: the bar keeps its height.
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
            .children(scope_buttons);
        let column = v_flex().size_full().min_w_0().child(bar);
        let Some(commits) = commits else {
            return column
                .child(div().flex_1().min_h_0().child(if let Some(error) = error {
                    self.render_data_notice("History unavailable", Some(error), false, cx)
                } else {
                    self.render_data_notice("Loading history…", None, false, cx)
                }))
                .into_any_element();
        };
        let notice = error.map(|error| {
            self.render_data_notice(
                "History may be out of date — showing the last successful data",
                Some(error),
                false,
                cx,
            )
        });
        if commits.is_empty() {
            return column
                .children(notice)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(theme.muted_foreground)
                        .child(if error.is_some() {
                            "Last successful history: no commits"
                        } else {
                            "No commits yet"
                        }),
                )
                .into_any_element();
        }
        let (graph, lanes) = if searching {
            (Vec::new(), 0)
        } else {
            graph::layout(
                commits
                    .iter()
                    .map(|c| (c.sha.as_str(), c.parents.as_slice())),
            )
        };
        let lanes = lanes.clamp(1, GRAPH_MAX_LANES);
        let base = self.history_base();
        // Branch and tag badges get at most 40% of the commit list.
        let badge_room = (width * 0.4).max(60.);
        let fork = self.selected_fork();
        let fork_point = fork
            .and_then(|fork| fork.parent.as_ref())
            .map(|parent| parent.merge_base.clone());
        let matching_count = matches.len();
        let mut graph = graph.into_iter();
        let rows = matches.into_iter().enumerate().map(|(ix, c)| {
            let selected = self.selected_commit.as_deref() == Some(c.sha.as_str());
            let sha = c.sha.clone();
            let avatar = self.avatars.get(&c.email.to_ascii_lowercase()).cloned();
            let badges = ref_badges(("commit-refs", ix), &c.refs, base.as_deref(), 3, theme);
            let fork_point = fork_point.as_deref() == Some(c.sha.as_str());
            let muted = self.history.before_fork.contains(&c.sha);
            commit_row(
                ix,
                c,
                graph.next().map(|row| (row, lanes)),
                avatar,
                badges,
                badge_room,
                (fork_point, muted),
                selected,
                theme,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                // A commit picked in the tree shows under it; picked again,
                // it closes. The row stays in view as the tree shrinks.
                if this.selected_commit.as_deref() == Some(sha.as_str()) {
                    this.close_commit(cx);
                } else {
                    this.select_commit(sha.clone(), cx);
                    this.history_scroll.scroll_to_item(ix);
                }
            }))
        });
        column
            .children(notice)
            .child(
                v_flex()
                    .id("commit-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.history_scroll)
                    .when(matching_count == 0, |el| {
                        el.child(
                            div()
                                .p_3()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child("No loaded commits match"),
                        )
                    })
                    .children(rows),
            )
            .when(self.history.has_more, |el| {
                el.child(
                    div()
                        .flex_none()
                        .p_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            Button::new("load-older-commits")
                                .small()
                                .outline()
                                .label("Load older commits")
                                .tooltip("Read the next page of history")
                                .disabled(self.history_task.is_some())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.load_history(this.history.next_limit(), cx);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .into_any_element()
    }

    /// The selected worktree's fork data, once it is loaded for it.
    fn selected_fork(&self) -> Option<&sg_git::Fork> {
        self.history.fork.as_ref()
    }

    /// The branch new work forks from (`origin/main`), for ordering badges.
    fn history_base(&self) -> Option<String> {
        self.selected_fork()
            .map(|fork| fork.base.clone())
            .or_else(|| self.details.suggested_base.clone())
    }

    /// Above a commit's files and diff: its message, author, date, sha
    /// (copyable), parents (clickable), refs and change totals.
    fn render_commit_card(&self, details: &CommitDetails, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let commit = &details.commit;
        let (files, additions, deletions) = {
            let diff = self.commit_diff.read(cx);
            let files = diff.files();
            (
                files.len(),
                files.iter().map(DiffFile::additions).sum::<usize>(),
                files.iter().map(DiffFile::deletions).sum::<usize>(),
            )
        };
        let sha = commit.sha.clone();
        let checkout = sha.clone();
        let cherry_pick = sha.clone();
        let parents = commit.parents.iter().enumerate().map(|(ix, parent)| {
            let parent = parent.clone();
            Button::new(("commit-parent", ix))
                .label(parent[..parent.len().min(8)].to_string())
                .xsmall()
                .ghost()
                .tooltip("Show this parent commit")
                .on_click(cx.listener(move |this, _, _, cx| this.select_commit(parent.clone(), cx)))
        });
        let refs = ref_badges(
            ("commit-card-refs", 0),
            &commit.refs,
            self.history_base().as_deref(),
            usize::MAX,
            &theme,
        );
        v_flex()
            .flex_none()
            .px_4()
            .py_3()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(commit.subject.clone()),
                    )
                    .child(
                        Button::new("close-commit")
                            .icon(IconName::Close)
                            .xsmall()
                            .ghost()
                            .tooltip("Close the commit: the tree takes the panel again")
                            .on_click(cx.listener(|this, _, _, cx| this.close_commit(cx))),
                    ),
            )
            .when(!details.body.is_empty(), |el| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(reflow(&details.body)),
                )
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .text_xs()
                    .text_color(muted)
                    .when_some(commit.agent, |el, agent| {
                        let provider = crate::icons::commit_provider(agent);
                        el.child(
                            h_flex()
                                .gap_1()
                                .child(crate::icons::agent_icon(provider).xsmall())
                                .child(format!("with {}", provider.label())),
                        )
                    })
                    .child(
                        div()
                            .text_color(theme.foreground)
                            .font_weight(FontWeight::MEDIUM)
                            .child(commit.author.clone()),
                    )
                    .child(commit.email.clone())
                    .child({
                        let ago = relative_time(commit.time);
                        let ago = if ago == "now" {
                            ago
                        } else {
                            format!("{ago} ago")
                        };
                        format!("{} · {ago}", details.date)
                    })
                    .when(details.committer != commit.author, |el| {
                        el.child(format!("committed by {}", details.committer))
                    }),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .text_color(muted)
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.foreground)
                            .child(commit.short_sha().to_string()),
                    )
                    .child(
                        Button::new("copy-commit-sha")
                            .label("Copy SHA")
                            .xsmall()
                            .ghost()
                            .tooltip(format!("Copy {sha}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(sha.clone()));
                                this.flash("Copied commit SHA", false, cx);
                            })),
                    )
                    .child(
                        Button::new("worktree-from-commit")
                            .label("New worktree")
                            .xsmall()
                            .ghost()
                            .tooltip("Create a branch and worktree at this commit")
                            .disabled(self.git_operation_running())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_commit_worktree(&checkout, window, cx)
                            })),
                    )
                    .when(!commit.parents.is_empty(), |el| {
                        el.child(div().pl_2().child(if commit.parents.len() > 1 {
                            "merge of"
                        } else {
                            "parent"
                        }))
                        .children(parents)
                    })
                    .children(refs)
                    .when(!commit.is_merge(), |el| {
                        el.child(
                            Button::new("cherry-pick-history")
                                .label("Cherry-pick")
                                .xsmall()
                                .ghost()
                                .tooltip("Apply this commit to the selected worktree’s branch")
                                .disabled(self.git_operation_running())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_cherry_pick(Some(cherry_pick.clone()), window, cx);
                                })),
                        )
                    })
                    .children(self.squash_button(cx))
                    .child(div().flex_1())
                    .child(format!("{files} file{}", if files == 1 { "" } else { "s" }))
                    .child(
                        div()
                            .text_color(theme.success)
                            .child(format!("+{additions}")),
                    )
                    .child(
                        div()
                            .text_color(theme.danger)
                            .child(format!("−{deletions}")),
                    ),
            )
            .into_any_element()
    }

    fn ensure_chats(&mut self, path: &PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // Every worktree gets a ready-to-type conversation; the agent process
        // only starts with the first message.
        if !self.chats.contains_key(path) {
            let saved = self.repository_view().clone();
            let conversations = saved.conversations.get(path).cloned().unwrap_or_default();
            let mut restored = Vec::new();
            for conversation in conversations
                .iter()
                .filter(|c| native_provider(&c.provider))
            {
                let chat =
                    cx.new(|cx| ChatSession::restore(path.clone(), conversation, window, cx));
                self.watch_chat(path.clone(), &chat, cx);
                restored.push(chat);
            }
            if !restored.is_empty() {
                self.active_chat.insert(
                    path.clone(),
                    saved
                        .active_conversations
                        .get(path)
                        .copied()
                        .unwrap_or(0)
                        .min(restored.len() - 1),
                );
                self.chats.insert(path.clone(), restored);
            }
        }
        if self.chats.get(path).is_none_or(Vec::is_empty) {
            let provider = default_provider();
            let chat = cx.new(|cx| ChatSession::new(path.clone(), provider, window, cx));
            self.watch_chat(path.clone(), &chat, cx);
            self.chats.insert(path.clone(), vec![chat]);
            self.active_chat.insert(path.clone(), 0);
        }
        let busy = self.base_update_paths.contains(path);
        for chat in self.chats.get(path).into_iter().flatten() {
            if busy {
                chat.update(cx, |chat, cx| chat.set_git_busy(true, cx));
            }
        }
    }

    /// The rail at the right edge, from the column's top (the window's on
    /// macOS), drawn as the collapsed sidebar's at the left: one square per
    /// plugin (History, Changes, Pull requests, Issues, Files; Files alone
    /// in a folder without Git), a line under each; the first one's meets
    /// the headers' beside it. A click
    /// shows that panel right of the conversation, or hides it when it is
    /// the one shown. The shown one sits on a background; hovered, a square
    /// shows its name at once to its left. Every square is as wide as the
    /// rail, easy to hit. The radio's square sits at its foot
    /// (`app/radio.rs`).
    fn render_review_rail(
        &self,
        info: &WorktreeInfo,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use gpui_kit::component::Size;
        let theme = cx.theme().clone();
        let open = self.review_shown();
        let changes = if self.comparison_base().is_some() {
            self.details.files.value().map(Vec::len)
        } else {
            info.status.as_ref().ok().map(|status| status.files.len())
        };
        let open_prs = self
            .prs
            .iter()
            .filter(|p| matches!(p.state, PrState::Open | PrState::Draft))
            .count();
        // Commits since the branch forked from main; none on main itself.
        let history = match &self.history.fork {
            Some(fork) => format!("History · {} since the fork", fork.commits),
            None => "History".to_string(),
        };
        let items = [
            (
                ReviewTab::History,
                "rail-history",
                IconName::GitGraph,
                format!("{history} ({MOD}-shift-h)"),
            ),
            (
                ReviewTab::Changes,
                "rail-changes",
                IconName::Diff,
                match changes {
                    Some(count) => format!("Changes · {count}"),
                    None => "Changes".to_string(),
                },
            ),
            (
                ReviewTab::PullRequests,
                "rail-pulls",
                IconName::GitPullRequest,
                format!("Pull requests · {open_prs} open"),
            ),
            (
                ReviewTab::Issues,
                "rail-issues",
                IconName::CircleDot,
                match self.issues.open_count() {
                    Some(open) => format!("Issues · {open} open"),
                    None => "Issues".to_string(),
                },
            ),
            (
                ReviewTab::Files,
                "rail-files",
                IconName::Files,
                format!("Files ({MOD}-shift-e)"),
            ),
        ];
        // A folder without Git: the Files plugin alone.
        let squares: Vec<_> = items
            .into_iter()
            .filter(|(tab, ..)| self.has_plugin(*tab))
            .map(|(tab, id, icon, label)| {
                let shown = open && self.tab == tab;
                let square = rail_square(id, theme.sidebar_border)
                    .when(shown, |el| el.bg(theme.sidebar_accent))
                    .hover(|el| {
                        el.bg(if shown {
                            theme.sidebar_accent
                        } else {
                            theme.list_hover
                        })
                    })
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.toggle_review(tab, window, cx)),
                    )
                    .child(
                        Icon::new(icon)
                            .with_size(Size::Medium)
                            .text_color(if shown {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            }),
                    );
                rail_label(
                    SharedString::from(format!("{id}-label")),
                    label.into(),
                    square,
                    LabelSide::Left,
                    &theme,
                )
            })
            .collect();
        v_flex()
            .id("review-rail")
            .w(px(RAIL_WIDTH))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_l_1()
            .border_color(theme.sidebar_border)
            .children(squares)
            // Not a view of the worktree: at the foot, as the collapsed
            // sidebar's limits.
            .child(div().flex_1())
            .child(self.render_radio_square(&theme, window, cx))
            .into_any_element()
    }

    /// The conversation on screen under the worktree's header (the one
    /// picked in the sidebar's tree, else the worktree's last), with
    /// `git_bar` over it (none in a folder project); the header names it. The tree's context menu
    /// renames and closes it.
    fn render_conversation(
        &mut self,
        git_bar: Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = self.selected.clone().unwrap_or_default();
        self.ensure_chats(&path, window, cx);
        let chats = self.chats.get(&path).cloned().unwrap_or_default();
        let active = self
            .active_chat
            .get(&path)
            .copied()
            .unwrap_or(0)
            .min(chats.len().saturating_sub(1));
        if window.is_window_active()
            && !self.cleanup_results_open
            && self.switcher.is_none()
            && self.cleanup_preview.is_none()
            && self.rebase_dialog.is_none()
            && let Some(chat) = chats.get(active)
            && chat.read(cx).follows_tail(cx)
        {
            chat.update(cx, |chat, cx| chat.mark_seen(cx));
        }
        v_flex()
            .size_full()
            .min_w_0()
            .children(git_bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .children(chats.get(active).cloned()),
            )
            .into_any_element()
    }

    /// Everything between the title bar and the status bar: the sidebar
    /// (projects and their worktrees), then the active project's review and
    /// agents.
    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let project = self.render_project(window, cx);
        if !self.projects_visible() {
            return project;
        }
        if self.persisted.projects.collapsed {
            return h_flex()
                .flex_1()
                .min_h_0()
                .child(self.render_sidebar_rail(window, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .child(elastic(project)),
                )
                .into_any_element();
        }
        // What the active project needs at its narrowest (a worktree's rail
        // included).
        let rest = if !self.project_open() {
            480.
        } else if self.selected.is_none() {
            REVIEW_MIN
        } else {
            let chat = if self.chat_shown() { CHAT_MIN } else { 0. };
            let review = if self.review_shown() { REVIEW_MIN } else { 0. };
            chat + review + RAIL_WIDTH
        };
        let max =
            (zoom::units(window.viewport_size().width) - rest).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        div()
            .flex_1()
            .min_h_0()
            .child(
                h_resizable("sidebar-layout")
                    .with_state(&self.sidebar_layout)
                    .on_resize(
                        cx.listener(|this, state, _, cx| this.remember_sidebar_width(state, cx)),
                    )
                    .child(
                        resizable_panel()
                            .size(px(self.persisted.projects.sidebar_width.min(max)))
                            .size_range(px(SIDEBAR_MIN)..px(max))
                            .fixed()
                            .child(self.render_sidebar(window, cx)),
                    )
                    .child(
                        resizable_panel()
                            .size_range(px(rest)..Pixels::MAX)
                            .child(elastic(project)),
                    ),
            )
            .into_any_element()
    }

    /// The active project's worktree (its header, conversation, review panel
    /// and rail, the terminal panel, the status bar), or the welcome screen.
    fn render_project(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // The status bar spans the worktree's column; the sidebar and its
        // splitter reach the window's bottom edge.
        if !self.project_open() {
            let row = self
                .window_buttons_beside_rail(window)
                .then(|| self.render_window_buttons_row(cx));
            return v_flex()
                .size_full()
                .min_w_0()
                .children(row)
                .child(self.render_welcome(cx))
                .child(self.render_status_bar(cx))
                .into_any_element();
        }
        let main = self.render_main(window, cx);
        // The terminal panel opens under the worktree, above the status bar.
        let main = self.with_terminal(main, window, cx);
        v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(div().flex_1().min_h_0().w_full().child(elastic(main)))
            .child(self.render_status_bar(cx))
            .into_any_element()
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let rows = self.recent.iter().enumerate().map(|(ix, root)| {
            let path = root.clone();
            let name = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            v_flex()
                .id(("recent", ix))
                .px_3()
                .py_2()
                .rounded_md()
                .cursor_pointer()
                .hover(|el| el.bg(theme.list_hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_path(path.clone(), cx);
                }))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(root.display().to_string()),
                )
        });
        div().flex_1().min_h_0().flex().justify_center().child(
            v_flex()
                .id("welcome")
                .w(px(520.))
                .pt(px(96.))
                .gap_4()
                .overflow_y_scroll()
                .child(
                    div()
                        .text_2xl()
                        .font_weight(FontWeight::BOLD)
                        .child("SuperGIT"),
                )
                .child(div().text_color(theme.muted_foreground).child(
                    "Worktrees, Claude and Codex sessions, commits and pull requests in one place.",
                ))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("welcome-open")
                                .label("Open Folder")
                                .primary()
                                .tooltip(format!(
                                    "Choose a Git repository, or any folder to work in with agents ({MOD}-o)"
                                ))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_repository(&OpenRepository, window, cx)
                                })),
                        )
                        .child(
                            Button::new("welcome-clone")
                                .label("Clone Repository")
                                .outline()
                                .tooltip("Download a repository from a URL into a new folder")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_clone_form(window, cx)
                                })),
                        ),
                )
                .when(!self.recent.is_empty(), |el| {
                    el.child(
                        div()
                            .pt_4()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("RECENT"),
                    )
                    .children(rows)
                }),
        )
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let update = self.update_button(cx);
        let terminal = self.project_open().then(|| self.terminal_button(cx));
        let theme = cx.theme();
        h_flex()
            .h(px(26.))
            .px_3()
            .gap_3()
            .text_xs()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.status_bar)
            .text_color(theme.muted_foreground)
            // The terminal at the left edge, under the panel it opens; the
            // right side is for messages.
            .children(terminal)
            .child(div().flex_1())
            .when(!self.cleanup_results.is_empty(), |bar| {
                bar.child(
                    Button::new("cleanup-details")
                        .label("Deletion details")
                        .xsmall()
                        .ghost()
                        .tooltip("Show what the last worktree deletion did, and what it kept")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cleanup_results_open = true;
                            this.cleanup_handle.focus(window, cx);
                            cx.notify();
                        })),
                )
            })
            .when_some(self.message.clone(), |el, (msg, is_error)| {
                el.child(
                    div()
                        .truncate()
                        .text_color(if is_error {
                            theme.danger
                        } else {
                            theme.muted_foreground
                        })
                        .child(msg),
                )
            })
            .children(update)
    }
}

impl Render for SuperGitApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_window_buttons(window);
        let theme = cx.theme().clone();
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .relative()
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::open_repository))
            .on_action(cx.listener(Self::close_repository))
            .on_action(cx.listener(Self::toggle_claude))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::toggle_terminal))
            .on_action(cx.listener(Self::toggle_history))
            .on_action(cx.listener(Self::toggle_files_panel))
            .on_action(cx.listener(Self::copy_table_selection))
            .on_action(cx.listener(Self::toggle_blame))
            .on_action(cx.listener(Self::toggle_file_versions))
            .on_action(cx.listener(Self::older_file_version))
            .on_action(cx.listener(Self::newer_file_version))
            .on_action(cx.listener(Self::toggle_radio))
            .on_action(cx.listener(Self::radio_play_pause))
            .on_action(cx.listener(Self::radio_next))
            .on_action(cx.listener(Self::radio_previous))
            .on_action(cx.listener(Self::review_back))
            .on_action(cx.listener(Self::new_chat_action))
            .on_action(cx.listener(Self::update_creation_base))
            .on_action(cx.listener(Self::open_switcher))
            .on_action(cx.listener(Self::ask_agent))
            .on_action(cx.listener(Self::ask_agent_new))
            .on_action(cx.listener(Self::toggle_keep_worktree))
            .on_action(cx.listener(Self::clean_up_worktree))
            .on_action(cx.listener(Self::check_for_updates))
            .child(crate::selectable::release_ends_selection())
            // With the sidebar shown on macOS, its first row is the title bar.
            .when(!FULL_HEIGHT_PANELS || !self.projects_visible(), |el| {
                el.child(self.render_title_bar(!self.projects_visible(), window, cx))
            })
            .child(self.render_body(window, cx))
            .when(self.cherry_pick.is_some(), |el| {
                el.child(self.render_cherry_pick(cx))
            })
            .when(self.switcher.is_some(), |el| {
                el.child(self.render_switcher(cx))
            })
            .when(self.stash_dialog.is_some(), |el| {
                el.child(self.render_stashes(cx))
            })
            .when(self.clone_repository.is_some(), |el| {
                el.child(self.render_clone_form(cx))
            })
            .when(self.cleanup_preview.is_some(), |el| {
                el.child(self.render_cleanup_preview(cx))
            })
            .when(self.line_comment_open(), |el| {
                el.child(self.render_line_comment(cx))
            })
            .when(self.rebase_dialog.is_some(), |el| {
                el.child(self.render_rebase_dialog(cx))
            })
            .when(self.sync_dialog.is_some(), |el| {
                el.child(self.render_sync_dialog(cx))
            })
            .when(self.pulls.dialog_open(), |el| {
                el.child(self.render_pr_dialog(cx))
            })
            .when(self.worktree_dialog.is_some(), |el| {
                el.child(self.render_worktree_dialog(cx))
            })
            .when(self.cleanup_results_open, |el| {
                el.child(self.render_cleanup_results(cx))
            })
            .when(self.staged_commit.is_some(), |el| {
                el.child(self.render_staged_commit(cx))
            })
    }
}

/// What a Unified / Split button does (diff toolbars and Settings).
fn layout_tooltip(layout: DiffLayout) -> &'static str {
    match layout {
        DiffLayout::Unified => "Show removed and added lines in one column",
        DiffLayout::Split => "Show the old and new versions side by side",
    }
}

fn scope_description(scope: ChangeScope) -> &'static str {
    match scope {
        ChangeScope::All => "Working tree vs HEAD · staged, unstaged and untracked changes",
        ChangeScope::Staged => "Index vs HEAD · contents prepared for commit",
        ChangeScope::Unstaged => "Working tree vs index · unstaged and untracked changes",
    }
}

/// The content of a panel that should give way: it takes the panel's size
/// and clips what does not fit (long diff lines scroll inside), so wide
/// content never widens the panel and pushes the chat or sidebar away. A
/// column, so the content is exactly as wide as the panel and `flex_1` /
/// `h_full` children fill its height.
/// An empty diff in the user's layout.
fn new_diff_state(layout: DiffLayout, cx: &mut App) -> Entity<DiffState> {
    cx.new(|cx| DiffState::new(Vec::<DiffFile>::new(), cx).with_mode(diff_mode(layout)))
}

fn diff_mode(layout: DiffLayout) -> DiffMode {
    match layout {
        DiffLayout::Unified => DiffMode::Unified,
        DiffLayout::Split => DiffMode::Split,
    }
}

/// A file of a parsed patch, as difftastic should compare it.
fn file_request(
    file: &DiffFile,
    submodules: &[SubmoduleChange],
) -> sg_git::difftastic::FileRequest {
    let old_path = match (file.original_path(), file.modified_path()) {
        (Some(old), Some(new)) if old != new => Some(old.to_string()),
        _ => None,
    };
    sg_git::difftastic::FileRequest {
        path: file.path().to_string(),
        old_path,
        added: file.status() == DiffFileStatus::Added,
        deleted: file.status() == DiffFileStatus::Deleted,
        submodule: submodules.iter().any(|s| s.path == file.path().as_ref()),
    }
}

fn elastic(content: impl IntoElement) -> Div {
    v_flex()
        .size_full()
        .min_w_0()
        .min_h_0()
        .overflow_hidden()
        .child(content)
}

/// `SUPERGIT_TAB=history|changes|prs|issues|radio|files` opens the review
/// panel on that tab at startup.
fn initial_tab() -> Option<ReviewTab> {
    std::env::var("SUPERGIT_TAB")
        .ok()
        .filter(|name| !name.is_empty())
        .map(|name| ReviewTab::from_name(&name))
}

// ---- row builders (pure presentation) -------------------------------------

fn attention_color(kind: Kind, theme: &gpui_kit::component::Theme) -> Hsla {
    match kind {
        Kind::Approval | Kind::Question => theme.warning,
        Kind::Failed => theme.danger,
        Kind::Completed => theme.success,
        Kind::Running => theme.blue,
        Kind::Idle => theme.muted_foreground,
    }
}

/// Saved conversations of a provider this build drives natively (an empty
/// provider is Claude: state written before providers existed).
pub(crate) fn native_provider(provider: &str) -> bool {
    Provider::parse(provider).is_some()
}

/// The agent new conversations start with: the one picked last.
pub(crate) fn default_provider() -> Provider {
    Provider::parse(&crate::settings::load().agent).unwrap_or_default()
}

/// Width of a collapsed side panel (the sidebar) and of the right rail.
const RAIL_WIDTH: f32 = 48.;

/// The conversation's narrowest, beside the review panel.
const CHAT_MIN: f32 = 320.;

/// The review panel's narrowest: beside the conversation, or alone.
const REVIEW_MIN: f32 = 360.;

/// Height of the bars above the review's columns (commit search, file
/// filter, diff options): a small field with 8px around it, and the line
/// under it. Side by side, their lines meet.
const TOOLBAR_HEIGHT: f32 = 41.;

/// A column's header (the worktree's, the review panel's): as tall as the
/// rails are wide, so the lines under the headers side by side and under
/// the rails' first squares meet.
fn header_row(theme: &gpui_kit::component::Theme) -> Div {
    h_flex()
        .h(px(RAIL_WIDTH))
        .flex_none()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
}

/// A bar above one of the review's columns, as tall as the others.
fn toolbar(theme: &gpui_kit::component::Theme) -> Div {
    h_flex()
        .flex_none()
        .h(px(TOOLBAR_HEIGHT))
        .px_2()
        .border_b_1()
        .border_color(theme.border)
}
/// A rail's square: as tall as the rail is wide, a line under it, the
/// whole square hovering (the caller picks the colors).
fn rail_square(id: impl Into<ElementId>, border: Hsla) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .h(px(RAIL_WIDTH))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .border_b_1()
        .border_color(border)
        .cursor_pointer()
}

/// A button shaped like a rail's square, for headers and the rail's own
/// controls; callers add the lines and what it does.
fn square_button(id: impl Into<ElementId>, icon: IconName) -> Button {
    Button::new(id)
        .icon(icon)
        .ghost()
        .rounded_none()
        .size(px(RAIL_WIDTH))
        .flex_none()
}

/// The window buttons' place (macOS): centred in the header row, which
/// grows with the zoom while the buttons (AppKit's) keep their size.
pub(crate) fn window_buttons_home() -> Point<Pixels> {
    const BUTTON: f32 = 14.;
    point(
        gpui_kit::px(12.),
        (px(RAIL_WIDTH) - gpui_kit::px(BUTTON)) / 2.,
    )
}

/// Where a rail's labels open: away from the window's edge it hugs.
#[derive(Clone, Copy)]
enum LabelSide {
    /// The right rail, at the window's right edge.
    Left,
    /// The collapsed sidebar, at the left edge.
    Right,
    /// The collapsed sidebar's expand square while the window buttons sit
    /// beside it (macOS): to the right too, past them.
    RightPastWindowButtons,
}

/// A rail's item with its label: shown at once on hover, beside the item
/// (away from the window's edge) and centered on it — a tooltip waits and
/// sits at the mouse.
fn rail_label(
    id: impl Into<ElementId>,
    text: SharedString,
    item: impl IntoElement,
    side: LabelSide,
    theme: &gpui_kit::component::Theme,
) -> gpui_kit::base::HoverCard {
    let (bg, fg, border) = (theme.popover, theme.popover_foreground, theme.border);
    gpui_kit::base::HoverCard::new(id)
        .anchor(match side {
            LabelSide::Left => Anchor::RightCenter,
            LabelSide::Right | LabelSide::RightPastWindowButtons => Anchor::LeftCenter,
        })
        .open_delay(Duration::ZERO)
        .close_delay(Duration::ZERO)
        .w_full()
        .trigger(item)
        .content(move |_, _, _| {
            // The padding keeps the label clear of the rail.
            div()
                .id("label")
                .map(|label| match side {
                    LabelSide::Left => label.pr_1p5(),
                    LabelSide::Right => label.pl_1p5(),
                    LabelSide::RightPastWindowButtons => {
                        label.pl(gpui_kit::px(WINDOW_BUTTONS_INSET))
                    }
                })
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .bg(bg)
                        .text_color(fg)
                        .shadow_md()
                        .text_sm()
                        .whitespace_nowrap()
                        .child(text),
                )
        })
}

/// macOS: the side panels reach the window's top edge and the window
/// buttons sit in the sidebar. Elsewhere a title bar keeps the menus and
/// window buttons above everything.
const FULL_HEIGHT_PANELS: bool = cfg!(target_os = "macos");
/// The room kept at the left of a panel's first row for the window buttons
/// (macOS), which sit at `window_buttons_home`: as much as gpui-component's
/// title bar keeps for them.
const WINDOW_BUTTONS_INSET: f32 = 80.;
/// The expanded sidebar's width range. At its narrowest the header still
/// holds its three squares beside the window buttons.
const SIDEBAR_MIN: f32 = WINDOW_BUTTONS_INSET + 3. * RAIL_WIDTH;
const SIDEBAR_MAX: f32 = 520.;

/// Two letters for a worktree in the collapsed list: the first letters of
/// the first two words (`claude-auto-mode` → `CA`), else the name's first
/// two letters (`main` → `Ma`).
fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(['-', '_', '/', '.', ' '])
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = String::new();
    if words.len() >= 2 {
        for word in &words[..2] {
            out.extend(word.chars().next().into_iter().flat_map(char::to_uppercase));
        }
    } else {
        let mut chars = name.chars();
        out.extend(chars.next().into_iter().flat_map(char::to_uppercase));
        out.extend(chars.next());
    }
    out
}

/// The saved view of a project that has none yet.
fn empty_view() -> &'static RepositoryView {
    static EMPTY: std::sync::OnceLock<RepositoryView> = std::sync::OnceLock::new();
    EMPTY.get_or_init(RepositoryView::default)
}

fn file_state_color(state: FileState, theme: &gpui_kit::component::Theme) -> Hsla {
    match state {
        FileState::Added | FileState::Untracked => theme.success,
        FileState::Deleted => theme.danger,
        FileState::Conflicted => theme.red,
        FileState::Renamed | FileState::Copied => theme.blue,
        FileState::Modified | FileState::TypeChanged => theme.warning,
    }
}

fn pr_color(state: PrState, theme: &gpui_kit::component::Theme) -> Hsla {
    match state {
        PrState::Open => theme.success,
        PrState::Draft => theme.muted_foreground,
        PrState::Merged => theme.magenta,
        PrState::Closed => theme.danger,
    }
}

fn pr_badge(pr: &PullRequest, theme: &gpui_kit::component::Theme) -> impl IntoElement {
    // Its checks: failed, still running, all passed. Running ones are muted:
    // yellow is the agents' "needs you".
    let checks = if pr.checks.failed > 0 {
        Some((IconName::Close, theme.danger))
    } else if pr.checks.pending > 0 {
        Some((IconName::Clock, theme.muted_foreground))
    } else if pr.checks.total() > 0 {
        Some((IconName::Check, theme.success))
    } else {
        None
    };
    h_flex()
        .flex_none()
        .gap_1()
        .text_xs()
        .text_color(pr_color(pr.state, theme))
        .child(format!("#{}", pr.number))
        .when_some(checks, |el, (icon, color)| {
            el.child(Icon::new(icon).xsmall().text_color(color))
        })
}

fn time_ago(t: SystemTime) -> String {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| relative_time(d.as_secs() as i64))
        .unwrap_or_default()
}

/// Commit messages are hard-wrapped at ~72 columns; rejoin each paragraph
/// so it wraps to the pane instead. Blank lines, list items (`- `, `* `,
/// `1. `) and trailers (`Key: value`) keep their own lines.
fn reflow(body: &str) -> String {
    fn list_item(line: &str) -> bool {
        let line = line.trim_start();
        ["- ", "* ", "• "].iter().any(|p| line.starts_with(p))
            || line.split_once(['.', ')']).is_some_and(|(n, rest)| {
                !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) && rest.starts_with(' ')
            })
    }
    fn trailer(line: &str) -> bool {
        line.split_once(": ").is_some_and(|(key, _)| {
            !key.is_empty()
                && key.len() <= 30
                && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
    }
    let mut out = String::new();
    let mut joinable = false;
    for line in body.lines().map(str::trim_end) {
        if joinable && !line.is_empty() && !list_item(line) && !trailer(line) {
            out.push(' ');
            out.push_str(line.trim_start());
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
        }
        joinable = !line.is_empty() && !trailer(line);
    }
    out
}

/// A file of a commit's diff as a list row: committed, so never "staged".
fn commit_file(file: &DiffFile) -> FileChange {
    let state = match file.status() {
        DiffFileStatus::Added => FileState::Added,
        DiffFileStatus::Deleted => FileState::Deleted,
        DiffFileStatus::Renamed => FileState::Renamed,
        DiffFileStatus::Copied => FileState::Copied,
        DiffFileStatus::Conflicted => FileState::Conflicted,
        _ => FileState::Modified,
    };
    FileChange {
        path: file.path().to_string(),
        orig_path: file
            .original_path()
            .filter(|orig| *orig != file.path())
            .map(|orig| orig.to_string()),
        staged: None,
        unstaged: Some(state),
        submodule: None,
    }
}

/// Indentation of a file-list tree row at `depth`.
fn tree_indent(depth: usize) -> Pixels {
    px(12. + depth as f32 * 14.)
}

/// A changed file in the Changes tab's list, labelled `label` (the path, or
/// the file name inside the tree). A submodule shows its icon and what
/// changed in it.
fn change_row(
    ix: usize,
    file: &FileChange,
    submodule: Option<&SubmoduleChange>,
    label: String,
    indent: Pixels,
    theme: &gpui_kit::component::Theme,
) -> Stateful<Div> {
    let state = file.state();
    let is_submodule = submodule.is_some() || file.submodule.is_some();
    h_flex()
        .id(("change", ix))
        .pl(indent)
        .pr_3()
        .py_1()
        .gap_2()
        .text_sm()
        .cursor_pointer()
        .hover(|el| el.bg(theme.list_hover))
        .child(
            div()
                .w(px(14.))
                .flex_none()
                .font_family(theme.mono_font_family.clone())
                .text_color(file_state_color(state, theme))
                .child(state.letter()),
        )
        .when(is_submodule, |el| {
            el.child(
                Icon::new(IconName::FolderGit2)
                    .small()
                    .text_color(theme.muted_foreground),
            )
        })
        .child(submodule_label(label, submodule, theme))
        .when(file.staged.is_some(), |el| {
            el.child(div().text_xs().text_color(theme.success).child("staged"))
        })
}

/// A file-list label; a submodule's has what changed in it underneath.
fn submodule_label(
    label: String,
    submodule: Option<&SubmoduleChange>,
    theme: &gpui_kit::component::Theme,
) -> Div {
    let summary = submodule
        .map(crate::submodules::summary)
        .filter(|summary| !summary.is_empty());
    v_flex()
        .flex_1()
        .min_w_0()
        .child(div().truncate().child(label))
        .when_some(summary, |el, summary| {
            el.child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(summary),
            )
        })
}

/// A submodule in the tree whose changed files are listed inside it: a
/// folder row (`toggle` on its chevron) that is also the submodule's entry.
#[expect(
    clippy::too_many_arguments,
    reason = "one row builder, mirroring change_row and tree_dir_row"
)]
fn submodule_dir_row(
    row: usize,
    file: &FileChange,
    submodule: Option<&SubmoduleChange>,
    name: String,
    depth: usize,
    (collapsed, files): (bool, usize),
    theme: &gpui_kit::component::Theme,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let muted = theme.muted_foreground;
    let state = file.state();
    h_flex()
        .id(("change-dir", row))
        .pl(tree_indent(depth))
        .pr_3()
        .py_1()
        .gap_2()
        .text_sm()
        .cursor_pointer()
        .hover(|el| el.bg(theme.list_hover))
        .child(
            div()
                .id(("change-dir-toggle", row))
                .w(px(14.))
                .flex_none()
                .on_click(toggle)
                .child(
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
            Icon::new(IconName::FolderGit2)
                .small()
                .text_color(file_state_color(state, theme)),
        )
        .child(submodule_label(name, submodule, theme))
        .when(collapsed, |el| {
            el.child(div().text_xs().text_color(muted).child(files.to_string()))
        })
        .when(file.staged.is_some(), |el| {
            el.child(div().text_xs().text_color(theme.success).child("staged"))
        })
}

/// A folder in the Changes tab's tree; collapsed ones show how many changed
/// files they hold.
fn tree_dir_row(
    row: usize,
    name: String,
    depth: usize,
    collapsed: bool,
    files: usize,
    theme: &gpui_kit::component::Theme,
) -> Stateful<Div> {
    let muted = theme.muted_foreground;
    h_flex()
        .id(("change-dir", row))
        .pl(tree_indent(depth))
        .pr_3()
        .py_1()
        .gap_2()
        .text_sm()
        .cursor_pointer()
        .hover(|el| el.bg(theme.list_hover))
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
        .child(div().min_w_0().truncate().child(name))
        .when(collapsed, |el| {
            el.child(div().text_xs().text_color(muted).child(files.to_string()))
        })
}

/// Commit rows have one height so the graph's lines meet across rows.
const COMMIT_ROW_HEIGHT: f32 = 28.;
const GRAPH_LANE_WIDTH: f32 = 12.;
/// Lanes beyond this are not drawn; HEAD's history rarely needs them.
const GRAPH_MAX_LANES: usize = 10;

/// The branch graph cell of a commit row: lines through and out of the
/// commit, and its dot (hollow for a merge).
fn commit_graph(
    row: graph::GraphRow,
    lanes: usize,
    merge: bool,
    theme: &gpui_kit::component::Theme,
) -> impl IntoElement {
    let palette = [
        theme.blue,
        theme.magenta,
        theme.green,
        theme.yellow,
        theme.red,
    ];
    let background = theme.background;
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let x = |lane: usize| {
                bounds.left() + px(GRAPH_LANE_WIDTH * lane as f32 + GRAPH_LANE_WIDTH / 2.)
            };
            let (top, mid, bottom) = (bounds.top(), bounds.center().y, bounds.bottom());
            for edge in &row.edges {
                if edge.from >= lanes || edge.to >= lanes {
                    continue;
                }
                let (start, end) = match edge.kind {
                    graph::EdgeKind::Pass => {
                        (point(x(edge.from), top), point(x(edge.from), bottom))
                    }
                    graph::EdgeKind::In => (point(x(edge.from), top), point(x(edge.to), mid)),
                    graph::EdgeKind::Out => (point(x(edge.from), mid), point(x(edge.to), bottom)),
                };
                let mut path = PathBuilder::stroke(px(1.5));
                path.move_to(start);
                if start.x == end.x {
                    path.line_to(end);
                } else {
                    let half = (start.y + end.y) / 2.;
                    path.cubic_bezier_to(end, point(start.x, half), point(end.x, half));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, palette[edge.color % palette.len()]);
                }
            }
            if row.lane < lanes {
                let color = palette[row.color % palette.len()];
                let radius = px(4.);
                let center = point(x(row.lane), mid);
                window.paint_quad(quad(
                    Bounds::new(
                        point(center.x - radius, center.y - radius),
                        size(radius * 2., radius * 2.),
                    ),
                    radius,
                    if merge { background } else { color },
                    px(1.5),
                    color,
                    BorderStyle::Solid,
                ));
            }
        },
    )
    .flex_none()
    .w(px(GRAPH_LANE_WIDTH * lanes as f32))
    .h_full()
}

/// The commit author's GitHub avatar, or their initials on a color picked
/// from the email when GitHub does not know them; name and email on hover.
fn author_avatar(
    ix: usize,
    c: &Commit,
    avatar: Option<PathBuf>,
    theme: &gpui_kit::component::Theme,
) -> Stateful<Div> {
    let tooltip = format!("{} <{}>", c.author, c.email);
    let palette = [
        theme.blue,
        theme.magenta,
        theme.green,
        theme.yellow,
        theme.red,
    ];
    let hash = c
        .email
        .to_ascii_lowercase()
        .bytes()
        .fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
    div()
        .id(("commit-author", ix))
        .flex_none()
        .size(px(18.))
        .rounded_full()
        .overflow_hidden()
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .tooltip_show_delay(crate::TOOLTIP_DELAY)
        .map(|el| match avatar {
            Some(path) => el.child(img(path).size_full().rounded_full()),
            None => el
                .flex()
                .items_center()
                .justify_center()
                .bg(palette[hash % palette.len()])
                .text_color(white())
                .text_size(px(8.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(initials(&c.author)),
        })
}

/// A commit's branches and tags as badges: the checked-out branch first,
/// then the base, tags, local and remote branches. A local branch and its
/// remote copy on the same commit share one badge (`main · origin`). Past
/// `max` badges the rest collapse into `+N`, listed on hover.
fn ref_badges(
    id: (&'static str, usize),
    refs: &[RefLabel],
    base: Option<&str>,
    max: usize,
    theme: &gpui_kit::component::Theme,
) -> Vec<AnyElement> {
    let base_name = base.map(|base| base.split_once('/').map_or(base, |(_, b)| b));
    let mut merged = vec![false; refs.len()];
    let mut groups: Vec<(&RefLabel, Vec<&str>)> = Vec::new();
    for (ix, label) in refs.iter().enumerate() {
        if merged[ix] {
            continue;
        }
        let mut remotes = Vec::new();
        if label.kind == RefKind::Branch {
            for (other, remote) in refs.iter().enumerate() {
                if !merged[other]
                    && remote.kind == RefKind::Remote
                    && remote.branch_name() == label.name
                {
                    merged[other] = true;
                    remotes.push(remote.name.split_once('/').map_or("", |(r, _)| r));
                }
            }
        }
        groups.push((label, remotes));
    }
    // A remote copy listed before its local branch was merged afterwards.
    groups.retain(|(label, _)| {
        label.kind != RefKind::Remote
            || !refs
                .iter()
                .any(|l| l.kind == RefKind::Branch && l.name == label.branch_name())
    });
    let rank = |label: &RefLabel| match label {
        l if l.current => 0,
        l if Some(l.branch_name()) == base_name && l.kind != RefKind::Tag => 1,
        l if l.kind == RefKind::Tag => 2,
        l if l.kind == RefKind::Branch => 3,
        _ => 4,
    };
    groups.sort_by_key(|(label, _)| rank(label));
    let overflow: Vec<String> = groups
        .iter()
        .skip(max)
        .map(|(label, _)| label.name.clone())
        .collect();
    let mut badges: Vec<AnyElement> = groups
        .into_iter()
        .take(max)
        .enumerate()
        .map(|(ix, (label, remotes))| {
            // Badges clip where the row runs out: the tooltip has the name.
            let full: SharedString = if remotes.is_empty() {
                label.name.clone().into()
            } else {
                format!("{} · {}", label.name, remotes.join(", ")).into()
            };
            let badge = h_flex()
                .id(SharedString::from(format!("{}-{}-{ix}", id.0, id.1)))
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                .tooltip_show_delay(crate::TOOLTIP_DELAY)
                .flex_none()
                .gap_0p5()
                .px_1()
                .rounded_sm()
                .text_xs()
                .border_1();
            let badge = match label.kind {
                _ if label.current => badge
                    .bg(theme.primary)
                    .border_color(theme.primary)
                    .text_color(theme.primary_foreground)
                    .child(format!("➜ {}", label.name)),
                RefKind::Tag => badge
                    .bg(theme.yellow.opacity(0.15))
                    .border_color(theme.yellow.opacity(0.5))
                    .text_color(theme.foreground)
                    .child(Icon::new(IconName::Tag).xsmall())
                    .child(label.name.clone()),
                RefKind::Remote => badge
                    .border_color(theme.border)
                    .text_color(theme.muted_foreground)
                    .child(label.name.clone()),
                RefKind::Branch | RefKind::Head => badge
                    .bg(theme.blue.opacity(0.12))
                    .border_color(theme.blue.opacity(0.5))
                    .text_color(theme.foreground)
                    .child(label.name.clone()),
            };
            badge
                .when(!remotes.is_empty(), |el| {
                    el.child(
                        div()
                            .opacity(0.7)
                            .child(format!("· {}", remotes.join(", "))),
                    )
                })
                .into_any_element()
        })
        .collect();
    if !overflow.is_empty() {
        let tooltip = overflow.join("\n");
        badges.push(
            div()
                .id(id)
                .flex_none()
                .px_1()
                .text_xs()
                .text_color(theme.muted_foreground)
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .tooltip_show_delay(crate::TOOLTIP_DELAY)
                .child(format!("+{}", overflow.len()))
                .into_any_element(),
        );
    }
    badges
}

#[expect(
    clippy::too_many_arguments,
    reason = "a History row draws one commit from independent view state"
)]
fn commit_row(
    ix: usize,
    c: &Commit,
    graph: Option<(graph::GraphRow, usize)>,
    avatar: Option<PathBuf>,
    badges: Vec<AnyElement>,
    badge_room: f32,
    // The fork point; a commit before it, which this branch did not make.
    (fork_point, muted): (bool, bool),
    selected: bool,
    theme: &gpui_kit::component::Theme,
) -> Stateful<Div> {
    // The row draws the selection and the hover; its content fades when
    // muted, selected or not.
    let content = h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .gap_2()
        .when(muted, |el| el.opacity(0.45))
        .when_some(graph, |el, (graph, lanes)| {
            el.child(commit_graph(graph, lanes, c.is_merge(), theme))
        })
        .child(author_avatar(ix, c, avatar, theme))
        .when_some(c.agent, |el, agent| {
            el.child(
                div()
                    .flex_none()
                    .child(crate::icons::agent_icon(crate::icons::commit_provider(agent)).xsmall()),
            )
        })
        // Badges take up to `badge_room` and clip at the right; the subject
        // truncates in the rest.
        .child(div().flex_1().min_w_0().truncate().child(c.subject.clone()))
        .child(
            h_flex()
                .flex_none()
                .max_w(px(badge_room))
                .overflow_hidden()
                .gap_1()
                .when(fork_point, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .px_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.warning)
                            .text_xs()
                            .text_color(theme.warning)
                            .child("fork point"),
                    )
                })
                .children(badges),
        )
        .child(
            div()
                .flex_none()
                .w(px(32.))
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(relative_time(c.time)),
        );
    h_flex()
        .id(("commit", ix))
        .h(px(COMMIT_ROW_HEIGHT))
        .pl_2()
        .pr_3()
        .text_sm()
        .cursor_pointer()
        .when(selected, |el| el.bg(theme.list_active))
        .hover(|el| el.bg(theme.list_hover))
        .child(content)
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob import brings its own `test` attribute.
    use super::{DiffFile, FileState, commit_file, initials, reflow};

    #[test]
    fn rail_initials() {
        assert_eq!(initials("main"), "Ma");
        assert_eq!(initials("FaceLifting"), "Fa");
        assert_eq!(initials("Claude-Auto-mode"), "CA");
        assert_eq!(initials("feat/keyboard-switcher"), "FK");
        assert_eq!(initials("x"), "X");
        assert_eq!(initials(""), "");
    }

    #[test]
    fn commit_bodies_reflow_paragraphs_but_keep_lists_and_trailers() {
        let body = "\
Selecting a commit now lays out like the
Changes tab: commits | files | diff.

- The file list is the same component
  as in Changes.
- Built from the parsed diff.
1. First step
Note: a trailer-like line

Co-Authored-By: Claude <noreply@anthropic.com>
Signed-off-by: Someone <a@b.c>";
        assert_eq!(
            reflow(body),
            "\
Selecting a commit now lays out like the Changes tab: commits | files | diff.

- The file list is the same component as in Changes.
- Built from the parsed diff.
1. First step
Note: a trailer-like line

Co-Authored-By: Claude <noreply@anthropic.com>
Signed-off-by: Someone <a@b.c>"
        );
        assert_eq!(reflow(""), "");
    }

    #[test]
    fn commit_files_carry_their_change_kind() {
        let patch = "\
diff --git a/new.rs b/new.rs
new file mode 100644
--- /dev/null
+++ b/new.rs
@@ -0,0 +1 @@
+fn main() {}
diff --git a/gone.rs b/gone.rs
deleted file mode 100644
--- a/gone.rs
+++ /dev/null
@@ -1 +0,0 @@
-fn old() {}
diff --git a/src/old_name.rs b/src/new_name.rs
similarity index 100%
rename from src/old_name.rs
rename to src/new_name.rs
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn a() {}
+pub fn b() {}
";
        let files: Vec<_> = DiffFile::parse(patch)
            .unwrap()
            .iter()
            .map(commit_file)
            .collect();
        let summary: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.state(), f.orig_path.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("new.rs", FileState::Added, None),
                ("gone.rs", FileState::Deleted, None),
                (
                    "src/new_name.rs",
                    FileState::Renamed,
                    Some("src/old_name.rs")
                ),
                ("src/lib.rs", FileState::Modified, None),
            ]
        );
        // Committed files are never shown as "staged".
        assert!(files.iter().all(|f| f.staged.is_none()));
    }
}
