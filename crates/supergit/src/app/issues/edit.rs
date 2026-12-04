//! Changing an opened issue: its title and description in place, its
//! assignees, labels, milestone and type from pickers (saved when a picker
//! closes, as on GitHub), closing it as completed or as not planned,
//! reopening it, and comments (which may close or reopen it too). One
//! change runs at a time; GitHub answers each with the issue as it is now
//! (`sg_github::change_issue`), which replaces the shown one.

use gpui_kit::component::IndexPath;
use gpui_kit::component::combobox::{
    Combobox, ComboboxEvent, ComboboxState, ComboboxTriggerContext,
};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::searchable_list::{SearchableListItem, SearchableVec};
use sg_github::{
    Choice, CloseReason, IssueChange, IssueEditing, IssueOptions, IssuePermissions, StateChange,
};

use super::*;

/// Labels, people, milestones and types change rarely.
const OPTIONS_REFRESH: Duration = Duration::from_secs(300);
/// The fields' names, a column of their own.
const FIELD_NAME_WIDTH: f32 = 76.;
/// As tall as an extra-small picker, so a field keeps its height when its
/// picker replaces the plain value.
const FIELD_HEIGHT: f32 = 26.;
const BUSY: &str = "Wait for the last change to reach GitHub";
const LOADING: &str = "Wait for the issue to load";

/// Where a change shows its progress and its error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Area {
    Title,
    Body,
    Fields,
    State,
    Comment,
}

/// A field set from a picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Assignees,
    Labels,
    Milestone,
    IssueType,
}

impl Field {
    const ALL: [Self; 4] = [
        Self::Assignees,
        Self::Labels,
        Self::Milestone,
        Self::IssueType,
    ];

    fn multiple(self) -> bool {
        matches!(self, Self::Assignees | Self::Labels)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Assignees => "Assignees",
            Self::Labels => "Labels",
            Self::Milestone => "Milestone",
            Self::IssueType => "Type",
        }
    }

    /// What an empty field says (also the single pickers' "none" entry).
    fn none(self) -> &'static str {
        match self {
            Self::Assignees => "No one",
            Self::Labels => "None",
            Self::Milestone => "No milestone",
            Self::IssueType => "No type",
        }
    }

    fn allowed(self, can: &IssuePermissions) -> bool {
        match self {
            Self::Assignees => can.assign,
            Self::Labels => can.label,
            Self::Milestone => can.milestone,
            Self::IssueType => can.issue_type,
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Assignees => "Choose who works on it; saved when the list closes",
            Self::Labels => "Choose its labels; saved when the list closes",
            Self::Milestone => "Choose the milestone it belongs to",
            Self::IssueType => "Choose what kind of issue it is",
        }
    }

    fn current(self, editing: &IssueEditing) -> Vec<&Choice> {
        match self {
            Self::Assignees => editing.assignees.iter().collect(),
            Self::Labels => editing.labels.iter().collect(),
            Self::Milestone => editing.milestone.iter().collect(),
            Self::IssueType => editing.issue_type.iter().collect(),
        }
    }

    fn available(self, options: &IssueOptions) -> &[Choice] {
        match self {
            Self::Assignees => &options.assignees,
            Self::Labels => &options.labels,
            Self::Milestone => &options.milestones,
            Self::IssueType => &options.types,
        }
    }
}

/// The ids a field holds; a single field without a value holds `""`, its
/// "No milestone" / "No type" entry.
fn field_values(editing: &IssueEditing, field: Field) -> Vec<String> {
    let mut ids: Vec<String> = field
        .current(editing)
        .iter()
        .map(|choice| choice.id.clone())
        .collect();
    if !field.multiple() && ids.is_empty() {
        ids.push(String::new());
    }
    ids
}

/// The change that takes `field` from `current` to `chosen`, if any:
/// labels and assignees only add and remove what was toggled.
fn picked_change(field: Field, current: &[String], chosen: &[String]) -> Option<IssueChange> {
    if field.multiple() {
        let add: Vec<String> = chosen
            .iter()
            .filter(|id| !current.contains(id))
            .cloned()
            .collect();
        let remove: Vec<String> = current
            .iter()
            .filter(|id| !chosen.contains(id))
            .cloned()
            .collect();
        if add.is_empty() && remove.is_empty() {
            return None;
        }
        return Some(match field {
            Field::Labels => IssueChange::Labels { add, remove },
            _ => IssueChange::Assignees { add, remove },
        });
    }
    let chosen = chosen.first().cloned().unwrap_or_default();
    if current.first().cloned().unwrap_or_default() == chosen {
        return None;
    }
    let id = Some(chosen).filter(|id| !id.is_empty());
    Some(match field {
        Field::Milestone => IssueChange::Milestone(id),
        _ => IssueChange::IssueType(id),
    })
}

/// A picker's entries: "none" for a single field, what is chosen now, then
/// the rest of the repository's choices (values the list lacks, such as a
/// closed milestone, included).
fn picker_items(field: Field, options: &IssueOptions, editing: &IssueEditing) -> Vec<ChoiceItem> {
    let mut choices: Vec<Choice> = Vec::new();
    if !field.multiple() {
        choices.push(Choice {
            name: field.none().to_string(),
            ..Choice::default()
        });
    }
    let current = field.current(editing);
    choices.extend(current.iter().map(|choice| (*choice).clone()));
    choices.extend(
        field
            .available(options)
            .iter()
            .filter(|choice| !current.iter().any(|c| c.id == choice.id))
            .cloned(),
    );
    choices
        .into_iter()
        .map(|choice| ChoiceItem { choice, field })
        .collect()
}

