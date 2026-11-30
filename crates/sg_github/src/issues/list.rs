//! Issues for the Issues tab: the open and recently closed ones, GitHub's
//! search over the rest, and one issue in depth (description, comments,
//! the pull requests that close it). Every call is one GraphQL document.

use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;

use super::edit::{EDITING_FIELDS, IssueEditing, RawEditing};
use crate::details::{Login, Nodes, RawComment, login, time};
use crate::{Comment, PrState, gh};

/// Where an issue stands; a closed one says why, as GitHub does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueState {
    Open,
    /// Closed as done.
    Completed,
    NotPlanned,
    Duplicate,
}

impl IssueState {
    fn parse(state: &str, reason: Option<&str>) -> Self {
        match (state, reason) {
            ("OPEN", _) => Self::Open,
            (_, Some("NOT_PLANNED")) => Self::NotPlanned,
            (_, Some("DUPLICATE")) => Self::Duplicate,
            _ => Self::Completed,
        }
    }

    pub fn is_open(self) -> bool {
        self == Self::Open
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Completed => "closed",
            Self::NotPlanned => "not planned",
            Self::Duplicate => "duplicate",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueLabel {
    pub name: String,
    /// GitHub's color for it, six hex digits without `#`.
    pub color: String,
}

/// An issue as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueSummary {
    pub number: u64,
    pub title: String,
    pub state: IssueState,
    pub url: String,
    pub author: String,
    pub labels: Vec<IssueLabel>,
    pub assignees: Vec<String>,
    pub milestone: Option<String>,
    pub comments: u64,
    pub created_at: Option<SystemTime>,
    pub updated_at: Option<SystemTime>,
    pub closed_at: Option<SystemTime>,
}

/// A pull request that closes the issue when it merges (or did).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosingPr {
    pub number: u64,
    pub title: String,
    pub state: PrState,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueDetails {
    /// The issue itself, fresher than the list it was picked from.
    pub issue: IssueSummary,
    pub body: String,
    /// The latest comments (at most 100); `issue.comments` counts them all.
    pub comments: Vec<Comment>,
    pub closing_prs: Vec<ClosingPr>,
    /// Ids and permissions for changing it.
    pub editing: IssueEditing,
}

const ISSUE_FIELDS: &str = "number title state stateReason url createdAt updatedAt closedAt
  author { login }
  labels(first: 20) { nodes { name color } }
  assignees(first: 10) { nodes { login } }
  milestone { title }
  comments { totalCount }";

fn list_query() -> String {
    format!(
        "query($owner: String!, $name: String!, $open: Int!, $closed: Int!) {{
  repository(owner: $owner, name: $name) {{
    hasIssuesEnabled
    open: issues(first: $open, states: OPEN, orderBy: {{field: CREATED_AT, direction: DESC}}) {{
      nodes {{ {ISSUE_FIELDS} }}
    }}
    closed: issues(first: $closed, states: CLOSED, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{
      nodes {{ {ISSUE_FIELDS} }}
    }}
  }}
}}"
    )
}

fn search_query() -> String {
    format!(
        "query($q: String!, $limit: Int!) {{
  search(query: $q, type: ISSUE, first: $limit) {{
    nodes {{ ... on Issue {{ {ISSUE_FIELDS} }} }}
  }}
}}"
    )
}

fn number_query() -> String {
    format!(
        "query($owner: String!, $name: String!, $number: Int!) {{
  repository(owner: $owner, name: $name) {{
    issue(number: $number) {{ {ISSUE_FIELDS} }}
  }}
}}"
    )
}

/// An issue in depth (`RawDetails`): what the details query asks for and
/// every change answers with.
pub(super) fn details_selection() -> String {
    format!(
        "{ISSUE_FIELDS}
      body
      latest: comments(last: 100) {{ nodes {{ author {{ login }} body createdAt url }} }}
      closedByPullRequestsReferences(first: 10, includeClosedPrs: true) {{
        nodes {{ number title state isDraft url }}
      }}
      {EDITING_FIELDS}"
    )
}

fn details_query() -> String {
    format!(
        "query($owner: String!, $name: String!, $number: Int!) {{
  repository(owner: $owner, name: $name) {{
    issue(number: $number) {{
      {}
    }}
  }}
}}",
        details_selection()
    )
}

