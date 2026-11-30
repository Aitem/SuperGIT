//! Changing an issue: its title, description, labels, assignees,
//! milestone, type and state, and commenting on it. Each change is one
//! GraphQL document whose answer is the issue in depth again
//! (`IssueDetails`), so the tab shows GitHub's result without asking twice.

use std::path::Path;

use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use super::list::{
    IssueDetails, Response, details_selection, graphql, parse_raw_details, repository_fields,
};
use crate::details::Nodes;
use crate::gh_with_input;

/// Something an issue's field can be set to: a label, a person, a
/// milestone or an issue type.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    /// GitHub's node id: what the mutations take.
    pub id: String,
    /// A label's, milestone's or type's name; a person's login.
    pub name: String,
    /// A label's six hex digits, or a type's color name (`RED`, `BLUE`…);
    /// empty for the rest.
    pub color: String,
    /// A label's or type's description, a person's full name, a
    /// milestone's due date (`2026-12-01`); may be empty.
    pub detail: String,
}

/// What the viewer may change on an issue, as GitHub says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IssuePermissions {
    /// The title and the description.
    pub update: bool,
    pub close: bool,
    pub reopen: bool,
    pub label: bool,
    pub assign: bool,
    pub milestone: bool,
    pub issue_type: bool,
}

/// What changing an issue needs beyond what the tab shows: node ids of the
/// issue and of its current values, and the viewer's permissions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueEditing {
    pub id: String,
    pub labels: Vec<Choice>,
    pub assignees: Vec<Choice>,
    pub milestone: Option<Choice>,
    pub issue_type: Option<Choice>,
    pub can: IssuePermissions,
    /// Only collaborators may comment.
    pub locked: bool,
}

/// What an issue's fields can be set to in its repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueOptions {
    pub labels: Vec<Choice>,
    /// People the issue can be assigned to.
    pub assignees: Vec<Choice>,
    /// Open milestones, the next due first.
    pub milestones: Vec<Choice>,
    /// Issue types (empty where the owner has none).
    pub types: Vec<Choice>,
}

/// Why an issue is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    Completed,
    NotPlanned,
}

impl CloseReason {
    fn graphql(self) -> &'static str {
        match self {
            Self::Completed => "COMPLETED",
            Self::NotPlanned => "NOT_PLANNED",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateChange {
    Close(CloseReason),
    Reopen,
}

/// One change to an issue. Ids are GitHub node ids (`Choice::id`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueChange {
    Title(String),
    Body(String),
    /// Labels added and removed; the others stay as they are.
    Labels {
        add: Vec<String>,
        remove: Vec<String>,
    },
    /// People assigned and unassigned; the others stay as they are.
    Assignees {
        add: Vec<String>,
        remove: Vec<String>,
    },
    /// `None` takes the milestone away.
    Milestone(Option<String>),
    /// `None` takes the type away.
    IssueType(Option<String>),
    State(StateChange),
    /// A comment, then (optionally) a state change, in that order.
    Comment(String, Option<StateChange>),
}

const OPTIONS_QUERY: &str = "query($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    labels(first: 100, orderBy: {field: NAME, direction: ASC}) {
      nodes { id name color description }
    }
    assignableUsers(first: 100) { nodes { id login name } }
    milestones(first: 100, states: OPEN, orderBy: {field: DUE_DATE, direction: ASC}) {
      nodes { id title dueOn }
    }
    issueTypes(first: 25) { nodes { id name color description isEnabled } }
  }
}";

/// The repository's labels, assignable people, open milestones and issue
/// types (the first 100 of each).
pub fn issue_options(repo: &Path) -> Result<IssueOptions> {
    let json = graphql(repo, OPTIONS_QUERY, &repository_fields([]))?;
    parse_options(&json)
}

/// Make `change` to the issue with node id `id`; GitHub's answer is the
/// issue as it is now.
pub fn change_issue(repo: &Path, id: &str, change: &IssueChange) -> Result<IssueDetails> {
    ensure!(!id.is_empty(), "The issue's GitHub id is missing");
    let (query, variables, last) = mutation(id, change)?;
    let request = serde_json::to_vec(&json!({"query": query, "variables": variables}))?;
    let output = gh_with_input(repo, ["api", "graphql", "--input", "-"], Some(&request))?;
    parse_changed(&output, last)
}

// ---- the mutation document ---------------------------------------------------

/// One mutation field: `alias: name(input: {…})`, and where its payload
/// holds the issue (`issue`, `subject`, `labelable`, `assignable`).
struct Step {
    alias: &'static str,
    name: &'static str,
    input: String,
    payload: &'static str,
}