/// What a change says once GitHub took it.
fn done_message(change: &IssueChange, number: u64) -> String {
    let state = |state: &StateChange| match state {
        StateChange::Close(CloseReason::Completed) => format!("closed #{number} as completed"),
        StateChange::Close(CloseReason::NotPlanned) => format!("closed #{number} as not planned"),
        StateChange::Reopen => format!("reopened #{number}"),
    };
    match change {
        IssueChange::Title(_) => format!("Renamed #{number}"),
        IssueChange::Body(_) => format!("Saved the description of #{number}"),
        IssueChange::Labels { .. } => format!("Updated the labels of #{number}"),
        IssueChange::Assignees { .. } => format!("Updated who works on #{number}"),
        IssueChange::Milestone(Some(_)) => format!("Set the milestone of #{number}"),
        IssueChange::Milestone(None) => format!("Took #{number} out of its milestone"),
        IssueChange::IssueType(Some(_)) => format!("Set the type of #{number}"),
        IssueChange::IssueType(None) => format!("Removed the type of #{number}"),
        IssueChange::State(change) => {
            let done = state(change);
            let mut chars = done.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or(done)
        }
        IssueChange::Comment(_, None) => format!("Commented on #{number}"),
        IssueChange::Comment(_, Some(change)) => format!("Commented and {}", state(change)),
    }
}

/// What the button that started a change says while it runs.
fn running_label(change: &IssueChange) -> &'static str {
    match change {
        IssueChange::State(StateChange::Close(_)) => "Closing…",
        IssueChange::State(StateChange::Reopen) => "Reopening…",
        IssueChange::Comment(..) => "Commenting…",
        _ => "Saving…",
    }
}

/// An issue type's color by GitHub's name for it.
fn type_color(name: &str, theme: &gpui_kit::component::Theme) -> Hsla {
    match name {
        "RED" | "ORANGE" => theme.red,
        "GREEN" => theme.green,
        "BLUE" => theme.blue,
        "YELLOW" => theme.yellow,
        "PURPLE" | "PINK" => theme.magenta,
        _ => theme.muted_foreground,
    }
}

/// A picker's entry.
#[derive(Clone)]
struct ChoiceItem {
    choice: Choice,
    field: Field,
}

impl ChoiceItem {
    fn is_none(&self) -> bool {
        self.choice.id.is_empty()
    }

    fn color(&self, theme: &gpui_kit::component::Theme) -> Option<Hsla> {
        match self.field {
            _ if self.is_none() => None,
            Field::Labels => Some(super::label_color(&self.choice.color, theme)),
            Field::IssueType => Some(type_color(&self.choice.color, theme)),
            Field::Assignees | Field::Milestone => None,
        }
    }
}

impl SearchableListItem for ChoiceItem {
    type Value = String;

    fn title(&self) -> SharedString {
        if self.field == Field::Assignees && !self.is_none() {
            format!("@{}", self.choice.name).into()
        } else {
            self.choice.name.clone().into()
        }
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        h_flex()
            .gap_2()
            .min_w_0()
            .when_some(self.color(theme), |el, color| {
                el.child(div().flex_none().size(px(8.)).rounded_full().bg(color))
            })
            .child(
                div()
                    .flex_none()
                    .when(self.is_none(), |el| el.text_color(muted))
                    .child(self.title()),
            )
            .when(!self.choice.detail.is_empty(), |el| {
                el.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(self.choice.detail.clone()),
                )
            })
    }

    fn value(&self) -> &String {
        &self.choice.id
    }

    fn matches(&self, query: &str) -> bool {
        let query = query.to_lowercase();
        self.choice.name.to_lowercase().contains(&query)
            || self.choice.detail.to_lowercase().contains(&query)
    }
}

type Choices = SearchableVec<ChoiceItem>;

/// What a picker shows closed: the chosen values (labels as chips), or
/// what an empty field says, and a chevron.
fn picker_trigger(
    field: Field,
) -> impl Fn(&ComboboxTriggerContext<Choices>, &mut Window, &mut App) -> AnyElement + 'static {
    move |trigger, _, cx| {
        let theme = cx.theme();
        let chosen: Vec<&ChoiceItem> = trigger
            .selection()
            .iter()
            .map(|(_, item)| item)
            .filter(|item| !item.is_none())
            .collect();
        let value = if chosen.is_empty() {
            div()
                .text_color(theme.muted_foreground)
                .child(field.none())
                .into_any_element()
        } else if field == Field::Labels {
            h_flex()
                .gap_1()
                .children(
                    chosen.iter().map(|item| {
                        super::label_chip(&item.choice.name, &item.choice.color, theme)
                    }),
                )
                .into_any_element()
        } else {
            let names: Vec<String> = chosen.iter().map(|item| item.title().to_string()).collect();
            h_flex()
                .gap_1p5()
                .min_w_0()
                .when_some(
                    chosen.first().and_then(|item| item.color(theme)),
                    |el, c| el.child(div().flex_none().size(px(8.)).rounded_full().bg(c)),
                )
                .child(div().min_w_0().truncate().child(names.join(", ")))
                .into_any_element()
        };
        h_flex()
            .w_full()
            .min_w_0()
            .gap_1()
            .child(div().flex_1().min_w_0().overflow_hidden().child(value))
            .child(
                Icon::new(IconName::ChevronDown)
                    .xsmall()
                    .text_color(theme.muted_foreground),
            )
            .into_any_element()
    }
}

