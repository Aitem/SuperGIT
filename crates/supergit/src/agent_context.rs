//! Bounded, inspectable snapshots attached to an explicitly chosen conversation.

use gpui_kit::component::diff::DiffFile;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

pub const MAX_ATTACHMENTS: usize = 5;
pub const MAX_BYTES: usize = 16 * 1024;
pub const CONTEXT_MARKER: &str = "\n\nAttached context snapshots:\n";

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    #[default]
    Diff,
    ReviewThread,
    CheckDiagnostics,
    Issue,
}

impl AttachmentKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Diff => "diff snapshot",
            Self::ReviewThread => "GitHub review thread",
            Self::CheckDiagnostics => "GitHub check diagnostics",
            Self::Issue => "GitHub issue",
        }
    }

    /// What the prompt calls an attachment's `path` and `comparison`.
    fn field_names(self) -> (&'static str, &'static str) {
        match self {
            Self::Issue => ("Issue", "Link"),
            Self::Diff | Self::ReviewThread | Self::CheckDiagnostics => ("File", "Comparison"),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Attachment {
    pub kind: AttachmentKind,
    pub worktree: PathBuf,
    pub path: String,
    pub comparison: String,
    pub selection: String,
    pub body: String,
    pub truncated: bool,
    pub unavailable: bool,
}

impl Attachment {
    pub fn validate_destination(
        &self,
        worktree: &std::path::Path,
        cwd: &std::path::Path,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.worktree == worktree && cwd.starts_with(worktree),
            "This conversation runs in {}. Use Ask agent in new conversation for this worktree.",
            cwd.display()
        );
        Ok(())
    }
    pub fn bounded(mut self) -> Self {
        if self.body.len() > MAX_BYTES {
            let mut end = MAX_BYTES;
            while !self.body.is_char_boundary(end) {
                end -= 1;
            }
            self.body.truncate(end);
            self.truncated = true;
        }
        self
    }

    pub fn prompt(&self) -> String {
        let (path, comparison) = self.kind.field_names();
        format!(
            "Attached {}\nWorktree: {}\n{path}: {}\n{comparison}: {}\nSelection: {}{}{}\n\n{}\nEnd of attached snapshot\n",
            self.kind.label(),
            self.worktree.display(),
            self.path,
            self.comparison,
            self.selection,
            if self.truncated { " · truncated" } else { "" },
            if self.unavailable {
                " · content unavailable (metadata only)"
            } else {
                ""
            },
            self.body
        )
    }
}

/// Keep the historical hunk and the discussion together, pinned to the PR head.
pub fn review_attachment(
    worktree: PathBuf,
    pr: &sg_github::PullRequest,
    thread: &sg_github::ReviewThread,
) -> Attachment {
    use std::fmt::Write as _;

    let selection = match (thread.outdated, thread.line) {
        (true, Some(line)) => format!("Outdated review thread · original line {line}"),
        (false, Some(line)) => format!("Review thread · line {line}"),
        (_, None) => "Review thread".into(),
    };
    let mut body = format!("PR #{} · {}\n{}\n", pr.number, pr.title, pr.url);
    if !pr.head_oid.is_empty() {
        let _ = writeln!(body, "PR head {}", pr.head_oid);
    }
    if thread.resolved {
        let _ = writeln!(body, "Review thread is resolved");
    }
    if thread.outdated {
        let _ = writeln!(body, "This hunk is from an older version of the PR");
    }
    for comment in thread.comments.iter().take(1) {
        let _ = writeln!(
            body,
            "\n@{} · {}\n{}",
            comment.author, comment.url, comment.body
        );
    }
    if !thread.diff_hunk.is_empty() {
        let _ = writeln!(body, "\nHunk from the first comment\n{}", thread.diff_hunk);
    }
    for comment in thread.comments.iter().skip(1) {
        let _ = writeln!(
            body,
            "\n@{} · {}\n{}",
            comment.author, comment.url, comment.body
        );
    }
    Attachment {
        kind: AttachmentKind::ReviewThread,
        worktree,
        path: thread.path.clone(),
        comparison: format!(
            "PR #{} · {} → {}",
            pr.number, pr.head_branch, pr.base_branch
        ),
        selection,
        body,
        ..Default::default()
    }
    .bounded()
}

/// An issue as an agent needs it to work on it: what it asks, where it
/// stands, which pull requests close it and what was said since (the
/// description first: a long issue loses its last comments, not its ask).
pub fn issue_attachment(worktree: PathBuf, details: &sg_github::IssueDetails) -> Attachment {
    use std::fmt::Write as _;

    let issue = &details.issue;
    let mut body = format!(
        "#{} · {}\n{}\nState: {} · opened by @{}\n",
        issue.number,
        issue.title,
        issue.url,
        issue.state.label(),
        issue.author
    );
    if !issue.labels.is_empty() {
        let labels: Vec<&str> = issue.labels.iter().map(|l| l.name.as_str()).collect();
        let _ = writeln!(body, "Labels: {}", labels.join(", "));
    }
    if !issue.assignees.is_empty() {
        let _ = writeln!(body, "Assignees: @{}", issue.assignees.join(", @"));
    }
    if let Some(milestone) = &issue.milestone {
        let _ = writeln!(body, "Milestone: {milestone}");
    }
    if !details.closing_prs.is_empty() {
        let _ = writeln!(body, "\nPull requests that close it:");
        for pr in &details.closing_prs {
            let _ = writeln!(
                body,
                "#{} {} · {} · {}",
                pr.number,
                pr.state.label(),
                pr.title,
                pr.url
            );
        }
    }
    let description = visible_markdown(&details.body);
    let _ = writeln!(
        body,
        "\nDescription\n{}",
        if description.is_empty() {
            "(none)"
        } else {
            &description
        }
    );
    for comment in &details.comments {
        let _ = writeln!(
            body,
            "\n@{} · {}\n{}",
            comment.author,
            comment.url,
            visible_markdown(&comment.body)
        );
    }
    let shown = details.comments.len() as u64;
    let total = issue.comments.max(shown);
    let plural = if total == 1 { "" } else { "s" };
    Attachment {
        kind: AttachmentKind::Issue,
        worktree,
        path: format!("#{} {}", issue.number, issue.title),
        comparison: issue.url.clone(),
        selection: match (shown, total) {
            (0, 0) => "Description".into(),
            (0, _) => format!("Description; {total} comment{plural} on GitHub"),
            _ if shown == total => format!("Description and {total} comment{plural}"),
            _ => format!("Description and the latest {shown} of {total} comments"),
        },
        body,
        ..Default::default()
    }
    .bounded()
}

/// GitHub bodies carry template comments (`<!-- … -->`) the page hides.
pub fn visible_markdown(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Match parsed paths rather than splitting a quoted Git filename by spaces.
pub fn file_patch<'a>(patch: &'a str, path: &str) -> Option<&'a str> {
    blocks(patch).find_map(|range| {
        let block = &patch[range];
        let files = DiffFile::parse(block).ok()?;
        files
            .iter()
            .any(|file| file.path().as_ref() == path)
            .then_some(block)
    })
}