impl Step {
    fn new(alias: &'static str, name: &'static str, input: &str, payload: &'static str) -> Self {
        Self {
            alias,
            name,
            input: input.to_string(),
            payload,
        }
    }
}

fn state_step(state: StateChange) -> Step {
    match state {
        StateChange::Close(_) => Step::new(
            "state",
            "closeIssue",
            "issueId: $id, stateReason: $reason",
            "issue",
        ),
        StateChange::Reopen => Step::new("state", "reopenIssue", "issueId: $id", "issue"),
    }
}

/// The document, its variables, and the alias and payload field of the
/// step whose answer is the issue (the last one).
fn mutation(
    id: &str,
    change: &IssueChange,
) -> Result<(String, Value, (&'static str, &'static str))> {
    let mut variables = json!({ "id": id });
    let mut declared = vec!["$id: ID!"];
    let mut steps = Vec::new();
    let mut close_reason = None;
    match change {
        IssueChange::Title(title) => {
            ensure!(!title.trim().is_empty(), "Give the issue a title");
            variables["title"] = json!(title);
            declared.push("$title: String!");
            steps.push(Step::new(
                "edit",
                "updateIssue",
                "id: $id, title: $title",
                "issue",
            ));
        }
        IssueChange::Body(body) => {
            variables["body"] = json!(body);
            declared.push("$body: String!");
            steps.push(Step::new(
                "edit",
                "updateIssue",
                "id: $id, body: $body",
                "issue",
            ));
        }
        IssueChange::Labels { add, remove } => {
            ensure!(!add.is_empty() || !remove.is_empty(), "No labels changed");
            if !remove.is_empty() {
                variables["remove"] = json!(remove);
                declared.push("$remove: [ID!]!");
                steps.push(Step::new(
                    "remove",
                    "removeLabelsFromLabelable",
                    "labelableId: $id, labelIds: $remove",
                    "labelable",
                ));
            }
            if !add.is_empty() {
                variables["add"] = json!(add);
                declared.push("$add: [ID!]!");
                steps.push(Step::new(
                    "add",
                    "addLabelsToLabelable",
                    "labelableId: $id, labelIds: $add",
                    "labelable",
                ));
            }
        }
        IssueChange::Assignees { add, remove } => {
            ensure!(
                !add.is_empty() || !remove.is_empty(),
                "No assignees changed"
            );
            if !remove.is_empty() {
                variables["remove"] = json!(remove);
                declared.push("$remove: [ID!]!");
                steps.push(Step::new(
                    "remove",
                    "removeAssigneesFromAssignable",
                    "assignableId: $id, assigneeIds: $remove",
                    "assignable",
                ));
            }
            if !add.is_empty() {
                variables["add"] = json!(add);
                declared.push("$add: [ID!]!");
                steps.push(Step::new(
                    "add",
                    "addAssigneesToAssignable",
                    "assignableId: $id, assigneeIds: $add",
                    "assignable",
                ));
            }
        }
        IssueChange::Milestone(milestone) => {
            variables["milestone"] = json!(milestone);
            declared.push("$milestone: ID");
            steps.push(Step::new(
                "edit",
                "updateIssue",
                "id: $id, milestoneId: $milestone",
                "issue",
            ));
        }
        IssueChange::IssueType(issue_type) => {
            variables["type"] = json!(issue_type);
            declared.push("$type: ID");
            steps.push(Step::new(
                "edit",
                "updateIssueIssueType",
                "issueId: $id, issueTypeId: $type",
                "issue",
            ));
        }
        IssueChange::State(state) => {
            if let StateChange::Close(reason) = state {
                close_reason = Some(*reason);
            }
            steps.push(state_step(*state));
        }
        IssueChange::Comment(body, state) => {
            ensure!(!body.trim().is_empty(), "Write a comment first");
            variables["comment"] = json!(body);
            declared.push("$comment: String!");
            steps.push(Step::new(
                "comment",
                "addComment",
                "subjectId: $id, body: $comment",
                "subject",
            ));
            if let Some(state) = state {
                if let StateChange::Close(reason) = state {
                    close_reason = Some(*reason);
                }
                steps.push(state_step(*state));
            }
        }
    }
    if let Some(reason) = close_reason {
        variables["reason"] = json!(reason.graphql());
        declared.push("$reason: IssueClosedStateReason!");
    }
    let Some(last) = steps.last().map(|step| (step.alias, step.payload)) else {
        bail!("Nothing to change");
    };
    let details = details_selection();
    let fields: Vec<String> = steps
        .iter()
        .map(|step| {
            // Mutations run in order; the last one answers with the issue.
            let selection = if (step.alias, step.payload) == last {
                format!("{} {{ ... on Issue {{ {details} }} }}", step.payload)
            } else {
                "clientMutationId".to_string()
            };
            format!(
                "{}: {}(input: {{{}}}) {{ {selection} }}",
                step.alias, step.name, step.input
            )
        })
        .collect();
    let query = format!(
        "mutation({}) {{\n  {}\n}}",
        declared.join(", "),
        fields.join("\n  ")
    );
    Ok((query, variables, last))
}