/// `gh api graphql` in the repository, `{owner}`/`{repo}` filled in by `gh`
/// (in `-F` values, also inside a longer string).
pub(super) fn graphql(repo: &Path, query: &str, fields: &[String]) -> Result<Vec<u8>> {
    let mut args = vec!["api".to_string(), "graphql".into()];
    for field in fields {
        args.extend(["-F".into(), field.clone()]);
    }
    args.extend(["-f".into(), format!("query={query}")]);
    gh(repo, args)
}

const REPOSITORY_FIELDS: [&str; 2] = ["owner={owner}", "name={repo}"];

pub(super) fn repository_fields(more: impl IntoIterator<Item = String>) -> Vec<String> {
    REPOSITORY_FIELDS
        .iter()
        .map(|field| field.to_string())
        .chain(more)
        .collect()
}

/// Open issues (newest first) plus the most recently closed ones.
pub fn list_issues(
    repo: &Path,
    open_limit: usize,
    closed_limit: usize,
) -> Result<Vec<IssueSummary>> {
    // GraphQL takes at most 100 per page.
    let json = graphql(
        repo,
        &list_query(),
        &repository_fields([
            format!("open={}", open_limit.min(100)),
            format!("closed={}", closed_limit.min(100)),
        ]),
    )?;
    parse_list(&json)
}

/// GitHub's search over every issue of the repository (titles, bodies,
/// `label:x`, `author:x`…), most recently updated first unless the query
/// sorts itself.
pub fn search_issues(repo: &Path, query: &str, limit: usize) -> Result<Vec<IssueSummary>> {
    let sort = if query.contains("sort:") {
        ""
    } else {
        " sort:updated-desc"
    };
    let json = graphql(
        repo,
        &search_query(),
        &[
            format!("q=repo:{{owner}}/{{repo}} is:issue {query}{sort}"),
            format!("limit={}", limit.min(100)),
        ],
    )?;
    parse_search(&json)
}

/// One issue by number, in the list's shape. GitHub answers a pull
/// request's number (or none) with an error.
pub fn find_issue(repo: &Path, number: u64) -> Result<IssueSummary> {
    let json = graphql(
        repo,
        &number_query(),
        &repository_fields([format!("number={number}")]),
    )?;
    let response: Response<IssueRepository<RawIssue>> =
        serde_json::from_slice(&json).context("Invalid issue data from GitHub")?;
    response
        .data
        .and_then(|data| data.repository)
        .and_then(|repository| repository.issue)
        .map(RawIssue::into_summary)
        .with_context(|| format!("No issue #{number}"))
}

/// Everything the Issues tab shows about one issue.
pub fn issue_details(repo: &Path, number: u64) -> Result<IssueDetails> {
    let json = graphql(
        repo,
        &details_query(),
        &repository_fields([format!("number={number}")]),
    )?;
    parse_details(&json)
}

// ---- parsing ---------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct Response<T> {
    pub(super) data: Option<T>,
}

#[derive(Deserialize)]
struct IssueRepository<T> {
    repository: Option<RepositoryIssue<T>>,
}

#[derive(Deserialize)]
struct RepositoryIssue<T> {
    issue: Option<T>,
}

