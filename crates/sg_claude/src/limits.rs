//! The signed-in account and its plan's usage limits: a `claude -p`
//! stream-json process asked two control requests, `initialize` (its
//! `account`) and `get_usage` (`rate_limits.limits`, the rows `/usage`
//! shows), then stopped. No model is called; as for summaries, it keeps no
//! session, has no tools or MCP servers and reads none of the user's
//! settings (none of their hooks run), in the temporary directory.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use sg_agents::limits::{Limit, Limits, Severity};

/// Reads the account and its limits with `program` (`claude` from PATH by
/// default), giving up after `timeout`. Blocks: call it off the UI thread.
pub fn read(program: Option<PathBuf>, timeout: Duration) -> Result<Limits> {
    let [initialize, usage] = crate::query::ask(
        program,
        &std::env::temp_dir(),
        &["--setting-sources", ""],
        [
            json!({ "subtype": "initialize" }),
            json!({ "subtype": "get_usage", "skip_behaviors": true }),
        ],
        timeout,
    )
    .context("Claude Code did not say its limits")?;
    Ok(parse(&initialize, &usage))
}

/// The answers to `initialize` and `get_usage`. Rows scoped to one model
/// or surface (a weekly limit of Fable alone) are left out: the plan's
/// session and week are what binds.
fn parse(initialize: &Value, usage: &Value) -> Limits {
    let email = initialize
        .pointer("/account/email")
        .and_then(Value::as_str)
        .filter(|email| !email.is_empty())
        .map(str::to_string);
    let windows = usage
        .pointer("/rate_limits/limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|row| row.get("scope").is_none_or(Value::is_null))
        .filter_map(limit)
        .collect();
    Limits { email, windows }
}

fn limit(row: &Value) -> Option<Limit> {
    let percent = row
        .get("percent_precise")
        .and_then(Value::as_f64)
        .or_else(|| row.get("percent").and_then(Value::as_f64))?;
    let word = |key: &str| row.get(key).and_then(Value::as_str);
    let label = match (word("kind"), word("group")) {
        (Some("session"), _) | (_, Some("session")) => "Current session".to_string(),
        (Some("weekly_all"), _) | (_, Some("weekly")) => "Current week".to_string(),
        (Some(kind), _) => kind.replace('_', " "),
        (None, _) => return None,
    };
    Some(Limit {
        label,
        percent,
        resets_at: word("resets_at").and_then(time),
        severity: word("severity")
            .and_then(Severity::parse)
            .unwrap_or_else(|| Severity::of_percent(percent)),
    })
}

fn time(text: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_account_and_the_plans_rows() {
        // As Claude Code 2.1.346 answers (trimmed).
        let initialize = json!({
            "account": {"email": "dev@example.com", "organization": "dev@example.com's Organization",
                        "subscriptionType": "Claude Max", "apiProvider": "firstParty"},
        });
        let usage = json!({
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "limits": [
                    {"kind": "session", "group": "session", "percent": 12, "percent_precise": 11.6,
                     "severity": "normal", "resets_at": "2026-12-18T13:00:00+00:00", "scope": null,
                     "is_active": true},
                    {"kind": "weekly_all", "group": "weekly", "percent": 81, "severity": "warning",
                     "resets_at": "2026-12-19T00:00:00+00:00", "scope": null, "is_active": true},
                    {"kind": "weekly_scoped", "group": "weekly", "percent": 0, "severity": "normal",
                     "resets_at": "2026-12-19T00:00:00+00:00", "is_active": false,
                     "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null}},
                ],
                "meter": {"show_from": 70, "warning": 75, "critical": 90},
            },
        });
        let read = parse(&initialize, &usage);
        assert_eq!(read.email.as_deref(), Some("dev@example.com"));
        let rows: Vec<_> = read
            .windows
            .iter()
            .map(|l| (l.label.as_str(), l.percent, l.severity))
            .collect();
        assert_eq!(
            rows,
            [
                ("Current session", 11.6, Severity::Normal),
                ("Current week", 81., Severity::Warning),
            ]
        );
        let reset = read.windows[1].resets_at.expect("a reset time");
        assert_eq!(
            reset
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("after the epoch")
                .as_secs(),
            1_797_638_400
        );
    }

    #[test]
    fn an_api_key_has_no_plan_rows() {
        let initialize = json!({"account": {"apiProvider": "firstParty"}});
        let usage = json!({"rate_limits_available": false, "rate_limits": null});
        assert_eq!(parse(&initialize, &usage), Limits::default());
    }
}
