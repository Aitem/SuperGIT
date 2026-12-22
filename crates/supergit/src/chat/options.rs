use super::*;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use sg_agents::models::Model;

/// How long Claude Code may take to list its models (it takes ~0.3 s).
const MODELS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
/// Claude's aliases and effort levels: the choices while its own list is
/// loading or could not be read.
const CLAUDE_ALIASES: [(&str, &str); 4] = [
    ("opus", "Opus"),
    ("fable", "Fable"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];
const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

#[derive(Default)]
pub(super) struct AgentOptions {
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    catalog: Option<Result<Vec<Model>, String>>,
    catalog_task: Option<Task<()>>,
    /// Codex remembers overrides after a turn. Restore its original defaults
    /// when a choice is cleared, without disturbing a newly opened thread.
    apply_model: bool,
    apply_effort: bool,
}

impl AgentOptions {
    fn models(&self) -> &[Model] {
        self.catalog
            .as_ref()
            .and_then(|catalog| catalog.as_ref().ok())
            .map_or(&[], Vec::as_slice)
    }

    fn default_model(&self) -> Option<&Model> {
        self.models().iter().find(|model| model.is_default)
    }

    /// The chosen model, else the one the session reports, if listed.
    fn listed_model(&self, reported: Option<&str>) -> Option<&Model> {
        self.models().iter().find(|model| match &self.model {
            Some(chosen) => model.id == *chosen,
            None => Some(model.resolved.as_str()) == reported,
        })
    }

    fn model_or_default(&self, reported: Option<&str>) -> Option<&Model> {
        self.listed_model(reported).or_else(|| self.default_model())
    }

    /// Claude's model as the composer names it. Before the first turn no
    /// model is named: the user's settings may pick another than the
    /// catalog's default.
    fn claude_label(&self, reported: Option<&str>) -> String {
        if let Some(model) = self.listed_model(reported) {
            return model.label.clone();
        }
        match (&self.model, reported) {
            (Some(chosen), _) => CLAUDE_ALIASES
                .iter()
                .find(|(alias, _)| alias == chosen)
                .map_or_else(|| model_name(chosen), |(_, label)| (*label).to_string()),
            (None, Some(reported)) => model_name(reported),
            (None, None) => "Default model".to_string(),
        }
    }

    /// The effort levels Claude's model takes: none for a model without
    /// them, all while the model is not known.
    fn claude_efforts(&self, reported: Option<&str>) -> Vec<String> {
        let known = self.listed_model(reported).or_else(|| {
            (self.model.is_none() && reported.is_none())
                .then(|| self.default_model())
                .flatten()
        });
        known.map_or_else(
            || CLAUDE_EFFORTS.map(str::to_string).to_vec(),
            |model| model.efforts.clone(),
        )
    }

    pub(super) fn codex_turn(&self, reported: Option<&str>) -> sg_codex::TurnOptions {
        let default = self.default_model();
        let model = self.model.clone().or_else(|| {
            self.apply_model
                .then(|| default.map(|model| model.id.clone()))
                .flatten()
        });
        let effort = self.effort.clone().or_else(|| {
            let model = if self.model.is_none() && self.apply_model {
                default
            } else {
                self.model_or_default(reported)
            };
            model
                .filter(|_| self.apply_effort)
                .and_then(|model| model.default_effort.clone())
        });
        sg_codex::TurnOptions { model, effort }
    }
}

impl ChatSession {
    pub(super) fn load_models(&mut self, cx: &mut Context<Self>) {
        if self.options.catalog.is_some() || self.options.catalog_task.is_some() {
            return;
        }
        let provider = self.provider();
        let cwd = self.cwd.clone();
        self.options.catalog_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match provider {
                        Provider::Claude => sg_claude::models::list(None, &cwd, MODELS_TIMEOUT),
                        Provider::Codex => sg_codex::list_models(&cwd),
                    }
                    .map_err(|error| format!("{error:#}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.options.catalog = Some(result);
                this.options.catalog_task = None;
                cx.notify();
            });
        }));
    }

    fn change_option(&mut self, model: bool, value: Option<String>, cx: &mut Context<Self>) {
        if self.convo.status.is_busy() {
            return;
        }
        if model {
            if self.options.model == value {
                return;
            }
            self.options.model = value;
            self.options.effort = None;
            self.options.apply_model = true;
        } else {
            self.options.effort = value;
        }
        self.options.apply_effort = true;
        if self.provider() == Provider::Claude {
            // Claude's effort applies at process startup. Resume the same
            // session with the new flags on the next send.
            let _ = self.take_idle_process(cx);
        }
        cx.notify();
    }

    /// The model and the effort for the next turn: one trigger by Send
    /// ("Opus 5.5 High", as on claude.ai) and one menu with both.
    pub(super) fn render_model_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let codex = self.provider() == Provider::Codex;
        let busy = self.convo.status.is_busy();
        let current = self.options.model.clone();
        let reported = self.convo.model.as_deref();
        let mut models = vec![(None, "Default".to_string())];
        let mut older = Vec::new();
        for model in self.options.models() {
            let list = if model.older { &mut older } else { &mut models };
            list.push((Some(model.id.clone()), model.label.clone()));
        }
        if !codex && self.options.models().is_empty() {
            models.extend(
                CLAUDE_ALIASES.map(|(model, label)| (Some(model.to_string()), label.to_string())),
            );
        }
        let (active_model, choices) = if codex {
            let model = if current.is_none() && self.options.apply_model {
                self.options.default_model()
            } else {
                self.options.model_or_default(reported)
            };
            let label = self
                .options
                .models()
                .iter()
                .find(|model| Some(&model.id) == current.as_ref())
                .map(|model| model.label.clone())
                .or_else(|| current.clone())
                .or_else(|| model.map(|model| model.label.clone()))
                .or_else(|| reported.map(model_name))
                .unwrap_or_else(|| "Default model".to_string());
            (
                label,
                model.map_or_else(Vec::new, |model| model.efforts.clone()),
            )
        } else {
            (
                self.options.claude_label(reported),
                self.options.claude_efforts(reported),
            )
        };
        let mut efforts = vec![(None, "Default".to_string())];
        efforts.extend(choices.into_iter().map(|effort| {
            let label = effort_name(&effort);
            (Some(effort), label)
        }));
        let current_effort = self.options.effort.clone();
        let active_effort = current_effort.as_deref().map(effort_name);
        let owner = cx.entity().downgrade();
        let failure = self
            .options
            .catalog
            .as_ref()
            .and_then(|result| result.as_ref().err())
            .cloned();
        let loading = self.options.catalog_task.is_some();
        let agent = if codex { "Codex" } else { "Claude" };
        let theme = cx.theme().clone();
        let parts = std::iter::once(div().text_color(theme.foreground).child(active_model)).chain(
            active_effort.map(|effort| div().text_color(theme.muted_foreground).child(effort)),
        );
        chevron_trigger("chat-model", busy, &theme, parts)
            .tooltip(if busy {
                "The model can change once this turn ends".to_string()
            } else {
                failure
                    .clone()
                    .unwrap_or_else(|| "Model and effort for the next turn".to_string())
            })
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, window, cx| {
                menu = menu.label("Model");
                if loading {
                    menu = menu.item(
                        PopupMenuItem::new(format!("Loading {agent} models…")).disabled(true),
                    );
                }
                if failure.is_some() {
                    let owner = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("Retry loading {agent} models")).on_click(
                            move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.options.catalog = None;
                                    this.load_models(cx);
                                    cx.notify();
                                });
                            },
                        ),
                    );
                }
                menu = model_items(menu, &models, &current, &owner);
                if !older.is_empty() {
                    let (older, current, owner) = (older.clone(), current.clone(), owner.clone());
                    menu = menu.submenu("Older models", window, cx, move |menu, _, _| {
                        model_items(menu, &older, &current, &owner)
                    });
                }
                if efforts.len() > 1 {
                    menu = menu.separator().label("Effort");
                    for (id, label) in &efforts {
                        let owner = owner.clone();
                        let value = id.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label.clone())
                                .checked(id == &current_effort)
                                .on_click(move |_, _, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.change_option(false, value.clone(), cx)
                                    });
                                }),
                        );
                    }
                }
                menu
            })
    }
}