/// Where `file_patch` finds each path, for patches asked about repeatedly:
/// parsing every block per question is slow on large patches.
pub fn file_blocks(patch: &str) -> HashMap<String, Range<usize>> {
    let mut found = HashMap::new();
    for range in blocks(patch) {
        for file in DiffFile::parse(&patch[range.clone()]).into_iter().flatten() {
            found
                .entry(file.path().to_string())
                .or_insert_with(|| range.clone());
        }
    }
    found
}

/// Each `diff --git` block of `patch` (text before the first one included).
fn blocks(patch: &str) -> impl Iterator<Item = Range<usize>> {
    let mut starts = vec![0];
    starts.extend(
        patch
            .match_indices("\ndiff --git ")
            .map(|(offset, _)| offset + 1),
    );
    starts.push(patch.len());
    (0..starts.len() - 1).map(move |ix| starts[ix]..starts[ix + 1])
}

pub use sg_git::hunk_patch;

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "diff --git a/deleted.txt b/deleted.txt\ndeleted file mode 100644\n--- a/deleted.txt\n+++ /dev/null\n@@ -10,2 +9,0 @@\n-old one\n-old two\ndiff --git a/other.txt b/other.txt\n--- a/other.txt\n+++ b/other.txt\n@@ -1 +1 @@\n-before\n+after\n@@ -20 +20 @@\n-old\n+new\n";

    #[test]
    fn deleted_file_original_hunk_and_modified_hunk_keep_their_own_content() {
        let deleted = file_patch(PATCH, "deleted.txt").unwrap();
        assert!(hunk_patch(deleted, true, 11).unwrap().contains("-old two"));
        assert!(hunk_patch(deleted, false, 11).is_none());
        assert!(hunk_patch(deleted, false, 9).is_none());
        let other = file_patch(PATCH, "other.txt").unwrap();
        let last = hunk_patch(other, false, 20).unwrap();
        assert!(last.contains("+new"));
        assert!(!last.contains("+after"));
        assert!(file_patch(PATCH, "stale-selection.txt").is_none());
        let blocks = file_blocks(PATCH);
        for path in ["deleted.txt", "other.txt"] {
            assert_eq!(Some(&PATCH[blocks[path].clone()]), file_patch(PATCH, path));
        }
        assert_eq!(blocks.len(), 2);
    }

    #[test]
    fn context_is_bounded_without_splitting_unicode_and_names_its_worktree() {
        let item = Attachment {
            worktree: "/work/task-a".into(),
            path: "file.txt".into(),
            body: "界".repeat(MAX_BYTES),
            ..Default::default()
        }
        .bounded();
        assert!(item.truncated);
        assert!(item.body.len() <= MAX_BYTES);
        assert!(item.prompt().contains("/work/task-a"));
        assert!(item.prompt().contains("truncated"));
    }

    #[test]
    fn a_review_attachment_keeps_the_historical_line_and_discussion() {
        let pr = sg_github::PullRequest {
            created_at: None,
            merged_at: None,
            number: 28,
            title: "Cache workspace reads".into(),
            head_branch: "feat/cache".into(),
            head_oid: "abcdef".into(),
            head_repository: Some("demo/harbor".into()),
            base_branch: "main".into(),
            state: sg_github::PrState::Open,
            url: "https://github.com/demo/harbor/pull/28".into(),
            author: "maya".into(),
            review_decision: String::new(),
            checks: Default::default(),
            additions: 1,
            deletions: 0,
            updated_at: String::new(),
        };
        let thread = sg_github::ReviewThread {
            id: "thread-1".into(),
            path: "src/cache.ts".into(),
            line: Some(22),
            resolved: false,
            outdated: true,
            permissions: Default::default(),
            side: sg_github::ReviewSide::Modified,
            diff_hunk: "@@ -22 +22 @@\n-read()\n+readWithExpiry()".into(),
            comments: vec![sg_github::Comment {
                author: "alex".into(),
                body: "Handle expiry at the boundary.".into(),
                created_at: None,
                url: "https://github.com/demo/harbor/pull/28#discussion_r1".into(),
            }],
        };
        let attachment = review_attachment("/repo/cache".into(), &pr, &thread);
        let prompt = attachment.prompt();
        assert!(prompt.contains("Attached GitHub review thread"));
        assert!(prompt.contains("original line 22"));
        assert!(prompt.contains("PR head abcdef"));
        assert!(prompt.contains("Handle expiry at the boundary"));
        assert!(prompt.contains("+readWithExpiry()"));
        assert!(
            attachment
                .validate_destination(
                    std::path::Path::new("/repo/other"),
                    std::path::Path::new("/repo/other")
                )
                .is_err()
        );
        let old: Attachment =
            serde_json::from_str(r#"{"path":"old.txt","body":"legacy"}"#).unwrap();
        assert!(old.prompt().starts_with("Attached diff snapshot"));
    }

    #[test]
    fn an_issue_attachment_carries_the_ask_its_state_and_discussion() {
        let details = sg_github::IssueDetails {
            issue: sg_github::IssueSummary {
                number: 42,
                title: "Статус не обновляется".into(),
                state: sg_github::IssueState::Open,
                url: "https://github.com/demo/harbor/issues/42".into(),
                author: "maya".into(),
                labels: vec![sg_github::IssueLabel {
                    name: "bug".into(),
                    color: "d73a4a".into(),
                }],
                assignees: vec!["alex".into()],
                milestone: Some("v1".into()),
                comments: 3,
                created_at: None,
                updated_at: None,
                closed_at: None,
            },
            body: "<!-- template -->Steps to reproduce".into(),
            comments: vec![sg_github::Comment {
                author: "alex".into(),
                body: "Same on Linux".into(),
                created_at: None,
                url: "https://github.com/demo/harbor/issues/42#issuecomment-1".into(),
            }],
            closing_prs: vec![sg_github::ClosingPr {
                number: 43,
                title: "Refresh status".into(),
                state: sg_github::PrState::Draft,
                url: "https://github.com/demo/harbor/pull/43".into(),
            }],
            editing: Default::default(),
        };
        let attachment = issue_attachment("/repo/status".into(), &details);
        assert_eq!(attachment.path, "#42 Статус не обновляется");
        assert_eq!(
            attachment.selection,
            "Description and the latest 1 of 3 comments"
        );
        let prompt = attachment.prompt();
        assert!(prompt.starts_with("Attached GitHub issue\nWorktree: /repo/status\nIssue: #42"));
        assert!(prompt.contains("Link: https://github.com/demo/harbor/issues/42\n"));
        for part in [
            "State: open · opened by @maya",
            "Labels: bug",
            "Assignees: @alex",
            "Milestone: v1",
            "#43 draft · Refresh status",
            "Description\nSteps to reproduce",
            "@alex · https://github.com/demo/harbor/issues/42#issuecomment-1\nSame on Linux",
        ] {
            assert!(prompt.contains(part), "{part}");
        }
        assert!(!prompt.contains("template"));
    }

    #[test]
    fn snapshots_cannot_follow_navigation_into_another_worktree_or_session_cwd() {
        let item = Attachment {
            worktree: "/repo/task-a".into(),
            ..Default::default()
        };
        assert!(
            item.validate_destination(
                std::path::Path::new("/repo/task-a"),
                std::path::Path::new("/repo/task-a/src")
            )
            .is_ok()
        );
        assert!(
            item.validate_destination(
                std::path::Path::new("/repo/task-b"),
                std::path::Path::new("/repo/task-b")
            )
            .is_err()
        );
        assert!(
            item.validate_destination(
                std::path::Path::new("/repo/task-a"),
                std::path::Path::new("/repo/task-a-other")
            )
            .is_err()
        );
    }
}