#[derive(Deserialize)]
struct ListData {
    repository: Option<ListRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListRepository {
    #[serde(default = "enabled")]
    has_issues_enabled: bool,
    #[serde(default)]
    open: Nodes<RawIssue>,
    #[serde(default)]
    closed: Nodes<RawIssue>,
}

fn enabled() -> bool {
    true
}

/// Search hits: issues, or `{}` for anything else.
#[derive(Deserialize)]
struct SearchData {
    search: Option<Nodes<serde_json::Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIssue {
    number: u64,
    title: String,
    #[serde(default)]
    state: String,
    state_reason: Option<String>,
    #[serde(default)]
    url: String,
    created_at: Option<String>,
    updated_at: Option<String>,
    closed_at: Option<String>,
    author: Option<Login>,
    #[serde(default)]
    labels: Nodes<RawLabel>,
    #[serde(default)]
    assignees: Nodes<Login>,
    milestone: Option<RawMilestone>,
    #[serde(default)]
    comments: Nodes<RawComment>,
}

#[derive(Deserialize)]
struct RawLabel {
    name: String,
    #[serde(default)]
    color: String,
}

#[derive(Deserialize)]
struct RawMilestone {
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDetails {
    #[serde(flatten)]
    issue: RawIssue,
    #[serde(default)]
    body: String,
    #[serde(default)]
    latest: Nodes<RawComment>,
    #[serde(default)]
    closed_by_pull_requests_references: Nodes<RawClosingPr>,
    #[serde(flatten)]
    editing: RawEditing,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawClosingPr {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    url: String,
}

impl RawIssue {
    fn into_summary(self) -> IssueSummary {
        IssueSummary {
            number: self.number,
            title: self.title,
            state: IssueState::parse(&self.state, self.state_reason.as_deref()),
            url: self.url,
            author: login(self.author),
            labels: self
                .labels
                .nodes
                .into_iter()
                .map(|label| IssueLabel {
                    name: label.name,
                    color: label.color,
                })
                .collect(),
            assignees: self.assignees.nodes.into_iter().map(|a| a.login).collect(),
            milestone: self.milestone.map(|m| m.title),
            comments: self.comments.total_count,
            created_at: time(self.created_at.as_deref()),
            updated_at: time(self.updated_at.as_deref()),
            closed_at: time(self.closed_at.as_deref()),
        }
    }
}

fn parse_list(json: &[u8]) -> Result<Vec<IssueSummary>> {
    let response: Response<ListData> =
        serde_json::from_slice(json).context("Invalid issue data from GitHub")?;
    let Some(repository) = response.data.and_then(|data| data.repository) else {
        bail!("GitHub returned no repository");
    };
    if !repository.has_issues_enabled {
        bail!("Issues are turned off for this repository on GitHub");
    }
    let mut issues: Vec<IssueSummary> = Vec::new();
    for raw in repository
        .open
        .nodes
        .into_iter()
        .chain(repository.closed.nodes)
    {
        if !issues.iter().any(|issue| issue.number == raw.number) {
            issues.push(raw.into_summary());
        }
    }
    Ok(issues)
}

fn parse_search(json: &[u8]) -> Result<Vec<IssueSummary>> {
    let response: Response<SearchData> =
        serde_json::from_slice(json).context("Invalid search results from GitHub")?;
    Ok(response
        .data
        .and_then(|data| data.search)
        .map(|search| search.nodes)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|node| serde_json::from_value::<RawIssue>(node).ok())
        .map(RawIssue::into_summary)
        .collect())
}

fn parse_details(json: &[u8]) -> Result<IssueDetails> {
    let response: Response<IssueRepository<RawDetails>> =
        serde_json::from_slice(json).context("Invalid issue data from GitHub")?;
    let Some(raw) = response
        .data
        .and_then(|data| data.repository)
        .and_then(|repository| repository.issue)
    else {
        bail!("GitHub returned no issue");
    };
    Ok(details_from_raw(raw))
}

/// An issue in depth as a mutation's payload holds it.
pub(super) fn parse_raw_details(issue: serde_json::Value) -> Result<IssueDetails> {
    let raw: RawDetails =
        serde_json::from_value(issue).context("Invalid issue data from GitHub")?;
    Ok(details_from_raw(raw))
}

fn details_from_raw(raw: RawDetails) -> IssueDetails {
    IssueDetails {
        body: raw.body,
        comments: raw
            .latest
            .nodes
            .into_iter()
            .map(RawComment::into_comment)
            .collect(),
        closing_prs: raw
            .closed_by_pull_requests_references
            .nodes
            .into_iter()
            .map(|pr| ClosingPr {
                number: pr.number,
                title: pr.title,
                state: match pr.state.as_str() {
                    "MERGED" => PrState::Merged,
                    "CLOSED" => PrState::Closed,
                    _ if pr.is_draft => PrState::Draft,
                    _ => PrState::Open,
                },
                url: pr.url,
            })
            .collect(),
        editing: raw.editing.into_editing(),
        issue: raw.issue.into_summary(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUE: &str = r#"{"number":27,"title":"Обновить базу","state":"CLOSED","stateReason":"NOT_PLANNED",
        "url":"https://github.com/owner/repo/issues/27","createdAt":"2026-11-15T16:56:36Z",
        "updatedAt":"2026-11-15T17:54:28Z","closedAt":"2026-11-15T17:54:28Z","author":null,
        "labels":{"nodes":[{"name":"bug","color":"d73a4a"}]},"assignees":{"nodes":[{"login":"alice"}]},
        "milestone":{"title":"v1"},"comments":{"totalCount":3}}"#;

    #[test]
    fn lists_open_then_closed_without_duplicates() {
        let json = format!(
            r#"{{"data":{{"repository":{{"hasIssuesEnabled":true,
            "open":{{"nodes":[{{"number":30,"title":"New","state":"OPEN","stateReason":null,"url":"u","author":{{"login":"bob"}},"comments":{{"totalCount":0}}}}]}},
            "closed":{{"nodes":[{ISSUE},{ISSUE}]}}}}}}}}"#
        );
        let issues = parse_list(json.as_bytes()).unwrap();
        assert_eq!(
            issues.iter().map(|i| i.number).collect::<Vec<_>>(),
            [30, 27]
        );
        assert_eq!(issues[0].state, IssueState::Open);
        assert!(issues[0].labels.is_empty() && issues[0].milestone.is_none());
        let closed = &issues[1];
        assert_eq!(closed.state, IssueState::NotPlanned);
        assert_eq!(closed.author, "ghost", "a deleted account");
        assert_eq!(closed.labels[0].color, "d73a4a");
        assert_eq!(closed.assignees, ["alice"]);
        assert_eq!(closed.milestone.as_deref(), Some("v1"));
        assert_eq!(closed.comments, 3);
        assert!(closed.closed_at.is_some());
    }

    #[test]
    fn issues_turned_off_are_an_error() {
        let json = br#"{"data":{"repository":{"hasIssuesEnabled":false,"open":{"nodes":[]},"closed":{"nodes":[]}}}}"#;
        assert!(parse_list(json).is_err());
    }

    #[test]
    fn search_keeps_only_issues() {
        let json = format!(r#"{{"data":{{"search":{{"nodes":[{ISSUE},{{}}]}}}}}}"#);
        let issues = parse_search(json.as_bytes()).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].title, "Обновить базу");
    }

    #[test]
    fn details_carry_body_comments_and_closing_prs() {
        let json = format!(
            r#"{{"data":{{"repository":{{"issue":{{{fields},"body":"Steps",
            "latest":{{"nodes":[{{"author":{{"login":"carol"}},"body":"Same here","createdAt":"2026-11-16T00:00:00Z","url":"c"}}]}},
            "closedByPullRequestsReferences":{{"nodes":[
              {{"number":31,"title":"Fix","state":"MERGED","isDraft":false,"url":"p"}},
              {{"number":32,"title":"Try","state":"OPEN","isDraft":true,"url":"q"}}]}}}}}}}}}}"#,
            fields = ISSUE
                .trim()
                .strip_prefix('{')
                .and_then(|fields| fields.strip_suffix('}'))
                .unwrap()
        );
        let details = parse_details(json.as_bytes()).unwrap();
        assert_eq!(details.issue.number, 27);
        assert_eq!(details.body, "Steps");
        assert_eq!(details.comments[0].author, "carol");
        assert_eq!(details.issue.comments, 3, "the count covers every comment");
        assert_eq!(
            details
                .closing_prs
                .iter()
                .map(|pr| pr.state)
                .collect::<Vec<_>>(),
            [PrState::Merged, PrState::Draft]
        );
    }

    #[test]
    fn closed_issues_say_why() {
        assert_eq!(
            IssueState::parse("OPEN", Some("REOPENED")),
            IssueState::Open
        );
        assert_eq!(
            IssueState::parse("CLOSED", Some("COMPLETED")),
            IssueState::Completed
        );
        assert_eq!(IssueState::parse("CLOSED", None), IssueState::Completed);
        assert_eq!(
            IssueState::parse("CLOSED", Some("DUPLICATE")),
            IssueState::Duplicate
        );
    }
}
