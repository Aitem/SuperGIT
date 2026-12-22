//! The models Claude Code offers: the `models` of its answer to
//! `initialize` (what `/model` lists), read without calling a model.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use sg_agents::models::Model;

/// The value of the row that stands for "no model chosen".
const DEFAULT: &str = "default";

/// Reads the models a session in `cwd` can use with `program` (`claude`
/// from PATH by default). The settings that apply there count
/// (`availableModels` narrows the list), but none of their hooks run.
/// Blocks: call it off the UI thread.
pub fn list(program: Option<PathBuf>, cwd: &Path, timeout: Duration) -> Result<Vec<Model>> {
    let [initialize] = crate::query::ask(
        program,
        cwd,
        &["--settings", r#"{"disableAllHooks":true}"#],
        [json!({ "subtype": "initialize" })],
        timeout,
    )
    .context("Claude Code did not list its models")?;
    parse(&initialize).context("Claude Code did not list its models")
}

/// The rows of `models`. The one for the default is not a model of its own:
/// it marks the first row it resolves to.
fn parse(initialize: &Value) -> Option<Vec<Model>> {
    let rows = initialize.get("models")?.as_array()?;
    let mut models: Vec<Model> = rows.iter().filter_map(model).collect();
    let default = models
        .iter()
        .position(|model| model.id == DEFAULT)
        .map(|at| models.remove(at));
    if let Some(default) = default
        && let Some(model) = models
            .iter_mut()
            .find(|model| model.resolved == default.resolved)
    {
        model.is_default = true;
    }
    (!models.is_empty()).then_some(models)
}

fn model(row: &Value) -> Option<Model> {
    let word = |key: &str| row.get(key).and_then(Value::as_str);
    let id = word("value")?;
    Some(Model {
        id: id.to_string(),
        resolved: word("resolvedModel").unwrap_or(id).to_string(),
        label: word("displayName").unwrap_or(id).to_string(),
        efforts: row
            .get("supportedEffortLevels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|effort| effort.as_str().map(str::to_string))
            .collect(),
        default_effort: None,
        is_default: false,
        older: row
            .get("overflow")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_models_and_marks_the_default() {
        // As Claude Code 2.1.355 answers (trimmed).
        let initialize = json!({"models": [
            {"value": "default", "resolvedModel": "claude-opus-5-6",
             "displayName": "Default (recommended)", "supportedEffortLevels": ["low", "max"]},
            {"value": "opus", "resolvedModel": "claude-opus-5-6", "displayName": "Opus 5.6",
             "supportedEffortLevels": ["low", "max"]},
            {"value": "claude-haiku-4-5-20251001", "resolvedModel": "claude-haiku-4-5-20251001",
             "displayName": "Haiku 4.5", "overflow": true},
        ]});
        assert_eq!(
            parse(&initialize).expect("models"),
            [
                Model {
                    id: "opus".into(),
                    resolved: "claude-opus-5-6".into(),
                    label: "Opus 5.6".into(),
                    efforts: vec!["low".into(), "max".into()],
                    default_effort: None,
                    is_default: true,
                    older: false,
                },
                Model {
                    id: "claude-haiku-4-5-20251001".into(),
                    resolved: "claude-haiku-4-5-20251001".into(),
                    label: "Haiku 4.5".into(),
                    efforts: Vec::new(),
                    default_effort: None,
                    is_default: false,
                    older: true,
                },
            ]
        );
    }

    #[test]
    fn an_answer_without_models_is_no_list() {
        assert_eq!(parse(&json!({"account": {}})), None);
        assert_eq!(parse(&json!({"models": []})), None);
    }
}
