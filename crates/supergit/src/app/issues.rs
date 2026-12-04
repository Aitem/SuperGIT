//! The Issues tab: the repository's open and recently closed issues (or the
//! selected worktree's own), searchable; a click opens one in the list's
//! place (`drill`): its description, labels, comments and the pull requests
//! that close it. `edit` changes it: title, description, assignees,
//! labels, milestone, type, state, and comments.
//!
//! An issue belongs to a worktree when its branch names it (`issue/42-…`,
//! as "New worktree from issue" names them) or when it was linked by hand
//! (creating a worktree from an issue links it); a hand-made unlink
//! overrides both.

use std::time::Instant;

use gpui_kit::component::text::TextView;
use sg_github::{ClosingPr, IssueDetails, IssueState, IssueSummary};

use super::pulls::{ago, comment_card, pr_number_query, searchable, visible_markdown};
use super::*;

mod edit;

/// The repository's list: open issues and those closed lately.
const LIST_REFRESH: Duration = Duration::from_secs(60);
const OPEN_LIMIT: usize = 100;
const CLOSED_LIMIT: usize = 30;
/// A worktree's linked issues the repository's list lacks.
const WORKTREE_REFRESH: Duration = Duration::from_secs(120);
/// Open issues gather comments while you read them.
const OPEN_DETAILS_REFRESH: Duration = Duration::from_secs(30);
const CLOSED_DETAILS_REFRESH: Duration = Duration::from_secs(300);
/// Issues read in depth kept loaded (the shown one included).
const CACHED_DETAILS: usize = 20;
const SEARCH_DELAY: Duration = Duration::from_millis(400);

/// An opened issue's bar with labels on all its actions (they take about
/// 650px). Below it the page's, the link's and linking show only their
/// icons (and tooltips); below `ISSUE_MAIN_LABELS` every action does, so
/// all fit beside a narrow conversation.
const ISSUE_ACTION_LABELS: f32 = 680.;
/// The bar's narrowest with labels on asking the agent, the worktree and
/// closing (about 420px with the others' icons).
const ISSUE_MAIN_LABELS: f32 = 440.;
const SEARCH_LIMIT: usize = 50;

/// Linked issues fetched for a worktree: those numbers, when.
struct Fetched {
    numbers: Vec<u64>,
    at: Instant,
    issues: LoadState<Vec<IssueSummary>>,
}

struct Loaded {
    /// `None`: due again (Refresh).
    at: Option<Instant>,
    details: LoadState<IssueDetails>,
}

pub(super) struct Issues {
    search: Entity<InputState>,
    /// The repository's open and recently closed issues.
    list: LoadState<Vec<IssueSummary>>,
    /// When `list` was last asked for; `None`: due.
    list_at: Option<Instant>,
    list_task: Option<Task<()>>,
    /// Worktrees whose tab shows every issue (`true`) or only their own, as
    /// chosen by hand. Unchosen: their own, or all when they have none.
    show_all: HashMap<PathBuf, bool>,
    /// The issue each worktree opened last: highlighted in its list.
    selected: HashMap<PathBuf, u64>,
    /// The issue each worktree shows in place of its list.
    opened: HashMap<PathBuf, u64>,
    worktree: HashMap<PathBuf, Fetched>,
    worktree_task: Option<(PathBuf, Task<()>)>,
    /// GitHub search for a query: older issues the list lacks.
    search_results: Option<(String, LoadState<Vec<IssueSummary>>)>,
    search_task: Option<Task<()>>,
    details: HashMap<u64, Loaded>,
    details_task: Option<(u64, Task<()>)>,
    /// The list keeps its place while an issue is open.
    list_scroll: ScrollHandle,
    /// The opened issue; back to the top when another one opens.
    details_scroll: ScrollHandle,
    shown: Option<u64>,
    edit: edit::IssueEdits,
    _subscription: Subscription,
}

impl Issues {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SuperGitApp>) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search: #number, title, @author, label")
        });
        let subscription = cx.subscribe_in(
            &search,
            window,
            |this: &mut SuperGitApp, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.issue_query_changed(cx);
                }
            },
        );
        Self {
            search,
            list: LoadState::Loading,
            list_at: None,
            list_task: None,
            show_all: HashMap::new(),
            selected: HashMap::new(),
            opened: HashMap::new(),
            worktree: HashMap::new(),
            worktree_task: None,
            search_results: None,
            search_task: None,
            details: HashMap::new(),
            details_task: None,
            list_scroll: ScrollHandle::new(),
            details_scroll: ScrollHandle::new(),
            shown: None,
            edit: edit::IssueEdits::default(),
            _subscription: subscription,
        }
    }

    /// Another repository: issue numbers mean other issues now.
    pub(super) fn reset(&mut self) {
        self.list = LoadState::Loading;
        self.list_at = None;
        self.list_task = None;
        self.show_all.clear();
        self.selected.clear();
        self.opened.clear();
        self.worktree.clear();
        self.worktree_task = None;
        self.search_results = None;
        self.search_task = None;
        self.details.clear();
        self.details_task = None;
        self.shown = None;
        self.edit = edit::IssueEdits::default();
    }

    /// Refresh: everything shown is asked for again, the old data stays
    /// on screen meanwhile.
    pub(super) fn invalidate(&mut self) {
        self.list_at = None;
        self.worktree.clear();
        self.worktree_task = None;
        for loaded in self.details.values_mut() {
            loaded.at = None;
        }
        self.edit.invalidate();
    }

    /// Open issues, for the rail's label; `None` before the list loads.
    pub(super) fn open_count(&self) -> Option<usize> {
        self.list
            .value()
            .map(|issues| issues.iter().filter(|i| i.state.is_open()).count())
    }
}

/// The issue a branch names, as "New worktree from issue" names them:
/// `issue/42-slug` (also `issues/42`, `issue-42`), in any case.
fn branch_issue(branch: &str) -> Option<u64> {
    let lower = branch.to_ascii_lowercase();
    let rest = ["issues/", "issue/", "issues-", "issue-"]
        .iter()
        .find_map(|prefix| lower.strip_prefix(prefix))?;
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let after = rest[digits..].chars().next();
    if !after.is_none_or(|c| matches!(c, '-' | '_' | '/' | '.')) {
        return None;
    }
    rest[..digits].parse().ok().filter(|number| *number > 0)
}

