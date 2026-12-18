//! Restorable UI metadata. Transcripts remain owned by their agent provider.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

mod groups;
pub use groups::{Member, TreeGroup};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct WindowRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowRect {
    pub fn clamped(self, display: Self) -> Self {
        let width = finite(self.width, 1440.).clamp(1100_f32.min(display.width), display.width);
        let height = finite(self.height, 900.).clamp(600_f32.min(display.height), display.height);
        Self {
            x: finite(self.x, display.x).clamp(display.x, display.x + display.width - width),
            y: finite(self.y, display.y).clamp(display.y, display.y + display.height - height),
            width,
            height,
        }
    }
}

fn finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReviewPosition {
    pub path: String,
    pub line: usize,
    pub original: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeView {
    pub kept: bool,
    pub branch_changes: bool,
    pub change_scope: sg_git::ChangeScope,
    pub base: String,
    pub commit: Option<String>,
    pub changes_position: Option<ReviewPosition>,
    pub commit_position: Option<ReviewPosition>,
    /// Pull requests linked to this worktree by hand, beyond those whose
    /// head is its branch.
    pub linked_prs: Vec<u64>,
    /// Pull requests unlinked by hand even though their head is its branch.
    pub unlinked_prs: Vec<u64>,
    /// Issues linked to this worktree by hand (or by creating it from
    /// one), beyond the one its branch names (`issue/42-…`).
    pub linked_issues: Vec<u64>,
    /// Issues unlinked by hand even though its branch names them.
    pub unlinked_issues: Vec<u64>,
    /// The Files panel: the file shown under its tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_file: Option<String>,
    /// The Files panel: the folders open in its tree (their paths).
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub browser_dirs: std::collections::BTreeSet<String>,
    /// The sidebar hides its conversations under its row (its chevron).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub conversations_folded: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedConversation {
    pub attachments: Vec<crate::agent_context::Attachment>,
    pub attention: crate::attention::Attention,
    pub local_id: String,
    pub provider: String,
    pub session_id: Option<String>,
    pub transcript: Option<PathBuf>,
    pub cwd: PathBuf,
    pub title: String,
    pub draft: String,
    /// Codex's approval + sandbox policy (`sg_codex::Policy`); empty for
    /// Claude, whose mode the CLI reports itself.
    pub policy: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_collaboration_mode: Option<String>,
    /// Shown as the agent's TUI in the embedded terminal, not as a chat.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
    /// A fork not started yet: the session it copies (its history shows
    /// until the fork's agent names a session of its own).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_from: Option<String>,
    /// The name the user gave it (Rename), shown instead of `title`, which
    /// follows the agent's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl SavedConversation {
    /// What it is called: the user's name for it, else the agent's title.
    pub fn display_title(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.title)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct RepositoryView {
    pub auto_cleanup: bool,
    pub protected_branches: Vec<String>,
    pub base_branch: Option<String>,
    pub pending_branch_cleanup: Vec<PendingBranchCleanup>,
    pub completed_collapsed: bool,
    pub recent_targets: Vec<String>,
    pub selected: Option<PathBuf>,
    pub worktrees: BTreeMap<PathBuf, WorktreeView>,
    pub conversations: BTreeMap<PathBuf, Vec<SavedConversation>>,
    pub active_conversations: BTreeMap<PathBuf, usize>,
    /// The review panel's width beside the conversation (it fills the room
    /// while the conversation is hidden).
    pub review_width: f32,
    pub changes_width: f32,
    /// The commit tree's height above a commit's details (History).
    pub history_height: f32,
    /// The file tree's width beside the file it shows (Files).
    pub files_width: f32,
    /// The file tree shows beside the file (Files); hidden, the file takes
    /// the width.
    pub files_tree_open: bool,
    /// File list beside a commit's diff in the History tab.
    pub commit_files_width: f32,
    pub chat_open: bool,
    /// The terminal panel under the review (`cmd-j`).
    pub terminal_height: f32,
    /// File lists (Changes, and a commit's files in History) show a folder
    /// tree instead of flat paths.
    pub changes_tree: bool,
    /// A commit's file list shows beside its diff (History); hidden, the
    /// diff takes the width.
    pub commit_files_open: bool,
    /// The Changes tab's file list shows beside its diff.
    pub changes_files_open: bool,
    /// A pull request's file list shows beside its diff (its Files tab).
    pub pull_files_open: bool,
    /// What the History tab lists: every branch, or this one.
    pub history_scope: crate::model::history::HistoryScope,
    /// The review panel shows right of the conversation (the right rail's
    /// buttons, `cmd-shift-h` for History).
    pub review_open: bool,
    /// What the review panel shows, or shows again when it opens.
    #[serde(deserialize_with = "review_tab_or_history")]
    pub review_tab: ReviewTab,
    /// The sidebar's groups of this project's worktrees and conversations,
    /// in the tree's order (`groups.rs`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<TreeGroup>,
}

/// A panel this version does not know (an older or newer one's) reads as
/// History: one unknown value must not cost the whole saved workspace.
fn review_tab_or_history<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<ReviewTab, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(ReviewTab::deserialize(value).unwrap_or_default())
}

/// What the review panel shows: one per button of the right rail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewTab {
    /// The commit tree, and the commit picked in it.
    #[default]
    History,
    /// The worktree's uncommitted changes (or the branch's, against a base).
    Changes,
    PullRequests,
    Issues,
    /// The worktree's files as a tree, and the file picked in it.
    Files,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingBranchCleanup {
    pub deletion: sg_git::BranchDeletion,
    pub error: String,
}

impl Default for RepositoryView {
    fn default() -> Self {
        Self {
            auto_cleanup: false,
            protected_branches: vec!["main".into(), "master".into()],
            base_branch: None,
            pending_branch_cleanup: Vec::new(),
            completed_collapsed: true,
            recent_targets: Vec::new(),
            selected: None,
            worktrees: BTreeMap::new(),
            conversations: BTreeMap::new(),
            active_conversations: BTreeMap::new(),
            review_width: 600.,
            changes_width: 300.,
            history_height: 280.,
            files_width: 240.,
            files_tree_open: true,
            commit_files_width: 240.,
            chat_open: true,
            terminal_height: 280.,
            changes_tree: false,
            commit_files_open: false,
            changes_files_open: true,
            pull_files_open: true,
            history_scope: Default::default(),
            review_open: false,
            review_tab: ReviewTab::History,
            groups: Vec::new(),
        }
    }
}

impl RepositoryView {
    pub fn sanitize(&mut self) {
        self.review_width = finite(self.review_width, 600.).clamp(360., 1600.);
        self.changes_width = finite(self.changes_width, 300.).clamp(140., 600.);
        self.history_height = finite(self.history_height, 280.).clamp(120., 2000.);
        self.files_width = finite(self.files_width, 240.).clamp(140., 600.);
        self.commit_files_width = finite(self.commit_files_width, 240.).clamp(140., 600.);
        self.terminal_height = finite(self.terminal_height, 280.).clamp(100., 2000.);
        self.sanitize_groups();
    }

    /// No agent outlives the app: once read back, none of the saved
    /// conversations (Claude's or Codex's) still works or waits for an
    /// approval or an answer. Unread results stay unread.
    pub fn forget_live_states(&mut self) {
        for conversation in self.conversations.values_mut().flatten() {
            conversation.attention = conversation.attention.clone().restored();
        }
    }
}

/// The sidebar: a tree of the repositories open in the window (projects)
/// and their worktrees.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Projects {
    /// Repository roots, in the order the user added them.
    pub roots: Vec<PathBuf>,
    /// Collapsed, the sidebar is a narrow rail of initials.
    pub collapsed: bool,
    /// The sidebar's width, window-wide (not per project).
    pub sidebar_width: f32,
    /// Projects folded in the tree: their worktrees are hidden.
    pub folded: Vec<PathBuf>,
    /// Projects that are plain folders, not Git repositories, as last
    /// opened or read: the tree draws them so before they load.
    pub folders: Vec<PathBuf>,
}