// ---- parsing -----------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOptions {
    #[serde(default)]
    labels: Nodes<RawLabelChoice>,
    #[serde(default)]
    assignable_users: Nodes<RawUser>,
    #[serde(default)]
    milestones: Nodes<RawMilestone>,
    #[serde(default)]
    issue_types: Option<Nodes<RawIssueType>>,
}

#[derive(Deserialize)]
struct OptionsData {
    repository: Option<RawOptions>,
}

#[derive(Deserialize)]
pub(super) struct RawLabelChoice {
    id: String,
    name: String,
    #[serde(default)]
    color: String,
    description: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct RawUser {
    id: String,
    login: String,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawMilestone {
    id: String,
    title: String,
    due_on: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawIssueType {
    id: String,
    name: String,
    #[serde(default)]
    color: String,
    description: Option<String>,
    #[serde(default = "enabled")]
    is_enabled: bool,
}

fn enabled() -> bool {
    true
}

impl RawLabelChoice {
    pub(super) fn into_choice(self) -> Choice {
        Choice {
            id: self.id,
            name: self.name,
            color: self.color,
            detail: self.description.unwrap_or_default(),
        }
    }
}

impl RawUser {
    pub(super) fn into_choice(self) -> Choice {
        Choice {
            id: self.id,
            name: self.login,
            color: String::new(),
            detail: self.name.unwrap_or_default(),
        }
    }
}

impl RawMilestone {
    pub(super) fn into_choice(self) -> Choice {
        Choice {
            id: self.id,
            name: self.title,
            color: String::new(),
            // `2026-12-01T00:00:00Z` → the date.
            detail: self
                .due_on
                .map(|due| due.chars().take(10).collect())
                .unwrap_or_default(),
        }
    }
}

impl RawIssueType {
    pub(super) fn into_choice(self) -> Choice {
        Choice {
            id: self.id,
            name: self.name,
            color: self.color,
            detail: self.description.unwrap_or_default(),
        }
    }
}

/// The viewer's permissions and the ids `IssueEditing` holds, as the
/// details query and every mutation select them.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct RawEditing {
    id: String,
    locked: bool,
    viewer_can_update: bool,
    viewer_can_close: bool,
    viewer_can_reopen: bool,
    viewer_can_label: bool,
    viewer_can_assign: bool,
    viewer_can_set_milestone: bool,
    viewer_can_type: bool,
    edit_labels: Nodes<RawLabelChoice>,
    edit_assignees: Nodes<RawUser>,
    edit_milestone: Option<RawMilestone>,
    issue_type: Option<RawIssueType>,
}

/// What `RawEditing` reads, inside an issue's selection.
pub(super) const EDITING_FIELDS: &str = "id locked viewerCanUpdate viewerCanClose viewerCanReopen
  viewerCanLabel viewerCanAssign viewerCanSetMilestone viewerCanType
  editLabels: labels(first: 100) { nodes { id name color description } }
  editAssignees: assignees(first: 20) { nodes { id login name } }
  editMilestone: milestone { id title dueOn }
  issueType { id name color description }";

impl RawEditing {
    pub(super) fn into_editing(self) -> IssueEditing {
        IssueEditing {
            id: self.id,
            labels: self
                .edit_labels
                .nodes
                .into_iter()
                .map(RawLabelChoice::into_choice)
                .collect(),
            assignees: self
                .edit_assignees
                .nodes
                .into_iter()
                .map(RawUser::into_choice)
                .collect(),
            milestone: self.edit_milestone.map(RawMilestone::into_choice),
            issue_type: self.issue_type.map(RawIssueType::into_choice),
            can: IssuePermissions {
                update: self.viewer_can_update,
                close: self.viewer_can_close,
                reopen: self.viewer_can_reopen,
                label: self.viewer_can_label,
                assign: self.viewer_can_assign,
                milestone: self.viewer_can_set_milestone,
                issue_type: self.viewer_can_type,
            },
            locked: self.locked,
        }
    }
}

fn parse_options(json: &[u8]) -> Result<IssueOptions> {
    let response: Response<OptionsData> =
        serde_json::from_slice(json).context("Invalid repository data from GitHub")?;
    let Some(raw) = response.data.and_then(|data| data.repository) else {
        bail!("GitHub returned no repository");
    };
    Ok(IssueOptions {
        labels: raw
            .labels
            .nodes
            .into_iter()
            .map(RawLabelChoice::into_choice)
            .collect(),
        assignees: raw
            .assignable_users
            .nodes
            .into_iter()
            .map(RawUser::into_choice)
            .collect(),
        milestones: raw
            .milestones
            .nodes
            .into_iter()
            .map(RawMilestone::into_choice)
            .collect(),
        types: raw
            .issue_types
            .map(|types| types.nodes)
            .unwrap_or_default()
            .into_iter()
            .filter(|issue_type| issue_type.is_enabled)
            .map(RawIssueType::into_choice)
            .collect(),
    })
}

/// The issue from the last step's payload; GitHub's first error otherwise.
fn parse_changed(output: &[u8], (alias, payload): (&str, &str)) -> Result<IssueDetails> {
    let mut response: Value = serde_json::from_slice(output).context("Invalid GitHub response")?;
    if let Some(error) = response
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|errors| errors.first())
    {
        bail!(
            "{}",
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("GitHub refused the change")
        );
    }
    let issue = response
        .get_mut("data")
        .and_then(|data| data.get_mut(alias))
        .and_then(|step| step.get_mut(payload))
        .filter(|issue| !issue.is_null())
        .map(Value::take)
        .context("GitHub did not return the changed issue")?;
    parse_raw_details(issue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_keep_enabled_types_and_due_dates() {
        let json = br#"{"data":{"repository":{
            "labels":{"nodes":[{"id":"L1","name":"bug","color":"d73a4a","description":null}]},
            "assignableUsers":{"nodes":[{"id":"U1","login":"alice","name":"Alice A"}]},
            "milestones":{"nodes":[{"id":"M1","title":"v1","dueOn":"2026-12-01T00:00:00Z"}]},
            "issueTypes":{"nodes":[{"id":"T1","name":"Bug","color":"RED","description":"Oops","isEnabled":true},
                                   {"id":"T2","name":"Old","color":"GRAY","description":null,"isEnabled":false}]}}}}"#;
        let options = parse_options(json).unwrap();
        assert_eq!(options.labels[0].color, "d73a4a");
        assert_eq!(options.assignees[0].name, "alice");
        assert_eq!(options.assignees[0].detail, "Alice A");
        assert_eq!(options.milestones[0].detail, "2026-12-01");
        assert_eq!(
            options
                .types
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["T1"]
        );
        let none = br#"{"data":{"repository":{"labels":{"nodes":[]},"assignableUsers":{"nodes":[]},
            "milestones":{"nodes":[]},"issueTypes":null}}}"#;
        assert!(parse_options(none).unwrap().types.is_empty());
    }

    #[test]
    fn labels_are_removed_then_added_and_the_last_step_answers() {
        let change = IssueChange::Labels {
            add: vec!["L2".into()],
            remove: vec!["L1".into()],
        };
        let (query, variables, last) = mutation("I1", &change).unwrap();
        assert_eq!(last, ("add", "labelable"));
        let remove = query.find("remove: removeLabelsFromLabelable").unwrap();
        let add = query.find("add: addLabelsToLabelable").unwrap();
        assert!(remove < add);
        assert!(query.contains("$remove: [ID!]!") && query.contains("$add: [ID!]!"));
        assert!(
            query[..add].contains("{ clientMutationId }"),
            "only the last step selects the issue"
        );
        assert!(query[add..].contains("labelable { ... on Issue {"));
        assert_eq!(variables["id"], "I1");
        assert_eq!(variables["remove"], json!(["L1"]));

        let only_add = IssueChange::Assignees {
            add: vec!["U1".into()],
            remove: Vec::new(),
        };
        let (query, _, last) = mutation("I1", &only_add).unwrap();
        assert_eq!(last, ("add", "assignable"));
        assert!(!query.contains("$remove"));
        assert!(
            mutation(
                "I1",
                &IssueChange::Labels {
                    add: Vec::new(),
                    remove: Vec::new()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn closing_says_why_and_a_comment_comes_first() {
        let (query, variables, last) = mutation(
            "I1",
            &IssueChange::Comment(
                "Won't do".into(),
                Some(StateChange::Close(CloseReason::NotPlanned)),
            ),
        )
        .unwrap();
        assert_eq!(last, ("state", "issue"));
        assert!(query.find("addComment").unwrap() < query.find("closeIssue").unwrap());
        assert!(query.contains("$reason: IssueClosedStateReason!"));
        assert_eq!(variables["reason"], "NOT_PLANNED");
        assert_eq!(variables["comment"], "Won't do");

        let (query, variables, last) =
            mutation("I1", &IssueChange::State(StateChange::Reopen)).unwrap();
        assert_eq!(last, ("state", "issue"));
        assert!(query.contains("reopenIssue") && !query.contains("$reason"));
        assert!(variables.get("reason").is_none());

        let (_, variables, last) =
            mutation("I1", &IssueChange::Comment("Thanks".into(), None)).unwrap();
        assert_eq!(last, ("comment", "subject"));
        assert!(variables.get("reason").is_none());
        assert!(mutation("I1", &IssueChange::Comment("  ".into(), None)).is_err());
        assert!(mutation("I1", &IssueChange::Title(" ".into())).is_err());
    }

    #[test]
    fn milestones_and_types_can_be_taken_away() {
        let (query, variables, _) = mutation("I1", &IssueChange::Milestone(None)).unwrap();
        assert!(query.contains("$milestone: ID)") || query.contains("$milestone: ID,"));
        assert!(variables["milestone"].is_null());
        let (query, variables, _) =
            mutation("I1", &IssueChange::IssueType(Some("T1".into()))).unwrap();
        assert!(query.contains("updateIssueIssueType(input: {issueId: $id, issueTypeId: $type})"));
        assert_eq!(variables["type"], "T1");
    }

    #[test]
    fn changed_issue_comes_from_the_last_payload() {
        let refused = br#"{"errors":[{"message":"Resource not accessible by integration"}]}"#;
        assert!(
            parse_changed(refused, ("edit", "issue"))
                .unwrap_err()
                .to_string()
                .contains("not accessible")
        );
        let empty = br#"{"data":{"edit":{"issue":null}}}"#;
        assert!(parse_changed(empty, ("edit", "issue")).is_err());
        let answer = br#"{"data":{"edit":{"issue":{"number":7,"title":"New title","state":"OPEN",
            "stateReason":null,"url":"u","author":{"login":"bob"},"comments":{"totalCount":0},
            "body":"Text","id":"I7","viewerCanUpdate":true,"viewerCanClose":true,
            "editLabels":{"nodes":[{"id":"L1","name":"bug","color":"d73a4a","description":null}]},
            "editMilestone":{"id":"M1","title":"v1","dueOn":null},
            "issueType":{"id":"T1","name":"Bug","color":"RED","description":null}}}}}"#;
        let details = parse_changed(answer, ("edit", "issue")).unwrap();
        assert_eq!(details.issue.title, "New title");
        assert_eq!(details.body, "Text");
        assert_eq!(details.editing.id, "I7");
        assert!(details.editing.can.update && details.editing.can.close);
        assert!(!details.editing.can.label);
        assert_eq!(details.editing.labels[0].id, "L1");
        assert_eq!(
            details.editing.milestone.as_ref().map(|m| m.id.as_str()),
            Some("M1")
        );
        assert_eq!(
            details.editing.issue_type.as_ref().map(|t| t.name.as_str()),
            Some("Bug")
        );
    }
}