/// Search as you type: `#12`/`12` matches numbers, other words must all
/// appear in the title, `@author`, labels or assignees.
fn issue_matches(issue: &IssueSummary, query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    if let Some(number) = pr_number_query(query) {
        return issue.number.to_string().starts_with(&number.to_string());
    }
    let mut haystack = format!("{} @{}", issue.title, issue.author);
    for label in &issue.labels {
        haystack.push(' ');
        haystack.push_str(&label.name);
    }
    for assignee in &issue.assignees {
        haystack.push_str(" @");
        haystack.push_str(assignee);
    }
    let haystack = haystack.to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| haystack.contains(word))
}

/// Add `more` to `issues`, replacing older copies of the same issue.
fn merge_issues(issues: &mut Vec<IssueSummary>, more: impl IntoIterator<Item = IssueSummary>) {
    for issue in more {
        match issues.iter_mut().find(|i| i.number == issue.number) {
            Some(existing) => *existing = issue,
            None => issues.push(issue),
        }
    }
}

/// Open first, then newest.
fn sort_issues(issues: &mut [IssueSummary]) {
    issues.sort_by_key(|issue| (!issue.state.is_open(), std::cmp::Reverse(issue.number)));
}

fn issue_color(state: IssueState, theme: &gpui_kit::component::Theme) -> Hsla {
    match state {
        IssueState::Open => theme.success,
        IssueState::Completed => theme.magenta,
        IssueState::NotPlanned | IssueState::Duplicate => theme.muted_foreground,
    }
}

impl SuperGitApp {
    // ---- which issues --------------------------------------------------------

    fn issue_links(&self, info: &WorktreeInfo) -> (&[u64], &[u64]) {
        self.repository_view()
            .worktrees
            .get(info.path())
            .map_or((&[], &[]), |view| {
                (
                    view.linked_issues.as_slice(),
                    view.unlinked_issues.as_slice(),
                )
            })
    }

    fn issue_from_branch(&self, info: &WorktreeInfo, number: u64) -> bool {
        info.wt.branch.as_deref().and_then(branch_issue) == Some(number)
    }

    fn issue_linked_by_hand(&self, info: &WorktreeInfo, number: u64) -> bool {
        self.issue_links(info).0.contains(&number)
    }

    /// Whether the issue belongs to this worktree.
    fn issue_linked(&self, info: &WorktreeInfo, number: u64) -> bool {
        !self.issue_links(info).1.contains(&number)
            && (self.issue_linked_by_hand(info, number) || self.issue_from_branch(info, number))
    }

    /// The worktree's issues by number, sorted.
    fn worktree_issue_numbers(&self, info: &WorktreeInfo) -> Vec<u64> {
        let mut numbers: Vec<u64> = self.issue_links(info).0.to_vec();
        numbers.extend(info.wt.branch.as_deref().and_then(branch_issue));
        numbers.retain(|number| self.issue_linked(info, *number));
        numbers.sort_unstable();
        numbers.dedup();
        numbers
    }

    /// The worktree that works on `number`, the selected one first.
    fn issue_worktree(&self, number: u64) -> Option<PathBuf> {
        let selected = self.selected_info().into_iter();
        selected
            .chain(&self.worktrees)
            .filter(|info| info.wt.prunable.is_none())
            .find(|info| self.issue_linked(info, number))
            .map(|info| info.wt.path.clone())
    }

    /// This worktree's issues, open first.
    fn worktree_issues(&self, info: &WorktreeInfo) -> Vec<IssueSummary> {
        let numbers = self.worktree_issue_numbers(info);
        let mut issues: Vec<IssueSummary> = Vec::new();
        if let Some(fetched) = self
            .issues
            .worktree
            .get(info.path())
            .and_then(|f| f.issues.value())
        {
            merge_issues(&mut issues, fetched.iter().cloned());
        }
        // The repository list refreshes on its own schedule: newer copies.
        if let Some(list) = self.issues.list.value() {
            merge_issues(
                &mut issues,
                list.iter().filter(|i| numbers.contains(&i.number)).cloned(),
            );
        }
        issues.retain(|issue| numbers.contains(&issue.number));
        sort_issues(&mut issues);
        issues
    }

    /// Linked issues the repository's list lacks, still on their way.
    fn worktree_issues_loading(&self, info: &WorktreeInfo) -> bool {
        !self.missing_issue_numbers(info).is_empty()
            && self
                .issues
                .worktree
                .get(info.path())
                .is_none_or(|f| f.issues.is_loading())
    }

    /// The worktree's issues the repository's list does not hold.
    fn missing_issue_numbers(&self, info: &WorktreeInfo) -> Vec<u64> {
        let listed = self.issues.list.value();
        self.worktree_issue_numbers(info)
            .into_iter()
            .filter(|number| listed.is_none_or(|list| !list.iter().any(|i| i.number == *number)))
            .collect()
    }

    fn shows_all_issues(&self, info: &WorktreeInfo) -> bool {
        match self.issues.show_all.get(info.path()) {
            Some(all) => *all,
            None => self.worktree_issue_numbers(info).is_empty(),
        }
    }

    fn issue_query(&self, cx: &App) -> String {
        self.issues.search.read(cx).value().trim().to_string()
    }

    /// The list as shown: the scope, filtered by the search; in "All",
    /// GitHub's results for the query follow the local matches.
    fn visible_issues(&self, info: &WorktreeInfo, cx: &App) -> Vec<IssueSummary> {
        let query = self.issue_query(cx);
        if !self.shows_all_issues(info) {
            let mut issues = self.worktree_issues(info);
            issues.retain(|issue| issue_matches(issue, &query));
            return issues;
        }
        let mut issues: Vec<IssueSummary> = self
            .issues
            .list
            .value()
            .into_iter()
            .flatten()
            .filter(|issue| issue_matches(issue, &query))
            .cloned()
            .collect();
        if let Some((searched, results)) = &self.issues.search_results
            && *searched == query
            && let Some(results) = results.value()
        {
            for issue in results {
                if !issues.iter().any(|i| i.number == issue.number) {
                    issues.push(issue.clone());
                }
            }
        }
        issues
    }

    pub(super) fn opened_issue(&self, path: &Path) -> Option<u64> {
        self.issues.opened.get(path).copied()
    }