struct Picker {
    field: Field,
    state: Entity<ComboboxState<Choices>>,
    _subscription: Subscription,
}

/// What the shown issue's pickers were built from: they are built again
/// when any of it changes (GitHub's answer to a change included).
#[derive(Clone, PartialEq)]
struct PickerKey {
    number: u64,
    options: u64,
    values: Vec<Vec<String>>,
    can: IssuePermissions,
}

struct Pickers {
    key: PickerKey,
    pickers: Vec<Picker>,
}

struct Draft {
    input: Entity<TextareaState>,
    _subscription: Subscription,
}

enum TextEditor {
    Title(Entity<InputState>),
    Body(Entity<TextareaState>),
}

/// The title or the description being edited.
struct Editing {
    number: u64,
    editor: TextEditor,
    _subscription: Option<Subscription>,
}

struct Pending {
    number: u64,
    area: Area,
    label: &'static str,
    _task: Task<()>,
}

#[derive(Default)]
pub(super) struct IssueEdits {
    /// The repository's labels, people, milestones and types.
    options: LoadState<IssueOptions>,
    /// When `options` were last asked for; `None`: due.
    options_at: Option<Instant>,
    options_task: Option<Task<()>>,
    /// Bumped whenever `options` change.
    options_version: u64,
    /// Comments being written, by issue.
    drafts: HashMap<u64, Draft>,
    editing: Option<Editing>,
    pickers: Option<Pickers>,
    pending: Option<Pending>,
    errors: HashMap<(u64, Area), String>,
}

impl IssueEdits {
    /// Refresh: the choices are asked for again.
    pub(super) fn invalidate(&mut self) {
        self.options_at = None;
    }

    fn running(&self, number: u64, area: Area) -> Option<&'static str> {
        self.pending
            .as_ref()
            .filter(|pending| pending.number == number && pending.area == area)
            .map(|pending| pending.label)
    }

    pub(super) fn changing(&self, number: u64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.number == number)
    }

    fn error(&self, number: u64, area: Area) -> Option<String> {
        self.errors.get(&(number, area)).cloned()
    }
}

impl SuperGitApp {
    fn ready_issue(&self, number: u64) -> Option<&IssueDetails> {
        self.issues
            .details
            .get(&number)
            .and_then(|loaded| loaded.details.value())
    }

    // ---- keeping editors in step ---------------------------------------------