/// Against GitHub through `gh` (this repository's remote): the queries
/// read a real issue, and every mutation document is checked by sending it
/// for an id that names no issue, so GitHub validates it and changes nothing.
#[cfg(test)]
mod live {
    use super::*;

    fn repo() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    #[ignore = "network"]
    fn live_details_and_options_parse() {
        // #9: a closed issue of this repository.
        let details = crate::issue_details(repo(), 9).unwrap();
        assert!(!details.editing.id.is_empty(), "{details:?}");
        issue_options(repo()).unwrap();
    }

    #[test]
    #[ignore = "network"]
    fn live_mutation_documents_are_valid() {
        let ids = || vec!["LA_kwDOAAAAAAAAAAAA".to_string()];
        let changes = [
            IssueChange::Title("t".into()),
            IssueChange::Body("b".into()),
            IssueChange::Labels {
                add: ids(),
                remove: ids(),
            },
            IssueChange::Assignees {
                add: ids(),
                remove: ids(),
            },
            IssueChange::Milestone(None),
            IssueChange::IssueType(None),
            IssueChange::State(StateChange::Close(CloseReason::NotPlanned)),
            IssueChange::State(StateChange::Reopen),
            IssueChange::Comment("c".into(), Some(StateChange::Close(CloseReason::Completed))),
        ];
        for change in changes {
            let error = change_issue(repo(), "I_kwDOAAAAAAAAAAAA", &change)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("Could not resolve to a node"),
                "{change:?}: {error}"
            );
        }
    }
}