impl Default for Projects {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            collapsed: false,
            sidebar_width: 340.,
            folded: Vec::new(),
            folders: Vec::new(),
        }
    }
}

impl Projects {
    pub fn sanitize(&mut self) {
        self.sidebar_width = finite(self.sidebar_width, 340.).clamp(220., 520.);
        let mut seen = std::collections::HashSet::new();
        self.roots.retain(|root| seen.insert(root.clone()));
        let roots = &self.roots;
        for list in [&mut self.folded, &mut self.folders] {
            let mut seen = std::collections::HashSet::new();
            list.retain(|root| roots.contains(root) && seen.insert(root.clone()));
        }
    }

    pub fn is_folded(&self, root: &Path) -> bool {
        self.folded.iter().any(|known| known == root)
    }

    pub fn set_folded(&mut self, root: &Path, folded: bool) {
        self.folded.retain(|known| known != root);
        if folded {
            self.folded.push(root.to_path_buf());
        }
    }

    pub fn is_folder(&self, root: &Path) -> bool {
        self.folders.iter().any(|known| known == root)
    }

    pub fn set_folder(&mut self, root: &Path, folder: bool) {
        self.folders.retain(|known| known != root);
        if folder {
            self.folders.push(root.to_path_buf());
        }
    }

    /// Append `root` unless it is already listed.
    pub fn add(&mut self, root: &Path) {
        if !self.roots.iter().any(|known| known == root) {
            self.roots.push(root.to_path_buf());
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub window: Option<WindowRect>,
    pub projects: Projects,
    pub repositories: BTreeMap<PathBuf, RepositoryView>,
}

fn file() -> Option<PathBuf> {
    Some(crate::settings::support_dir()?.join("workspace.json"))
}

pub fn load() -> Store {
    file()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Store>(&bytes).ok())
        .map(|mut store| {
            store.projects.sanitize();
            for view in store.repositories.values_mut() {
                view.sanitize();
                if !keep_live_states() {
                    view.forget_live_states();
                }
            }
            store
        })
        .unwrap_or_default()
}

/// `SUPERGIT_DEBUG_ATTENTION=keep` (screenshot builds): saved conversations
/// keep the states they were saved in, live ones too, so that the sidebar
/// shows every state from a written `workspace.json`.
#[cfg(feature = "screenshot")]
fn keep_live_states() -> bool {
    std::env::var("SUPERGIT_DEBUG_ATTENTION").is_ok_and(|value| value == "keep")
}

#[cfg(not(feature = "screenshot"))]
fn keep_live_states() -> bool {
    false
}

/// Merge only the current repository, so other windows keep their own state.
pub fn save_repository(root: &Path, view: &RepositoryView) {
    let Some(path) = file() else { return };
    let mut store = load();
    store.repositories.insert(root.to_path_buf(), view.clone());
    save_store(&path, &store);
}

/// Merge the given repositories (the current one and those with live
/// conversations in the background), the sidebar's projects and the window.
pub fn save(views: &[(&Path, &RepositoryView)], projects: &Projects, window: Option<WindowRect>) {
    let Some(path) = file() else { return };
    let mut store = load();
    for (root, view) in views {
        store
            .repositories
            .insert(root.to_path_buf(), (*view).clone());
    }
    store.projects = projects.clone();
    if window.is_some() {
        store.window = window;
    }
    save_store(&path, &store);
}

fn save_store(path: &Path, store: &Store) {
    let result = serde_json::to_vec_pretty(store)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| crate::settings::atomic_write(path, &bytes));
    if let Err(error) = result {
        eprintln!("cannot save workspace: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_and_partial_state_load_with_defaults() {
        let mut state: RepositoryView =
            serde_json::from_str(r#"{"review_width":9999,"future":true}"#).unwrap();
        state.sanitize();
        assert_eq!(state.review_width, 1600.);
        assert!(!state.review_open);
        assert_eq!(state.review_tab, ReviewTab::History);
        let state: RepositoryView =
            serde_json::from_str(r#"{"review_open":true,"review_tab":"gone"}"#).unwrap();
        assert_eq!(state.review_tab, ReviewTab::History);
        assert!(state.chat_open);
        assert!(!state.auto_cleanup);
        assert_eq!(state.protected_branches, ["main", "master"]);
        assert!(state.pending_branch_cleanup.is_empty());
        assert!(
            serde_json::from_str::<Store>("{}")
                .unwrap()
                .repositories
                .is_empty()
        );
    }

    #[test]
    fn saved_conversations_of_every_agent_come_back_neither_working_nor_waiting() {
        use crate::attention::Kind;
        let saved = |provider: &str, kind: Kind| {
            let mut conversation = SavedConversation {
                provider: provider.into(),
                ..Default::default()
            };
            conversation.attention.set(kind, None);
            conversation
        };
        let mut view = RepositoryView::default();
        view.conversations.insert(
            PathBuf::from("/wt"),
            vec![
                saved("codex", Kind::Running),
                saved("codex", Kind::Approval),
                saved("claude", Kind::Question),
                saved("", Kind::Running),
                saved("codex", Kind::Completed),
            ],
        );
        view.forget_live_states();
        let kinds: Vec<(Kind, bool)> = view.conversations[Path::new("/wt")]
            .iter()
            .map(|conversation| (conversation.attention.kind, conversation.attention.unread))
            .collect();
        assert_eq!(
            kinds,
            [
                (Kind::Idle, false),
                (Kind::Idle, false),
                (Kind::Idle, false),
                (Kind::Idle, false),
                (Kind::Completed, true),
            ]
        );
    }

    #[test]
    fn projects_load_with_defaults_and_without_duplicates() {
        let store: Store = serde_json::from_str("{}").unwrap();
        assert!(store.projects.roots.is_empty());
        assert!(!store.projects.collapsed);
        assert_eq!(store.projects.sidebar_width, 340.);

        // `width` is the old Projects panel's: the tree ignores it.
        let mut projects: Projects = serde_json::from_str(
            r#"{"roots":["/a","/b","/a"],"width":200,"sidebar_width":9000,"folded":["/b","/gone","/b"],"folders":["/a","/gone"]}"#,
        )
        .unwrap();
        projects.sanitize();
        assert_eq!(projects.roots, [PathBuf::from("/a"), PathBuf::from("/b")]);
        assert_eq!(projects.sidebar_width, 520.);
        assert_eq!(projects.folded, [PathBuf::from("/b")]);
        assert_eq!(projects.folders, [PathBuf::from("/a")]);
        assert!(projects.is_folder(Path::new("/a")) && !projects.is_folder(Path::new("/b")));
        projects.set_folder(Path::new("/a"), false);
        assert!(projects.folders.is_empty());
        assert!(projects.is_folded(Path::new("/b")));
        projects.set_folded(Path::new("/b"), false);
        projects.set_folded(Path::new("/a"), true);
        assert_eq!(projects.folded, [PathBuf::from("/a")]);
        projects.add(Path::new("/b"));
        projects.add(Path::new("/c"));
        assert_eq!(projects.roots.len(), 3);
        assert_eq!(projects.roots[2], PathBuf::from("/c"));
    }

    #[test]
    fn offscreen_and_oversized_windows_fit_the_display() {
        let screen = WindowRect {
            x: 0.,
            y: 0.,
            width: 1280.,
            height: 800.,
        };
        let restored = WindowRect {
            x: 4000.,
            y: -1000.,
            width: 2000.,
            height: 1200.,
        }
        .clamped(screen);
        assert_eq!(restored, screen);
    }

    #[test]
    fn conversations_keep_provider_session_and_draft_separate() {
        let saved = SavedConversation {
            provider: "claude".into(),
            session_id: Some("session-1".into()),
            draft: "unsent question".into(),
            cwd: PathBuf::from("/work/repo"),
            ..Default::default()
        };
        let restored: SavedConversation =
            serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!(restored.provider, "claude");
        assert_eq!(restored.draft, "unsent question");
        assert_eq!(restored.session_id.as_deref(), Some("session-1"));
    }
}