    /// The shown issue's choices, comment draft and pickers; editors of
    /// other issues go. Called on every render of the tab.
    pub(super) fn ensure_issue_editing(
        &mut self,
        root: PathBuf,
        shown: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if shown.is_some() {
            self.ensure_issue_options(root, cx);
        }
        let edit = &mut self.issues.edit;
        if edit
            .editing
            .as_ref()
            .is_some_and(|editing| Some(editing.number) != shown)
        {
            edit.editing = None;
        }
        // Unsent comments stay; empty ones of issues off screen go.
        edit.drafts.retain(|number, draft| {
            Some(*number) == shown || !draft.input.read(cx).value().trim().is_empty()
        });
        if let Some(number) = shown
            && !edit.drafts.contains_key(&number)
        {
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 14)
                    .placeholder("Leave a comment (Markdown)")
            });
            let subscription = cx.subscribe(&input, |_, _, _: &InputEvent, cx| cx.notify());
            edit.drafts.insert(
                number,
                Draft {
                    input,
                    _subscription: subscription,
                },
            );
        }
        self.sync_issue_pickers(shown, window, cx);
    }

    fn ensure_issue_options(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let edit = &mut self.issues.edit;
        let due = edit
            .options_at
            .is_none_or(|at| at.elapsed() > OPTIONS_REFRESH);
        if !due || edit.options_task.is_some() {
            return;
        }
        edit.options_at = Some(Instant::now());
        edit.options_task = Some(cx.spawn(async move |this, cx| {
            let request = root.clone();
            let result = cx
                .background_executor()
                .spawn(
                    async move { sg_github::issue_options(&request).map_err(|e| format!("{e:#}")) },
                )
                .await;
            this.update(cx, |this, cx| {
                if this.active_root() != Some(root.as_path()) {
                    return;
                }
                let edit = &mut this.issues.edit;
                edit.options_task = None;
                edit.options_at = Some(Instant::now());
                if let Ok(options) = &result
                    && edit.options.value() != Some(options)
                {
                    edit.options_version += 1;
                }
                edit.options.update(LoadState::from_result(result));
                cx.notify();
            })
            .ok();
        }));
    }

    /// Build the shown issue's pickers once its details and the choices
    /// are in, and again whenever either changes.
    fn sync_issue_pickers(
        &mut self,
        shown: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edit = &self.issues.edit;
        let ready = shown.and_then(|number| self.ready_issue(number).map(|d| (number, d)));
        let (Some((number, details)), Some(options)) = (ready, edit.options.value()) else {
            self.issues.edit.pickers = None;
            return;
        };
        let editing = &details.editing;
        let key = PickerKey {
            number,
            options: edit.options_version,
            values: Field::ALL
                .iter()
                .map(|field| field_values(editing, *field))
                .collect(),
            can: editing.can,
        };
        if edit.pickers.as_ref().is_some_and(|p| p.key == key) {
            return;
        }
        let editing = editing.clone();
        let options = options.clone();
        let mut pickers = Vec::new();
        for field in Field::ALL {
            if !field.allowed(&editing.can) {
                continue;
            }
            let items = picker_items(field, &options, &editing);
            let values = field_values(&editing, field);
            let selected: Vec<IndexPath> = items
                .iter()
                .enumerate()
                .filter(|(_, item)| values.contains(&item.choice.id))
                .map(|(ix, _)| IndexPath::default().row(ix))
                .collect();
            let state = cx.new(|cx| {
                ComboboxState::new(SearchableVec::new(items), selected, window, cx)
                    .multiple(field.multiple())
                    .searchable(true)
            });
            let subscription = cx.subscribe(
                &state,
                move |this, _, event: &ComboboxEvent<Choices>, cx| {
                    if let ComboboxEvent::Confirm(chosen) = event {
                        this.pick_issue_field(number, field, chosen, cx);
                    }
                },
            );
            pickers.push(Picker {
                field,
                state,
                _subscription: subscription,
            });
        }
        self.issues.edit.pickers = Some(Pickers { key, pickers });
    }

    // ---- changes ---------------------------------------------------------------

    /// Send `change` to GitHub; its answer replaces the shown issue.
    fn change_issue(
        &mut self,
        number: u64,
        area: Area,
        change: IssueChange,
        cx: &mut Context<Self>,
    ) {
        if self.issues.edit.pending.is_some() {
            return;
        }
        let Some(root) = self.active_root().map(Path::to_path_buf) else {
            return;
        };
        let Some(id) = self
            .ready_issue(number)
            .map(|details| details.editing.id.clone())
            .filter(|id| !id.is_empty())
        else {
            self.flash(LOADING, true, cx);
            return;
        };
        self.issues.edit.errors.remove(&(number, area));
        // A refresh under way may answer from before the change.
        if self
            .issues
            .details_task
            .as_ref()
            .is_some_and(|(n, _)| *n == number)
        {
            self.issues.details_task = None;
        }
        let label = running_label(&change);
        let task = cx.spawn(async move |this, cx| {
            let request_root = root.clone();
            let request = change.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    sg_github::change_issue(&request_root, &id, &request)
                        .map_err(|e| format!("{e:#}"))
                })
                .await;
            this.update(cx, |this, cx| {
                this.issue_changed(&root, number, area, &change, result, cx)
            })
            .ok();
        });
        self.issues.edit.pending = Some(Pending {
            number,
            area,
            label,
            _task: task,
        });
        cx.notify();
    }

    fn issue_changed(
        &mut self,
        root: &Path,
        number: u64,
        area: Area,
        change: &IssueChange,
        result: Result<IssueDetails, String>,
        cx: &mut Context<Self>,
    ) {
        self.issues.edit.pending = None;
        let here = self.active_root() == Some(root);
        let details = match result {
            Ok(details) => details,
            Err(error) => {
                if here {
                    self.issues.edit.errors.insert((number, area), error);
                    // The pickers show what was chosen; back to the issue.
                    self.issues.edit.pickers = None;
                } else {
                    self.flash(
                        format!("Changing issue #{number} failed: {error}"),
                        true,
                        cx,
                    );
                }
                cx.notify();
                return;
            }
        };
        if here {
            self.refresh_listed_issue(&details.issue);
            let loaded = self.issues.details.entry(number).or_insert(Loaded {
                at: None,
                details: LoadState::Loading,
            });
            loaded.at = Some(Instant::now());
            loaded.details = LoadState::Ready(details);
            let edit = &mut self.issues.edit;
            match area {
                Area::Title | Area::Body => {
                    if edit.editing.as_ref().is_some_and(|e| e.number == number) {
                        edit.editing = None;
                    }
                }
                // Sent: the next render brings an empty draft.
                Area::Comment => {
                    edit.drafts.remove(&number);
                }
                Area::Fields | Area::State => {}
            }
        }
        self.flash(done_message(change, number), false, cx);
        cx.notify();
    }

    fn pick_issue_field(
        &mut self,
        number: u64,
        field: Field,
        chosen: &[String],
        cx: &mut Context<Self>,
    ) {
        // A closing picker may confirm twice; the first one counts.
        if self.issues.edit.pending.is_some() {
            return;
        }
        let Some(details) = self.ready_issue(number) else {
            return;
        };
        let current = field_values(&details.editing, field);
        if let Some(change) = picked_change(field, &current, chosen) {
            self.change_issue(number, Area::Fields, change, cx);
        }
    }

    fn set_issue_state(&mut self, number: u64, state: StateChange, cx: &mut Context<Self>) {
        self.change_issue(number, Area::State, IssueChange::State(state), cx);
    }

    /// Post the comment written for `number`, then change its state.
    fn send_issue_comment(
        &mut self,
        number: u64,
        state: Option<StateChange>,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.issues.edit.drafts.get(&number) else {
            return;
        };
        let body = draft.input.read(cx).value().trim().to_string();
        if !body.is_empty() {
            self.change_issue(number, Area::Comment, IssueChange::Comment(body, state), cx);
        }
    }

    fn start_issue_title_edit(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(details) = self.ready_issue(number) else {
            return;
        };
        if !details.editing.can.update {
            return;
        }
        let title = details.issue.title.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        input.update(cx, |input, cx| {
            input.select_all(window, cx);
            input.focus(window, cx);
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_issue_text(cx);
            }
        });
        self.issues.edit.errors.remove(&(number, Area::Title));
        self.issues.edit.editing = Some(Editing {
            number,
            editor: TextEditor::Title(input),
            _subscription: Some(subscription),
        });
        cx.notify();
    }

    fn start_issue_body_edit(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(details) = self.ready_issue(number) else {
            return;
        };
        if !details.editing.can.update {
            return;
        }
        let body = details.body.clone();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(6, 24)
                .placeholder("Describe the issue (Markdown)")
                .default_value(body)
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.issues.edit.errors.remove(&(number, Area::Body));
        self.issues.edit.editing = Some(Editing {
            number,
            editor: TextEditor::Body(input),
            _subscription: None,
        });
        cx.notify();
    }

    /// Save the title or description being edited; unchanged text just
    /// closes the editor.
    fn save_issue_text(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = &self.issues.edit.editing else {
            return;
        };
        let number = editing.number;
        let Some(details) = self.ready_issue(number) else {
            return;
        };
        let (area, change) = match &editing.editor {
            TextEditor::Title(input) => {
                let title = input.read(cx).value().trim().to_string();
                if title.is_empty() {
                    self.issues
                        .edit
                        .errors
                        .insert((number, Area::Title), "Give the issue a title".into());
                    cx.notify();
                    return;
                }
                (
                    Area::Title,
                    (title != details.issue.title).then_some(IssueChange::Title(title)),
                )
            }
            TextEditor::Body(input) => {
                let body = input.read(cx).value().trim_end().to_string();
                (
                    Area::Body,
                    (body != details.body.trim_end()).then_some(IssueChange::Body(body)),
                )
            }
        };
        match change {
            Some(change) => self.change_issue(number, area, change, cx),
            None => self.cancel_issue_text(cx),
        }
    }

    fn cancel_issue_text(&mut self, cx: &mut Context<Self>) {
        if let Some(editing) = self.issues.edit.editing.take() {
            let edit = &mut self.issues.edit;
            edit.errors.remove(&(editing.number, Area::Title));
            edit.errors.remove(&(editing.number, Area::Body));
        }
        cx.notify();
    }

    /// `SUPERGIT_DEBUG_ISSUE_EDIT=title|body` (screenshot builds): open
    /// that editor once the issue has loaded.
    #[cfg(feature = "screenshot")]
    pub(super) fn debug_issue_edit_once(&mut self, number: u64, cx: &mut Context<Self>) {
        let Ok(what) = std::env::var("SUPERGIT_DEBUG_ISSUE_EDIT") else {
            return;
        };
        if self.ready_issue(number).is_none()
            || std::env::var_os("SUPERGIT_DEBUG_ISSUE_EDIT_DONE").is_some()
        {
            return;
        }
        // SAFETY: isolated screenshot builds only, on the main thread.
        unsafe { std::env::set_var("SUPERGIT_DEBUG_ISSUE_EDIT_DONE", "1") };
        let Some(window) = cx.windows().first().copied() else {
            return;
        };
        let owner = cx.entity();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                owner.update(cx, |this, cx| match what.as_str() {
                    "title" => this.start_issue_title_edit(number, window, cx),
                    _ => this.start_issue_body_edit(number, window, cx),
                });
            });
        });
    }

    // ---- rendering -------------------------------------------------------------

    /// Why a control for `number` is off, if it is: still loading, not
    /// allowed (`denied`), or another change running.
    fn issue_control_off(
        &self,
        details: Option<&IssueDetails>,
        allowed: impl Fn(&IssuePermissions) -> bool,
        denied: &'static str,
    ) -> Option<&'static str> {
        match details {
            None => Some(LOADING),
            Some(details) if !allowed(&details.editing.can) => Some(denied),
            Some(_) if self.issues.edit.pending.is_some() => Some(BUSY),
            Some(_) => None,
        }
    }

    /// The issue's title and its rename button, or the field renaming it.
    pub(super) fn render_issue_title(
        &self,
        issue: &IssueSummary,
        details: Option<&IssueDetails>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = issue.number;
        let edit = &self.issues.edit;
        if let Some(Editing {
            editor: TextEditor::Title(input),
            ..
        }) = edit.editing.as_ref().filter(|e| e.number == number)
        {
            let saving = edit.running(number, Area::Title);
            return h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        this.cancel_issue_text(cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(input).small().disabled(saving.is_some())),
                )
                .child(
                    Button::new("issue-title-cancel")
                        .label("Cancel")
                        .xsmall()
                        .ghost()
                        .disabled(saving.is_some())
                        .tooltip("Keep the title as it was (Esc)")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_issue_text(cx))),
                )
                .child(
                    Button::new("issue-title-save")
                        .label(saving.unwrap_or("Save"))
                        .xsmall()
                        .primary()
                        .disabled(edit.pending.is_some())
                        .tooltip(if edit.pending.is_some() {
                            BUSY
                        } else {
                            "Rename the issue on GitHub (Enter)"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.save_issue_text(cx))),
                )
                .into_any_element();
        }
        let off = self.issue_control_off(
            details,
            |can| can.update,
            "GitHub does not let you edit this issue",
        );
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .items_start()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{} #{}", issue.title, number)),
            )
            .child(
                Button::new("issue-title-edit")
                    .icon(IconName::Pencil)
                    .xsmall()
                    .ghost()
                    .disabled(off.is_some())
                    .tooltip(off.unwrap_or("Rename this issue"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_issue_title_edit(number, window, cx)
                    })),
            )
            .into_any_element()
    }

    /// Close (as completed or as not planned) or Reopen, in the bar over
    /// the issue. `labels`: its name beside its icon (else only while it
    /// runs: "Closing…").
    pub(super) fn render_issue_state_button(
        &self,
        issue: &IssueSummary,
        details: Option<&IssueDetails>,
        labels: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = issue.number;
        let open = issue.state.is_open();
        let running = self.issues.edit.running(number, Area::State);
        if !open {
            let off = self.issue_control_off(
                details,
                |can| can.reopen,
                "GitHub does not let you reopen this issue",
            );
            return Button::new("issue-state")
                .icon(IconName::CircleDot)
                .when_some(running.or(labels.then_some("Reopen")), |button, label| {
                    button.label(label)
                })
                .small()
                .ghost()
                .disabled(off.is_some())
                .tooltip(off.unwrap_or("Open this issue again"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_issue_state(number, StateChange::Reopen, cx)
                }))
                .into_any_element();
        }
        let off = self.issue_control_off(
            details,
            |can| can.close,
            "GitHub does not let you close this issue",
        );
        let owner = cx.entity();
        Button::new("issue-state")
            .icon(IconName::CircleCheck)
            .when_some(running.or(labels.then_some("Close")), |button, label| {
                button.label(label)
            })
            .dropdown_caret(running.is_none())
            .small()
            .ghost()
            .disabled(off.is_some())
            .tooltip(off.unwrap_or("Close this issue as completed or as not planned"))
            .dropdown_menu(move |menu, _, _| close_menu(menu, &owner, number, false))
            .into_any_element()
    }

    /// The title's and the state's errors, at the foot of the issue's card.
    pub(super) fn render_issue_header_error(
        &self,
        number: u64,
        theme: &gpui_kit::component::Theme,
    ) -> Option<AnyElement> {
        let edit = &self.issues.edit;
        let error = edit
            .error(number, Area::Title)
            .or_else(|| edit.error(number, Area::State))?;
        Some(
            div()
                .text_xs()
                .text_color(theme.danger)
                .child(error)
                .into_any_element(),
        )
    }

    /// Assignees, labels, milestone and type: pickers where the viewer may
    /// change them and the choices are in, plain values elsewhere.
    pub(super) fn render_issue_fields(
        &self,
        details: &IssueDetails,
        theme: &gpui_kit::component::Theme,
    ) -> AnyElement {
        let number = details.issue.number;
        let edit = &self.issues.edit;
        let editing = &details.editing;
        let options = edit.options.value();
        let pickers = edit
            .pickers
            .as_ref()
            .filter(|pickers| pickers.key.number == number);
        let has_types = options.is_some_and(|options| !options.types.is_empty())
            || editing.issue_type.is_some();
        let busy = edit.pending.is_some();
        let rows = Field::ALL
            .into_iter()
            .filter(|field| *field != Field::IssueType || has_types)
            .map(|field| {
                let picker =
                    pickers.and_then(|pickers| pickers.pickers.iter().find(|p| p.field == field));
                let value = match picker {
                    Some(picker) => div()
                        .id(("issue-field", field as usize))
                        .w_full()
                        .tooltip(move |window, cx| {
                            Tooltip::new(if busy { BUSY } else { field.tooltip() })
                                .build(window, cx)
                        })
                        .tooltip_show_delay(crate::TOOLTIP_DELAY)
                        .child(
                            Combobox::new(&picker.state)
                                .xsmall()
                                .w_full()
                                .disabled(busy)
                                .menu_width(px(300.))
                                .menu_max_h(px(320.))
                                .search_placeholder(format!(
                                    "Filter {}",
                                    field.name().to_lowercase()
                                ))
                                .render_trigger(picker_trigger(field)),
                        )
                        .into_any_element(),
                    None => field_value(field, editing, theme),
                };
                h_flex()
                    .gap_2()
                    .min_h(px(FIELD_HEIGHT))
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .w(px(FIELD_NAME_WIDTH))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(field.name()),
                    )
                    .child(div().flex_1().min_w_0().child(value))
            });
        let options_error = match (&edit.options, options) {
            (_, Some(_)) => None,
            (state, None) => state.error(),
        }
        .filter(|_| editing.can.label || editing.can.assign || editing.can.milestone);
        v_flex()
            .flex_none()
            .px_4()
            .py_2()
            .gap_0p5()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .children(rows)
            .when_some(options_error, |el, error| {
                el.child(div().text_xs().text_color(theme.danger).child(format!(
                    "Choices unavailable, so the fields can't change: {error}"
                )))
            })
            .when_some(edit.error(number, Area::Fields), |el, error| {
                el.child(div().text_xs().text_color(theme.danger).child(error))
            })
            .into_any_element()
    }

    /// The description, with its Edit button, or the field editing it.
    pub(super) fn render_issue_description(
        &self,
        details: &IssueDetails,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = details.issue.number;
        let edit = &self.issues.edit;
        let editor = edit
            .editing
            .as_ref()
            .filter(|e| e.number == number)
            .and_then(|e| match &e.editor {
                TextEditor::Body(input) => Some(input.clone()),
                TextEditor::Title(_) => None,
            });
        let off = self.issue_control_off(
            Some(details),
            |can| can.update,
            "GitHub does not let you edit this issue",
        );
        let heading = h_flex()
            .items_center()
            .min_h(px(FIELD_HEIGHT))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child("Description"),
            )
            .child(div().flex_1())
            .when(editor.is_none(), |el| {
                el.child(
                    Button::new("issue-body-edit")
                        .label("Edit")
                        .xsmall()
                        .ghost()
                        .disabled(off.is_some())
                        .tooltip(off.unwrap_or("Change the description"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_issue_body_edit(number, window, cx)
                        })),
                )
            });
        let content = match editor {
            Some(input) => {
                let saving = edit.running(number, Area::Body);
                v_flex()
                    .gap_2()
                    .key_context("IssueText")
                    .on_action(cx.listener(|this, _: &SubmitText, _, cx| this.save_issue_text(cx)))
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            this.cancel_issue_text(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(Textarea::new(&input).disabled(saving.is_some()))
                    .when_some(edit.error(number, Area::Body), |el, error| {
                        el.child(div().text_xs().text_color(theme.danger).child(error))
                    })
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_1()
                            .child(
                                Button::new("issue-body-cancel")
                                    .label("Cancel")
                                    .xsmall()
                                    .ghost()
                                    .disabled(saving.is_some())
                                    .tooltip("Keep the description as it was (Esc)")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.cancel_issue_text(cx)),
                                    ),
                            )
                            .child(
                                Button::new("issue-body-save")
                                    .label(saving.unwrap_or("Save"))
                                    .xsmall()
                                    .primary()
                                    .disabled(edit.pending.is_some())
                                    .tooltip(if edit.pending.is_some() {
                                        BUSY.to_string()
                                    } else {
                                        format!("Save the description on GitHub ({MOD}-enter)")
                                    })
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.save_issue_text(cx)),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
            None => super::render_issue_body(details, theme),
        };
        v_flex()
            .flex_none()
            .px_4()
            .py_2()
            .gap_1()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .child(heading)
            .child(content)
            .into_any_element()
    }

    /// The comment field under the comments: Comment, and with text also
    /// Close with comment (or Reopen with comment).
    pub(super) fn render_issue_composer(
        &self,
        details: &IssueDetails,
        theme: &gpui_kit::component::Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let number = details.issue.number;
        let edit = &self.issues.edit;
        let draft = edit.drafts.get(&number)?;
        let empty = draft.input.read(cx).value().trim().is_empty();
        let sending = edit.running(number, Area::Comment);
        let busy = edit.pending.is_some();
        let editing = &details.editing;
        let open = details.issue.state.is_open();
        let with_state = !empty
            && if open {
                editing.can.close
            } else {
                editing.can.reopen
            };
        let state_button = with_state.then(|| {
            if open {
                let owner = cx.entity();
                Button::new("issue-comment-close")
                    .label("Close with comment ▾")
                    .xsmall()
                    .outline()
                    .disabled(busy)
                    .tooltip(if busy {
                        BUSY
                    } else {
                        "Post the comment, then close the issue as completed or as not planned"
                    })
                    .dropdown_menu(move |menu, _, _| close_menu(menu, &owner, number, true))
                    .into_any_element()
            } else {
                Button::new("issue-comment-reopen")
                    .label("Reopen with comment")
                    .xsmall()
                    .outline()
                    .disabled(busy)
                    .tooltip(if busy {
                        BUSY
                    } else {
                        "Post the comment, then open the issue again"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send_issue_comment(number, Some(StateChange::Reopen), cx)
                    }))
                    .into_any_element()
            }
        });
        Some(
            v_flex()
                .flex_none()
                .px_4()
                .pt_1()
                .pb_4()
                .gap_2()
                .key_context("IssueText")
                .on_action(cx.listener(move |this, _: &SubmitText, _, cx| {
                    this.send_issue_comment(number, None, cx)
                }))
                .when(editing.locked, |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("This issue is locked: only collaborators can comment"),
                    )
                })
                .child(Textarea::new(&draft.input).disabled(sending.is_some()))
                .when_some(edit.error(number, Area::Comment), |el, error| {
                    el.child(div().text_xs().text_color(theme.danger).child(error))
                })
                .child(
                    h_flex().justify_end().gap_1().children(state_button).child(
                        Button::new("issue-comment-send")
                            .label(sending.unwrap_or("Comment"))
                            .xsmall()
                            .primary()
                            .disabled(empty || busy)
                            .tooltip(if busy {
                                BUSY.to_string()
                            } else if empty {
                                "Write the comment first".to_string()
                            } else {
                                format!("Post this comment on GitHub ({MOD}-enter)")
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.send_issue_comment(number, None, cx)
                            })),
                    ),
                )
                .into_any_element(),
        )
    }
}