impl ChatSession {
    /// Claude's permission mode or Codex's access policy: a dropdown by
    /// Send that opens upward (the composer sits at the window's bottom),
    /// each choice with what it means.
    pub(super) fn render_mode_options(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let owner = cx.entity().downgrade();
        match &self.backend {
            Backend::Claude { mode: current, .. } => {
                let current = *current;
                setting_trigger("chat-mode", "Mode", current.label(), false, &theme)
                    .tooltip(mode_description(current))
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                        for mode in PermissionMode::ALL {
                            let owner = owner.clone();
                            menu = menu.item(
                                described_item(mode.label(), mode_description(mode))
                                    .checked(mode == current)
                                    .on_click(move |_, _, cx| {
                                        let _ =
                                            owner.update(cx, |this, cx| this.set_mode(mode, cx));
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element()
            }
            Backend::Codex {
                policy: current, ..
            } => {
                let current = *current;
                setting_trigger("chat-policy", "Access", current.label(), false, &theme)
                    .tooltip(format!(
                        "{} · approvals {}, sandbox {} · applies from the next turn",
                        current.description(),
                        current.approval_policy(),
                        current.sandbox_mode()
                    ))
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                        for policy in Policy::ALL {
                            let owner = owner.clone();
                            menu = menu.item(
                                described_item(policy.label(), policy.description())
                                    .checked(policy == current)
                                    .on_click(move |_, _, cx| {
                                        let _ = owner
                                            .update(cx, |this, cx| this.set_policy(policy, cx));
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element()
            }
        }
    }
}

/// Adds a row per model, the chosen one checked; a click picks it.
fn model_items(
    menu: PopupMenu,
    models: &[(Option<String>, String)],
    current: &Option<String>,
    owner: &WeakEntity<ChatSession>,
) -> PopupMenu {
    models.iter().fold(menu, |menu, (id, label)| {
        let owner = owner.clone();
        let value = id.clone();
        menu.item(
            PopupMenuItem::new(label.clone())
                .checked(id == current)
                .on_click(move |_, _, cx| {
                    let _ =
                        owner.update(cx, |this, cx| this.change_option(true, value.clone(), cx));
                }),
        )
    })
}

/// A setting as a dropdown's trigger (the composer's, Settings' sounds):
/// its name muted, its value in the text color, then a chevron.
pub(crate) fn setting_trigger(
    id: &'static str,
    name: &'static str,
    value: impl Into<SharedString>,
    disabled: bool,
    theme: &Theme,
) -> Button {
    chevron_trigger(
        id,
        disabled,
        theme,
        [
            div().text_color(theme.muted_foreground).child(name),
            div().text_color(theme.foreground).child(value.into()),
        ],
    )
}

/// A dropdown's trigger in the composer: its parts, then a chevron.
fn chevron_trigger(
    id: &'static str,
    disabled: bool,
    theme: &Theme,
    parts: impl IntoIterator<Item = Div>,
) -> Button {
    Button::new(id).small().ghost().disabled(disabled).child(
        h_flex()
            .gap_1()
            .items_center()
            .when(disabled, |row| row.opacity(0.5))
            .children(parts)
            .child(
                gpui_kit::component::Icon::new(gpui_kit::assets::IconName::ChevronDown)
                    .xsmall()
                    .text_color(theme.muted_foreground),
            ),
    )
}

/// A menu choice with what it means under it.
fn described_item(name: &'static str, about: &'static str) -> PopupMenuItem {
    PopupMenuItem::element(move |_, cx| {
        v_flex().py_0p5().child(div().text_sm().child(name)).child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(about),
        )
    })
}

/// What a permission mode lets Claude do.
fn mode_description(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Default => "Ask before edits and commands",
        PermissionMode::AcceptEdits => "Accept file edits, ask for commands",
        PermissionMode::Plan => "Plan only, no changes",
        PermissionMode::Auto => "Claude decides; a safety check blocks risky actions",
        PermissionMode::BypassPermissions => "Never ask (careful)",
    }
}

/// "claude-opus-5-5" → "Opus 5.5": a Claude model id as people say it.
/// Anything else (Codex ids, aliases) stays as it is.
fn model_name(id: &str) -> String {
    let (base, wide) = match id.strip_suffix("[1m]") {
        Some(base) => (base, " 1M"),
        None => (id, ""),
    };
    let Some(rest) = base.strip_prefix("claude-") else {
        return id.to_string();
    };
    let mut family = None;
    let mut version = Vec::new();
    for part in rest.split('-') {
        if part.chars().all(|c| c.is_ascii_digit()) {
            // Version numbers; snapshot dates (20250929) are left out.
            if part.len() <= 2 {
                version.push(part);
            }
        } else if family.is_none() {
            family = Some(part);
        } else {
            return id.to_string();
        }
    }
    let Some(family) = family else {
        return id.to_string();
    };
    let mut chars = family.chars();
    let name: String = chars
        .next()
        .map(|first| first.to_ascii_uppercase())
        .into_iter()
        .chain(chars)
        .collect();
    if version.is_empty() {
        format!("{name}{wide}")
    } else {
        format!("{name} {}{wide}", version.join("."))
    }
}

/// "xhigh" → "Extra high": an effort level as the menu shows it.
fn effort_name(effort: &str) -> String {
    if effort == "xhigh" {
        return "Extra high".to_string();
    }
    let mut chars = effort.chars();
    chars
        .next()
        .map(|first| first.to_ascii_uppercase())
        .into_iter()
        .chain(chars)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{AgentOptions, CLAUDE_EFFORTS, Model, effort_name, model_name};

    fn claude(chosen: Option<&str>) -> AgentOptions {
        let model = |id: &str, resolved: &str, label: &str, efforts: &[&str]| Model {
            id: id.into(),
            resolved: resolved.into(),
            label: label.into(),
            efforts: efforts.iter().map(|effort| effort.to_string()).collect(),
            default_effort: None,
            is_default: id == "opus",
            older: id != "opus",
        };
        AgentOptions {
            model: chosen.map(str::to_string),
            catalog: Some(Ok(vec![
                model("opus", "claude-opus-5-6", "Opus 5.6", &["low", "max"]),
                model("claude-haiku-4-5", "claude-haiku-4-5", "Haiku 4.5", &[]),
            ])),
            ..Default::default()
        }
    }

    #[test]
    fn claudes_model_is_the_chosen_one_else_the_one_it_reports() {
        let old = Some("claude-opus-5-5");
        assert_eq!(claude(Some("opus")).claude_label(old), "Opus 5.6");
        assert_eq!(
            claude(None).claude_label(Some("claude-opus-5-6")),
            "Opus 5.6"
        );
        // Not listed: never the default's name in its place.
        assert_eq!(claude(None).claude_label(old), "Opus 5.5");
        assert_eq!(claude(Some("sonnet")).claude_label(old), "Sonnet");
        assert_eq!(claude(None).claude_label(None), "Default model");
    }

    #[test]
    fn claudes_efforts_follow_the_model() {
        assert_eq!(claude(Some("opus")).claude_efforts(None), ["low", "max"]);
        assert!(
            claude(Some("claude-haiku-4-5"))
                .claude_efforts(None)
                .is_empty()
        );
        assert_eq!(claude(None).claude_efforts(None), ["low", "max"]);
        assert_eq!(
            claude(None).claude_efforts(Some("claude-opus-5-5")),
            CLAUDE_EFFORTS
        );
    }

    #[test]
    fn claude_models_read_as_names() {
        assert_eq!(model_name("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(model_name("claude-sonnet-4-5-20250929"), "Sonnet 4.5");
        assert_eq!(model_name("claude-3-5-haiku-20241022"), "Haiku 3.5");
        assert_eq!(model_name("claude-opus-5-5[1m]"), "Opus 5.5 1M");
        assert_eq!(model_name("gpt-5.5-codex"), "gpt-5.5-codex");
        assert_eq!(model_name("opus"), "opus");
    }

    #[test]
    fn efforts_read_as_words() {
        assert_eq!(effort_name("xhigh"), "Extra high");
        assert_eq!(effort_name("medium"), "Medium");
        assert_eq!(effort_name(""), "");
    }
}