    /// `number` as a list knows it: the repository's, the worktree's or
    /// the search's.
    fn listed_issue(&self, info: &WorktreeInfo, number: u64) -> Option<IssueSummary> {
        let fetched = self
            .issues
            .worktree
            .get(info.path())
            .and_then(|f| f.issues.value())
            .into_iter()
            .flatten();
        let searched = self
            .issues
            .search_results
            .iter()
            .filter_map(|(_, results)| results.value())
            .flatten();
        self.issues
            .list
            .value()
            .into_iter()
            .flatten()
            .chain(fetched)
            .chain(searched)
            .find(|issue| issue.number == number)
            .cloned()
    }

    // ---- loading -------------------------------------------------------------

    /// Fetch what the tab shows and is missing or stale: the repository's
    /// list, the worktree's linked issues, GitHub search results, the
    /// opened issue. Cheap when nothing is due; called on every render of
    /// the tab.
    pub(super) fn ensure_issues(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != ReviewTab::Issues {
            return;
        }
        let Some(root) = self.repo.as_ref().map(|repo| repo.root.clone()) else {
            return;
        };
        let Some(info) = self.selected_info().cloned() else {
            return;
        };
        #[cfg(feature = "screenshot")]
        self.debug_issue_once(&info, cx);
        let list_due = self
            .issues
            .list_at
            .is_none_or(|at| at.elapsed() > LIST_REFRESH);
        if list_due && self.issues.list_task.is_none() {
            self.fetch_issue_list(root.clone(), cx);
        }

        let path = info.wt.path.clone();
        // Only once the list is in: it may hold them all.
        let missing = if self.issues.list.is_loading() {
            Vec::new()
        } else {
            self.missing_issue_numbers(&info)
        };
        let due = match self.issues.worktree.get(&path) {
            None => !missing.is_empty(),
            Some(fetched) => fetched.numbers != missing || fetched.at.elapsed() > WORKTREE_REFRESH,
        };
        let running = self
            .issues
            .worktree_task
            .as_ref()
            .is_some_and(|(p, _)| *p == path);
        if due && !running && !missing.is_empty() {
            self.fetch_worktree_issues(root.clone(), path.clone(), missing, cx);
        }

        let query = self.issue_query(cx);
        let searched = self
            .issues
            .search_results
            .as_ref()
            .is_some_and(|(q, _)| *q == query);
        if self.shows_all_issues(&info) && !searched && self.issues.search_task.is_none() {
            self.run_issue_search(cx);
        }

        let opened = self.opened_issue(&path);
        if self.issues.shown != opened {
            self.issues.shown = opened;
            self.issues.details_scroll.set_offset(point(px(0.), px(0.)));
        }
        if let Some(number) = opened {
            let listed = self.listed_issue(&info, number);
            let open = listed.is_none_or(|issue| issue.state.is_open());
            self.ensure_issue_details(root.clone(), number, open, cx);
            #[cfg(feature = "screenshot")]
            self.debug_issue_edit_once(number, cx);
        }
        self.ensure_issue_editing(root, opened, window, cx);
    }