/// "Close as completed" and "Close as not planned"; `comment`: post the
/// draft first.
fn close_menu(
    mut menu: PopupMenu,
    owner: &Entity<SuperGitApp>,
    number: u64,
    comment: bool,
) -> PopupMenu {
    for (label, reason) in [
        ("Close as completed", CloseReason::Completed),
        ("Close as not planned", CloseReason::NotPlanned),
    ] {
        let owner = owner.clone();
        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
            owner.update(cx, |this, cx| {
                let state = StateChange::Close(reason);
                if comment {
                    this.send_issue_comment(number, Some(state), cx)
                } else {
                    this.set_issue_state(number, state, cx)
                }
            });
        }));
    }
    menu
}

/// A field the viewer cannot change (or before its choices are in).
fn field_value(
    field: Field,
    editing: &IssueEditing,
    theme: &gpui_kit::component::Theme,
) -> AnyElement {
    let current = field.current(editing);
    if current.is_empty() {
        return div()
            .text_color(theme.muted_foreground)
            .child(field.none())
            .into_any_element();
    }
    match field {
        Field::Labels => h_flex()
            .flex_wrap()
            .gap_1()
            .children(
                current
                    .iter()
                    .map(|label| super::label_chip(&label.name, &label.color, theme)),
            )
            .into_any_element(),
        Field::Assignees => div()
            .min_w_0()
            .truncate()
            .child(
                current
                    .iter()
                    .map(|person| format!("@{}", person.name))
                    .collect::<Vec<_>>()
                    .join(", "),
            )
            .into_any_element(),
        Field::Milestone | Field::IssueType => h_flex()
            .gap_1p5()
            .min_w_0()
            .when(field == Field::IssueType, |el| {
                el.child(
                    div()
                        .flex_none()
                        .size(px(8.))
                        .rounded_full()
                        .bg(type_color(&current[0].color, theme)),
                )
            })
            .child(div().min_w_0().truncate().child(current[0].name.clone()))
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob brings an attribute named `test`.
    use super::{
        Choice, ChoiceItem, CloseReason, Field, IssueChange, IssueEditing, IssueOptions,
        SearchableListItem as _, StateChange, done_message, field_values, picked_change,
        picker_items,
    };

    fn choice(id: &str) -> Choice {
        Choice {
            id: id.into(),
            name: id.to_lowercase(),
            ..Choice::default()
        }
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn toggled_labels_and_people_become_additions_and_removals() {
        assert_eq!(
            picked_change(Field::Labels, &ids(&["L1", "L2"]), &ids(&["L2", "L3"])),
            Some(IssueChange::Labels {
                add: ids(&["L3"]),
                remove: ids(&["L1"]),
            })
        );
        assert_eq!(
            picked_change(Field::Assignees, &ids(&["U1"]), &ids(&[])),
            Some(IssueChange::Assignees {
                add: Vec::new(),
                remove: ids(&["U1"]),
            })
        );
        assert_eq!(
            picked_change(Field::Labels, &ids(&["L1", "L2"]), &ids(&["L2", "L1"])),
            None,
            "the order does not matter"
        );
    }

    #[test]
    fn single_fields_set_or_clear_their_value() {
        assert_eq!(
            picked_change(Field::Milestone, &ids(&[""]), &ids(&["M1"])),
            Some(IssueChange::Milestone(Some("M1".into())))
        );
        assert_eq!(
            picked_change(Field::Milestone, &ids(&["M1"]), &ids(&[""])),
            Some(IssueChange::Milestone(None))
        );
        assert_eq!(
            picked_change(Field::IssueType, &ids(&["T1"]), &ids(&["T2"])),
            Some(IssueChange::IssueType(Some("T2".into())))
        );
        assert_eq!(
            picked_change(Field::IssueType, &ids(&[""]), &ids(&[])),
            None
        );
        assert_eq!(
            picked_change(Field::Milestone, &ids(&["M1"]), &ids(&["M1"])),
            None
        );
    }

    #[test]
    fn pickers_list_none_then_the_chosen_then_the_rest() {
        let options = IssueOptions {
            milestones: vec![choice("M1"), choice("M2")],
            labels: vec![choice("L1"), choice("L2")],
            ..IssueOptions::default()
        };
        let editing = IssueEditing {
            // A closed milestone is no option, but it is the issue's.
            milestone: Some(choice("M0")),
            labels: vec![choice("L2")],
            ..IssueEditing::default()
        };
        let milestones = picker_items(Field::Milestone, &options, &editing);
        let order: Vec<&str> = milestones.iter().map(|i| i.choice.id.as_str()).collect();
        assert_eq!(order, ["", "M0", "M1", "M2"]);
        assert_eq!(milestones[0].title().as_ref(), "No milestone");
        let labels = picker_items(Field::Labels, &options, &editing);
        let order: Vec<&str> = labels.iter().map(|i| i.choice.id.as_str()).collect();
        assert_eq!(order, ["L2", "L1"]);
        assert_eq!(field_values(&editing, Field::IssueType), ids(&[""]));
        assert_eq!(field_values(&editing, Field::Labels), ids(&["L2"]));
    }

    #[test]
    fn people_are_found_by_login_or_name() {
        let person = ChoiceItem {
            choice: Choice {
                id: "U1".into(),
                name: "alice".into(),
                detail: "Алиса Иванова".into(),
                ..Choice::default()
            },
            field: Field::Assignees,
        };
        assert_eq!(person.title().as_ref(), "@alice");
        assert!(person.matches("ALI"));
        assert!(person.matches("иванова"));
        assert!(!person.matches("bob"));
    }

    #[test]
    fn messages_say_what_changed() {
        assert_eq!(
            done_message(
                &IssueChange::State(StateChange::Close(CloseReason::NotPlanned)),
                7
            ),
            "Closed #7 as not planned"
        );
        assert_eq!(
            done_message(
                &IssueChange::Comment("x".into(), Some(StateChange::Reopen)),
                7
            ),
            "Commented and reopened #7"
        );
    }
}