    fn fetch_issue_list(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.issues.list_at = Some(Instant::now());
        self.issues.list_task = Some(cx.spawn(async move |this, cx| {
            let request = root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    if sg_github::gh_available() {
                        sg_github::list_issues(&request, OPEN_LIMIT, CLOSED_LIMIT)
                            .map_err(|e| format!("{e:#}"))
                    } else {
                        Err("gh CLI not found — install it for issues".into())
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.active_root() != Some(root.as_path()) {
                    return;
                }
                this.issues.list_task = None;
                this.issues.list_at = Some(Instant::now());
                this.issues.list.update(LoadState::from_result(result));
                cx.notify();
            })
            .ok();
        }));
    }

    fn fetch_worktree_issues(
        &mut self,
        root: PathBuf,
        path: PathBuf,
        numbers: Vec<u64>,
        cx: &mut Context<Self>,
    ) {
        let task_path = path.clone();
        let request = numbers.clone();
        let task = cx.spawn(async move |this, cx| {
            let request_root = root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let found = sg_git::parallel::map(&request, |&number| {
                        sg_github::find_issue(&request_root, number)
                    });
                    let mut issues = Vec::new();
                    let mut error = None;
                    for issue in found {
                        match issue {
                            Ok(Ok(issue)) => issues.push(issue),
                            Ok(Err(e)) => error = Some(format!("{e:#}")),
                            Err(_) => error = Some("gh api panicked".into()),
                        }
                    }
                    match error {
                        Some(error) if issues.is_empty() => Err(error),
                        _ => Ok(issues),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.active_root() != Some(root.as_path()) {
                    return;
                }
                if this
                    .issues
                    .worktree_task
                    .as_ref()
                    .is_some_and(|(p, _)| *p == path)
                {
                    this.issues.worktree_task = None;
                }
                let mut issues = this
                    .issues
                    .worktree
                    .remove(&path)
                    .map(|f| f.issues)
                    .unwrap_or_default();
                issues.update(LoadState::from_result(result));
                this.issues.worktree.insert(
                    path,
                    Fetched {
                        numbers,
                        at: Instant::now(),
                        issues,
                    },
                );
                cx.notify();
            })
            .ok();
        });
        self.issues.worktree_task = Some((task_path, task));
    }

    fn issue_query_changed(&mut self, cx: &mut Context<Self>) {
        // Local matches update at once; GitHub is asked once typing pauses.
        self.issues.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            this.update(cx, |this, cx| {
                this.issues.search_task = None;
                this.run_issue_search(cx);
            })
            .ok();
        }));
        cx.notify();
    }

    /// Ask GitHub for issues matching the query beyond the loaded list: a
    /// number fetches that issue, words run GitHub's search.
    fn run_issue_search(&mut self, cx: &mut Context<Self>) {
        let query = self.issue_query(cx);
        let Some(root) = self.repo.as_ref().map(|repo| repo.root.clone()) else {
            return;
        };
        let number = pr_number_query(&query);
        let all = self
            .selected_info()
            .is_some_and(|info| self.shows_all_issues(info));
        if !all || !searchable(&query) {
            self.issues.search_results = None;
            self.issues.search_task = None;
            return;
        }
        let listed = self.issues.list.value();
        if number.is_some_and(|n| listed.is_some_and(|l| l.iter().any(|i| i.number == n))) {
            self.issues.search_results = Some((query, LoadState::Ready(Vec::new())));
            return;
        }
        self.issues.search_results = Some((query.clone(), LoadState::Loading));
        let request = query.clone();
        self.issues.search_task = Some(cx.spawn(async move |this, cx| {
            let request_root = root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    match number {
                        // A number that is no issue (or a PR's) is just no result.
                        Some(number) => Ok(sg_github::find_issue(&request_root, number)
                            .into_iter()
                            .collect()),
                        None => sg_github::search_issues(&request_root, &request, SEARCH_LIMIT)
                            .map_err(|e| format!("{e:#}")),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.active_root() != Some(root.as_path()) || this.issue_query(cx) != query {
                    return;
                }
                this.issues.search_task = None;
                this.issues.search_results = Some((query, LoadState::from_result(result)));
                cx.notify();
            })
            .ok();
        }));
    }

    fn ensure_issue_details(
        &mut self,
        root: PathBuf,
        number: u64,
        open: bool,
        cx: &mut Context<Self>,
    ) {
        let refresh = if open {
            OPEN_DETAILS_REFRESH
        } else {
            CLOSED_DETAILS_REFRESH
        };
        let fresh = self
            .issues
            .details
            .get(&number)
            .and_then(|loaded| loaded.at)
            .is_some_and(|at| at.elapsed() < refresh);
        let running = self
            .issues
            .details_task
            .as_ref()
            .is_some_and(|(n, _)| *n == number);
        // A change's answer is the fresher one.
        if fresh || running || self.issues.edit.changing(number) {
            return;
        }
        self.load_issue_details(root, number, cx);
    }

    fn load_issue_details(&mut self, root: PathBuf, number: u64, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            let request = root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    sg_github::issue_details(&request, number).map_err(|e| format!("{e:#}"))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.active_root() != Some(root.as_path()) {
                    return;
                }
                if this
                    .issues
                    .details_task
                    .as_ref()
                    .is_some_and(|(n, _)| *n == number)
                {
                    this.issues.details_task = None;
                }
                if let Ok(details) = &result {
                    this.refresh_listed_issue(&details.issue);
                }
                let loaded = this.issues.details.entry(number).or_insert(Loaded {
                    at: None,
                    details: LoadState::Loading,
                });
                loaded.at = Some(Instant::now());
                loaded.details.update(LoadState::from_result(result));
                this.forget_old_issue_details();
                cx.notify();
            })
            .ok();
        });
        self.issues.details_task = Some((number, task));
    }

    /// Keep `CACHED_DETAILS` issues: the shown one and those read last.
    fn forget_old_issue_details(&mut self) {
        while self.issues.details.len() > CACHED_DETAILS {
            let shown = self.issues.shown;
            let oldest = self
                .issues
                .details
                .iter()
                .filter(|(number, _)| Some(**number) != shown)
                .min_by_key(|(_, loaded)| loaded.at)
                .map(|(number, _)| *number);
            match oldest {
                Some(number) => self.issues.details.remove(&number),
                None => break,
            };
        }
    }

    /// Details are fresher than the lists: show the same state everywhere.
    fn refresh_listed_issue(&mut self, fresh: &IssueSummary) {
        let worktree = self
            .issues
            .worktree
            .values_mut()
            .filter_map(|f| match &mut f.issues {
                LoadState::Ready(issues) => Some(issues),
                LoadState::Failed { previous, .. } => previous.as_mut(),
                LoadState::Loading => None,
            });
        let searched =
            self.issues
                .search_results
                .iter_mut()
                .filter_map(|(_, results)| match results {
                    LoadState::Ready(issues) => Some(issues),
                    _ => None,
                });
        let list = match &mut self.issues.list {
            LoadState::Ready(issues) => Some(issues),
            LoadState::Failed { previous, .. } => previous.as_mut(),
            LoadState::Loading => None,
        };
        for issues in worktree.chain(searched).chain(list) {
            if let Some(issue) = issues.iter_mut().find(|i| i.number == fresh.number) {
                *issue = fresh.clone();
            }
        }
    }

    // ---- actions ---------------------------------------------------------------

    /// Show `number` in place of the worktree's list.
    pub(super) fn open_issue(&mut self, path: PathBuf, number: u64, cx: &mut Context<Self>) {
        self.issues.selected.insert(path.clone(), number);
        self.issues.opened.insert(path, number);
        cx.notify();
    }

    /// Back to the selected worktree's list, the issue shown last in view.
    pub(super) fn close_issue(&mut self, cx: &mut Context<Self>) {
        let Some(info) = self.selected_info().cloned() else {
            return;
        };
        let Some(number) = self.issues.opened.remove(info.path()) else {
            return;
        };
        if let Some(ix) = self
            .visible_issues(&info, cx)
            .iter()
            .position(|issue| issue.number == number)
        {
            self.issues.list_scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn set_issue_scope(&mut self, path: PathBuf, all: bool, cx: &mut Context<Self>) {
        self.issues.show_all.insert(path, all);
        if !all {
            self.issues.search_results = None;
            self.issues.search_task = None;
        }
        cx.notify();
    }

    /// Link `number` to the worktree at `path`, or undo the link (also the
    /// one its branch makes). `quiet`: no message (a worktree created from
    /// the issue says so itself).
    pub(super) fn set_issue_link(
        &mut self,
        path: PathBuf,
        number: u64,
        link: bool,
        quiet: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.repo.as_ref().map(|repo| repo.root.clone()) else {
            return;
        };
        let name = self
            .worktrees
            .iter()
            .find(|info| info.path() == path)
            .map(|info| info.wt.display_name())
            .unwrap_or_default();
        let view = self
            .persisted
            .repositories
            .entry(root)
            .or_default()
            .worktrees
            .entry(path)
            .or_default();
        view.linked_issues.retain(|n| *n != number);
        view.unlinked_issues.retain(|n| *n != number);
        if link {
            view.linked_issues.push(number);
        } else {
            view.unlinked_issues.push(number);
        }
        self.queue_persist(cx);
        if quiet {
            cx.notify();
            return;
        }
        self.flash(
            if link {
                format!("Linked issue #{number} to {name}")
            } else {
                format!("Unlinked issue #{number} from {name}")
            },
            false,
            cx,
        );
    }

    /// A pull request that closes the issue: open it in the Pull requests tab.
    fn show_closing_pr(&mut self, number: u64, cx: &mut Context<Self>) {
        let Some(path) = self.selected.clone() else {
            return;
        };
        self.set_tab(ReviewTab::PullRequests, cx);
        self.open_pr(path, number, cx);
    }

    /// The issue open in the selected worktree's tab, as context for its
    /// agent; an error says what is missing.
    fn issue_context(&self) -> Result<Attachment, &'static str> {
        let info = self.selected_info().ok_or("Select a worktree first")?;
        let number = self
            .opened_issue(info.path())
            .ok_or("Open an issue first")?;
        let details = self
            .issues
            .details
            .get(&number)
            .and_then(|loaded| loaded.details.value())
            .ok_or("Wait for the issue's description to load")?;
        Ok(agent_context::issue_attachment(
            info.path().to_path_buf(),
            details,
        ))
    }

    /// "Ask agent" (and Ask Agent… while an issue is open): the issue goes
    /// to the conversation on screen in this worktree, or to a new one
    /// (`new`, or when the worktree has none yet).
    pub(super) fn ask_agent_about_issue(
        &mut self,
        new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.issue_context() {
            Ok(item) => self.attach_context(item, new, window, cx),
            Err(error) => self.flash(error, true, cx),
        }
    }

    /// "Start worktree": the new worktree dialog, from this issue.
    fn start_issue_worktree(
        &mut self,
        details: &IssueDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let issue = sg_github::Issue {
            number: details.issue.number,
            title: details.issue.title.clone(),
            body: details.body.clone(),
            state: details.issue.state.label().to_string(),
            url: details.issue.url.clone(),
        };
        self.open_issue_worktree(issue, window, cx);
    }

    /// `SUPERGIT_DEBUG_ISSUE=<number>` (screenshot builds, with
    /// `SUPERGIT_TAB=issues`) opens that issue;
    /// `SUPERGIT_DEBUG_ISSUE_SCROLL=<px>` scrolls it and
    /// `SUPERGIT_DEBUG_ISSUE_ASK=1` asks the agent about it once it loads.
    #[cfg(feature = "screenshot")]
    fn debug_issue_once(&mut self, info: &WorktreeInfo, cx: &mut Context<Self>) {
        let Some(number) = std::env::var("SUPERGIT_DEBUG_ISSUE")
            .ok()
            .and_then(|n| n.parse::<u64>().ok())
        else {
            return;
        };
        // From the first frame: a background window renders little more
        // than that and the shot, and the details need no list.
        if std::env::var_os("SUPERGIT_DEBUG_ISSUE_DONE").is_none() {
            // SAFETY: isolated screenshot builds only, on the main thread.
            unsafe { std::env::set_var("SUPERGIT_DEBUG_ISSUE_DONE", "1") };
            self.open_issue(info.wt.path.clone(), number, cx);
        }
        let loaded = self
            .issues
            .details
            .get(&number)
            .is_some_and(|l| l.details.value().is_some());
        if let Some(y) = std::env::var("SUPERGIT_DEBUG_ISSUE_SCROLL")
            .ok()
            .and_then(|y| y.parse::<f32>().ok())
            && loaded
            && self.issues.shown == Some(number)
        {
            self.issues.details_scroll.set_offset(point(px(0.), px(-y)));
        }
        if loaded
            && std::env::var_os("SUPERGIT_DEBUG_ISSUE_ASK").is_some()
            && std::env::var_os("SUPERGIT_DEBUG_ISSUE_ASK_DONE").is_none()
        {
            // SAFETY: isolated screenshot builds only, on the main thread.
            unsafe { std::env::set_var("SUPERGIT_DEBUG_ISSUE_ASK_DONE", "1") };
            let Some(window) = cx.windows().first().copied() else {
                return;
            };
            let owner = cx.entity();
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    owner.update(cx, |this, cx| this.ask_agent_about_issue(false, window, cx));
                });
            });
        }
    }

    // ---- rendering -------------------------------------------------------------

    /// The list, or the issue opened in its place.
    /// `width`: the panel's.
    pub(super) fn render_issues(
        &self,
        info: &WorktreeInfo,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        if let Some(number) = self.opened_issue(info.path()) {
            return self.render_issue_details(info, number, width, &theme, cx);
        }
        if let Some(error) = self.issues.list.error()
            && self.issues.list.value().is_none()
        {
            return self.render_data_notice("Issues unavailable", Some(error), false, cx);
        }
        self.render_issue_list(info, &theme, cx)
    }

    fn render_issue_list(
        &self,
        info: &WorktreeInfo,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = info.wt.path.clone();
        let all = self.shows_all_issues(info);
        let own = self.worktree_issue_numbers(info).len();
        let total = self.issues.list.value().map_or(0, Vec::len);
        let visible = self.visible_issues(info, cx);
        let selected = self.issues.selected.get(&path).copied();
        let query = self.issue_query(cx);
        let loaded = self.issues.list.value().is_some();
        let searching = all
            && ((self.issues.search_task.is_some() && searchable(&query))
                || self
                    .issues
                    .search_results
                    .as_ref()
                    .is_some_and(|(q, r)| *q == query && r.is_loading()));
        let search_error = if all {
            self.issues
                .search_results
                .as_ref()
                .filter(|(q, _)| *q == query)
                .and_then(|(_, r)| r.error())
                .map(|e| format!("GitHub search failed: {e}"))
        } else {
            self.issues
                .worktree
                .get(info.path())
                .and_then(|f| f.issues.error())
                .map(|e| format!("Issues of {} unavailable: {e}", info.wt.display_name()))
        };
        let name = info.wt.display_name();
        let rows: Vec<AnyElement> =
            visible
                .iter()
                .enumerate()
                .map(|(ix, issue)| {
                    let number = issue.number;
                    let path = path.clone();
                    issue_list_row(ix, issue, selected == Some(number), theme)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_issue(path.clone(), number, cx)
                        }))
                        .into_any_element()
                })
                .collect();
        let own_path = path.clone();
        let all_path = path.clone();
        // The search, under the panel's header and as tall as the other
        // panels' first bars (an opened issue's actions take its place);
        // the scope under it.
        let search = toolbar(theme).child(
            Input::new(&self.issues.search)
                .small()
                .cleanable(true)
                .prefix(
                    Icon::new(IconName::Search)
                        .small()
                        .text_color(theme.muted_foreground),
                ),
        );
        let scope = h_flex()
            .flex_none()
            .gap_1()
            .px_2()
            .py_1()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Button::new("issues-scope-own")
                    .label(format!("This worktree · {own}"))
                    .xsmall()
                    .ghost()
                    .selected(!all)
                    .tooltip(format!(
                        "Issues {name} works on: the one its branch names, and those linked by hand"
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_issue_scope(own_path.clone(), false, cx)
                    })),
            )
            .child(
                Button::new("issues-scope-all")
                    .label(format!("All · {total}"))
                    .xsmall()
                    .ghost()
                    .selected(all)
                    .tooltip(
                        "Open and recently closed issues; searching also asks GitHub for older ones",
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_issue_scope(all_path.clone(), true, cx)
                    })),
            )
            .child(div().flex_1())
            .when(searching, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Searching GitHub…"),
                )
            });
        let note = |text: String| {
            div()
                .p_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(text)
                .into_any_element()
        };
        let empty = if !rows.is_empty() {
            None
        } else if !query.is_empty() {
            Some(note(if searching {
                "Searching…".to_string()
            } else {
                format!("No issues match “{query}”")
            }))
        } else if !loaded || (!all && self.worktree_issues_loading(info)) {
            Some(note("Loading issues…".into()))
        } else if !all {
            let path = path.clone();
            Some(
                v_flex()
                    .p_3()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(format!("No issues linked to {name} yet."))
                    .child(
                        Button::new("issues-show-all")
                            .label("Show all issues")
                            .small()
                            .outline()
                            .tooltip("Switch to the repository's open and recently closed issues")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_issue_scope(path.clone(), true, cx)
                            })),
                    )
                    .into_any_element(),
            )
        } else {
            Some(note("No open or recently closed issues".into()))
        };
        v_flex()
            .size_full()
            .min_w_0()
            .child(search)
            .child(scope)
            .when_some(self.issues.list.error(), |el, error| {
                el.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(format!("List may be out of date: {error}")),
                )
            })
            .when_some(search_error, |el, error| {
                el.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(error),
                )
            })
            .child(
                v_flex()
                    .id("issue-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.issues.list_scroll)
                    .children(empty)
                    .children(rows),
            )
            .into_any_element()
    }

    /// The review panel's header over an opened issue: back to the list,
    /// its neighbours there.
    pub(super) fn issue_drill(
        &self,
        info: &WorktreeInfo,
        number: u64,
        window_buttons: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let numbers: Vec<u64> = self
            .visible_issues(info, cx)
            .iter()
            .map(|issue| issue.number)
            .collect();
        let path = info.wt.path.clone();
        self.render_drill_header(
            super::drill::Drill {
                id: "issue",
                list: "Issues",
                item: "issue",
                number,
                neighbors: super::drill::Neighbors::of(&numbers, number),
            },
            window_buttons,
            |this, cx| this.close_issue(cx),
            move |this, number, cx| this.open_issue(path.clone(), number, cx),
            cx,
        )
    }

    /// An opened issue (the panel's header leads back to the list): the bar
    /// of its actions, its card, then its description, the pull requests
    /// that close it and the comments. `width`: the panel's.
    fn render_issue_details(
        &self,
        info: &WorktreeInfo,
        number: u64,
        width: f32,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loaded = self.issues.details.get(&number);
        let details = loaded.and_then(|l| l.details.value());
        let listed = self.listed_issue(info, number);
        let Some(issue) = details.map(|d| &d.issue).or(listed.as_ref()) else {
            let state = match loaded.and_then(|l| l.details.error()) {
                Some(error) => self.render_data_notice("Issue unavailable", Some(error), false, cx),
                None => div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(format!("Loading issue #{number}…"))
                    .into_any_element(),
            };
            // The bar keeps its place while the issue loads.
            return v_flex()
                .size_full()
                .child(toolbar(theme))
                .child(state)
                .into_any_element();
        };
        let bar = self.render_issue_actions(info, issue, details, width, cx);
        let error = loaded.and_then(|l| l.details.error()).map(|error| {
            self.render_data_notice(
                if details.is_some() {
                    "Details may be out of date — showing the last successful data"
                } else {
                    "Details unavailable"
                },
                Some(error),
                false,
                cx,
            )
        });
        let body = v_flex()
            .id("issue-body")
            // Out of the flow: long code lines in a body must not widen the
            // panel (their min-content would).
            .absolute()
            .inset_0()
            .overflow_y_scroll()
            .track_scroll(&self.issues.details_scroll)
            .when(
                details.is_none() && loaded.is_none_or(|l| l.details.is_loading()),
                |el| {
                    el.child(
                        div()
                            .px_4()
                            .py_3()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Loading description and comments…"),
                    )
                },
            )
            .when_some(details, |el, details| {
                el.child(self.render_issue_fields(details, theme))
                    .child(self.render_issue_description(details, theme, cx))
                    .children(self.render_closing_prs(details, theme, cx))
                    .child(self.render_issue_comments(details, theme, cx))
                    .children(self.render_issue_composer(details, theme, cx))
            });
        div()
            .relative()
            .size_full()
            .child(
                v_flex()
                    .absolute()
                    .inset_0()
                    .child(bar)
                    .child(self.render_issue_header(issue, details, theme, cx))
                    .children(error)
                    .child(div().relative().flex_1().min_h_0().child(body)),
            )
            .into_any_element()
    }

    /// The bar over an opened issue: what can be done with it (ask the
    /// agent about it, its page, its link, a worktree for it, linking it to
    /// this worktree, closing or reopening it). `width`: the bar's; in less
    /// than `ISSUE_ACTION_LABELS` the buttons give up their labels, the
    /// page's, the link's and linking first.
    fn render_issue_actions(
        &self,
        info: &WorktreeInfo,
        issue: &IssueSummary,
        details: Option<&IssueDetails>,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let labels = width >= ISSUE_ACTION_LABELS;
        let main_labels = width >= ISSUE_MAIN_LABELS;
        let url = issue.url.clone();
        let copy_url = issue.url.clone();
        let number = issue.number;
        let path = info.wt.path.clone();
        let name = info.wt.display_name();
        let linked = self.issue_linked(info, number);
        let by_hand = self.issue_linked_by_hand(info, number);
        let from_branch = self.issue_from_branch(info, number);
        let worktree = self.issue_worktree(number);
        let elsewhere = worktree.as_deref().filter(|w| *w != info.path());
        let link_tooltip = if linked && from_branch && !by_hand {
            format!("{name}'s branch names it. Unlink to hide it from {name}")
        } else if linked {
            format!("Linked to {name} by hand: unlink to hide it from {name}")
        } else {
            format!("Show it among {name}'s issues")
        };
        let button = |id: &'static str, icon: IconName, label: &'static str, shown: bool| {
            Button::new(id)
                .icon(icon)
                .when(shown, |button| button.label(label))
                .small()
                .ghost()
        };
        let action = |id, icon, label| button(id, icon, label, labels);
        let main_action = |id, icon, label| button(id, icon, label, main_labels);
        // None while this worktree works on it.
        let worktree_button = match elsewhere {
            Some(target) => {
                let target = target.to_path_buf();
                Some(
                    main_action("issue-worktree", IconName::FolderGit2, "Go to worktree")
                        .tooltip("Select the worktree that works on this issue")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_worktree(target.clone(), cx);
                        })),
                )
            }
            None if linked => None,
            None => {
                let ready = details.cloned();
                Some(main_action("issue-worktree", IconName::FolderGit2, "Start worktree")
                    .disabled(ready.is_none())
                    .tooltip(if ready.is_some() {
                        "Create a worktree on a branch named after this issue, its text drafted for an agent"
                    } else {
                        "Wait for the issue's description to load"
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(details) = &ready {
                            this.start_issue_worktree(details, window, cx);
                        }
                    })))
            }
        };
        toolbar(&theme)
            .gap_1()
            .child(
                main_action("issue-ask-agent", IconName::MessageSquarePlus, "Ask agent")
                    .disabled(details.is_none())
                    .tooltip(if details.is_some() {
                        format!("Attach this issue to the conversation in {name} ({MOD}-shift-a)")
                    } else {
                        "Wait for the issue's description to load".to_string()
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.ask_agent_about_issue(false, window, cx)
                    })),
            )
            .child(
                action(
                    "issue-open-browser",
                    IconName::ExternalLink,
                    "Open on GitHub",
                )
                .tooltip("See this issue in your browser")
                .on_click(cx.listener(move |this, _, _, cx| {
                    let r = launch::open_url(&url);
                    this.report(r, "Opened in browser", cx);
                })),
            )
            .child(
                action("issue-copy-url", IconName::Copy, "Copy URL")
                    .tooltip("Put this issue's GitHub link on the clipboard")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                        this.flash("Copied issue URL", false, cx);
                    })),
            )
            .children(worktree_button)
            .child(
                action(
                    "issue-link",
                    if linked {
                        IconName::Unlink
                    } else {
                        IconName::Link
                    },
                    if linked { "Unlink" } else { "Link" },
                )
                .tooltip(link_tooltip)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_issue_link(path.clone(), number, !linked, false, cx)
                })),
            )
            // Last: it shows before the issue loads and stays put.
            .child(self.render_issue_state_button(issue, details, main_labels, cx))
            .into_any_element()
    }

    /// An opened issue's card: its state, title (renamed in place) and
    /// facts, and the errors of its last edits.
    fn render_issue_header(
        &self,
        issue: &IssueSummary,
        details: Option<&IssueDetails>,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = theme.muted_foreground;
        let color = issue_color(issue.state, theme);
        let number = issue.number;
        let comments = issue.comments;
        let meta = h_flex()
            .flex_wrap()
            .gap_x_2()
            .gap_y_0p5()
            .text_xs()
            .text_color(muted)
            .child(
                div()
                    .text_color(theme.foreground)
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("@{}", issue.author)),
            )
            .child(format!("opened {}", ago(issue.created_at)))
            .when(!issue.state.is_open(), |el| {
                el.child(format!("closed {}", ago(issue.closed_at)))
            })
            .child(format!(
                "{comments} comment{}",
                if comments == 1 { "" } else { "s" }
            ))
            .when_some(issue.updated_at, |el, updated| {
                el.child(format!("updated {}", ago(Some(updated))))
            });
        v_flex()
            .flex_none()
            .px_4()
            .py_3()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(
                        div()
                            .flex_none()
                            .mt_0p5()
                            .px_1p5()
                            .rounded_sm()
                            .text_xs()
                            .bg(color.opacity(0.15))
                            .text_color(color)
                            .child(issue.state.label()),
                    )
                    .child(self.render_issue_title(issue, details, cx)),
            )
            .child(meta)
            .children(self.render_issue_header_error(number, theme))
            .into_any_element()
    }

    /// The pull requests that close the issue: a click opens one in the
    /// Pull requests tab.
    fn render_closing_prs(
        &self,
        details: &IssueDetails,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if details.closing_prs.is_empty() {
            return None;
        }
        let rows = details
            .closing_prs
            .iter()
            .enumerate()
            .map(|(ix, pr)| closing_pr_row(ix, pr, theme, cx));
        Some(
            v_flex()
                .flex_none()
                .px_4()
                .py_3()
                .gap_1()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground)
                        .child("Pull requests that close it"),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    fn render_issue_comments(
        &self,
        details: &IssueDetails,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = details.issue.number;
        let shown = details.comments.len() as u64;
        let total = details.issue.comments.max(shown);
        v_flex()
            .flex_none()
            .px_4()
            .py_3()
            .gap_2()
            .when(total > shown, |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!(
                            "Showing the latest {shown} of {total} comments; the rest are on GitHub"
                        )),
                )
            })
            .when(details.comments.is_empty(), |el| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("No comments yet"),
                )
            })
            .children(details.comments.iter().enumerate().map(|(ix, comment)| {
                comment_card(
                    ("issue-comment", ix),
                    number,
                    ix,
                    comment,
                    "commented",
                    None,
                    theme,
                    cx,
                )
            }))
            .into_any_element()
    }
}

// ---- presentation ------------------------------------------------------------

fn issue_list_row(
    ix: usize,
    issue: &IssueSummary,
    selected: bool,
    theme: &gpui_kit::component::Theme,
) -> Stateful<Div> {
    let color = issue_color(issue.state, theme);
    let labels: Vec<&str> = issue.labels.iter().map(|l| l.name.as_str()).collect();
    v_flex()
        .id(("issue-row", ix))
        .px_3()
        .py_2()
        .gap_0p5()
        .border_b_1()
        .border_color(theme.border)
        .cursor_pointer()
        .when(selected, |el| el.bg(theme.list_active))
        .when(!selected, |el| el.hover(|el| el.bg(theme.list_hover)))
        .child(div().min_w_0().truncate().child(issue.title.clone()))
        .child(
            h_flex()
                .gap_2()
                .min_w_0()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(div().flex_none().text_color(color).child(format!(
                    "#{} {}",
                    issue.number,
                    issue.state.label()
                )))
                .child(div().min_w_0().truncate().child(if labels.is_empty() {
                    format!("@{}", issue.author)
                } else {
                    format!("@{} · {}", issue.author, labels.join(", "))
                }))
                .child(div().flex_1())
                .when(issue.comments > 0, |el| {
                    el.child(div().flex_none().child(format!(
                        "{} comment{}",
                        issue.comments,
                        if issue.comments == 1 { "" } else { "s" }
                    )))
                })
                .when_some(issue.updated_at, |el, updated| {
                    el.child(div().flex_none().child(time_ago(updated)))
                }),
        )
}

/// A label's color from GitHub's six hex digits.
fn label_color(hex: &str, theme: &gpui_kit::component::Theme) -> Hsla {
    u32::from_str_radix(hex, 16)
        .ok()
        .filter(|_| hex.len() == 6)
        .map(|hex| Hsla::from(gpui_kit::rgb(hex)))
        .unwrap_or(theme.muted_foreground)
}

/// A label as GitHub colors it: a dot of its color beside its name (the
/// name carries it; the color alone is no signal).
fn label_chip(name: &str, color: &str, theme: &gpui_kit::component::Theme) -> AnyElement {
    let dot = label_color(color, theme);
    h_flex()
        .flex_none()
        .gap_1()
        .px_1p5()
        .rounded_full()
        .border_1()
        .border_color(theme.border)
        .text_xs()
        .child(div().flex_none().size(px(8.)).rounded_full().bg(dot))
        .child(name.to_string())
        .into_any_element()
}

fn closing_pr_row(
    ix: usize,
    pr: &ClosingPr,
    theme: &gpui_kit::component::Theme,
    cx: &mut Context<SuperGitApp>,
) -> AnyElement {
    let number = pr.number;
    h_flex()
        .id(("issue-closing-pr", ix))
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .hover(|el| el.bg(theme.list_hover))
        .text_sm()
        .child(
            div()
                .flex_none()
                .text_xs()
                .text_color(pr_color(pr.state, theme))
                .child(format!("#{} {}", pr.number, pr.state.label())),
        )
        .child(div().min_w_0().truncate().child(pr.title.clone()))
        .tooltip(|window, cx| Tooltip::new("Open it in Pull requests").build(window, cx))
        .tooltip_show_delay(crate::TOOLTIP_DELAY)
        .on_click(cx.listener(move |this, _, _, cx| this.show_closing_pr(number, cx)))
        .into_any_element()
}

/// The description as markdown (`edit` puts it under its heading).
fn render_issue_body(details: &IssueDetails, theme: &gpui_kit::component::Theme) -> AnyElement {
    let body = visible_markdown(&details.body);
    if body.is_empty() {
        return div()
            .text_color(theme.muted_foreground)
            .child("No description")
            .into_any_element();
    }
    TextView::markdown(
        SharedString::from(format!("issue-{}-body", details.issue.number)),
        body,
    )
    .selectable(true)
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{IssueSummary, branch_issue, issue_matches, merge_issues, sort_issues};
    use sg_github::{IssueLabel, IssueState};

    fn issue(number: u64, title: &str, state: IssueState) -> IssueSummary {
        IssueSummary {
            number,
            title: title.into(),
            state,
            url: String::new(),
            author: "Alice".into(),
            labels: vec![IssueLabel {
                name: "ошибка".into(),
                color: "d73a4a".into(),
            }],
            assignees: vec!["bob".into()],
            milestone: None,
            comments: 0,
            created_at: None,
            updated_at: None,
            closed_at: None,
        }
    }

    #[test]
    fn branches_name_their_issue() {
        assert_eq!(branch_issue("issue/42-fix-status"), Some(42));
        assert_eq!(branch_issue("Issues/7"), Some(7));
        assert_eq!(branch_issue("issue-120_retry"), Some(120));
        assert_eq!(branch_issue("issue/42abc"), None);
        assert_eq!(branch_issue("issue/0-zero"), None);
        assert_eq!(branch_issue("feature/issue/42"), None);
        assert_eq!(branch_issue("issue/"), None);
        assert_eq!(branch_issue("main"), None);
    }

    #[test]
    fn search_matches_numbers_words_authors_labels_and_assignees() {
        let i = issue(123, "Каталог: быстрый поиск", IssueState::Open);
        assert!(issue_matches(&i, ""));
        assert!(issue_matches(&i, "#12"));
        assert!(!issue_matches(&i, "#13"));
        assert!(issue_matches(&i, "КАТАЛОГ поиск"));
        assert!(issue_matches(&i, "@alice"));
        assert!(issue_matches(&i, "ошибка"));
        assert!(issue_matches(&i, "@bob"));
        assert!(!issue_matches(&i, "каталог carol"));
    }

    #[test]
    fn lists_merge_by_number_and_sort_open_first() {
        let mut issues = vec![
            issue(1, "old", IssueState::Completed),
            issue(2, "a", IssueState::Open),
        ];
        merge_issues(
            &mut issues,
            [
                issue(1, "newer", IssueState::NotPlanned),
                issue(3, "b", IssueState::Open),
            ],
        );
        assert_eq!(issues.len(), 3);
        assert_eq!(issues[0].title, "newer");
        sort_issues(&mut issues);
        let order: Vec<u64> = issues.iter().map(|i| i.number).collect();
        assert_eq!(order, [3, 2, 1]);
    }
}
