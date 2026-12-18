//! The signed-in account and its plan's usage limits: a short-lived app
//! server asked `account/read` (the email) and `account/rateLimits/read`
//! (the windows: five hours and a week on ChatGPT plans). No agent starts.

use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Result, bail};
use serde_json::{Value, json};
use sg_agents::limits::{Limit, Limits, Severity};

use crate::install;
use crate::process::{Client, initialize_params};

/// Reads the account and its limits with `program` (the lookup of
/// `install::locate` by default). Blocks: call it off the UI thread.
pub fn read(program: Option<&Path>) -> Result<Limits> {
    let program = match program {
        Some(program) => install::locate_in(&[program.to_path_buf()])?.program,
        None => install::locate()?.program,
    };
    let mut client = Client::start(&program, &std::env::temp_dir())?;
    client.call("initialize", initialize_params(false))?;
    client.notify(&json!({ "method": "initialized" }))?;
    let account = client.call("account/read", json!({ "refreshToken": false }))?;
    if account.get("account").is_none_or(Value::is_null) {
        bail!("Codex is not signed in: run `codex login` in a terminal");
    }
    let limits = client.call(
        "account/rateLimits/read",
        json!({ "excludeResetCreditDetails": true }),
    )?;
    Ok(parse(&account, &limits))
}

/// The answers to `account/read` and `account/rateLimits/read`: Codex's own
/// limit (`rateLimitsByLimitId.codex`, else the single-bucket view), its
/// primary window then its secondary.
fn parse(account: &Value, limits: &Value) -> Limits {
    let email = account
        .pointer("/account/email")
        .and_then(Value::as_str)
        .filter(|email| !email.is_empty())
        .map(str::to_string);
    let snapshot = limits
        .pointer("/rateLimitsByLimitId/codex")
        .filter(|v| !v.is_null())
        .or_else(|| limits.get("rateLimits"));
    let windows = ["primary", "secondary"]
        .into_iter()
        .filter_map(|key| window(snapshot?.get(key)?))
        .collect();
    Limits { email, windows }
}

fn window(v: &Value) -> Option<Limit> {
    let percent = v.get("usedPercent")?.as_f64()?;
    let minutes = v.get("windowDurationMins").and_then(Value::as_u64);
    Some(Limit {
        label: label(minutes),
        percent,
        resets_at: v
            .get("resetsAt")
            .and_then(Value::as_u64)
            .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
        severity: Severity::of_percent(percent),
    })
}

/// A window by its length, as Codex's `/status` names them ("5h limit",
/// "Weekly limit").
fn label(minutes: Option<u64>) -> String {
    match minutes {
        Some(10_080) => "Weekly limit".to_string(),
        Some(1_440) => "Daily limit".to_string(),
        Some(m) if m % 1_440 == 0 => format!("{}d limit", m / 1_440),
        Some(m) if m % 60 == 0 => format!("{}h limit", m / 60),
        Some(m) => format!("{m} min limit"),
        None => "Limit".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_account_and_both_windows() {
        // As Codex 0.172 answers (trimmed).
        let account = json!({"account": {"type": "chatgpt", "email": "dev@example.com",
            "planType": "team", "workspaceName": "Example"}, "requiresOpenaiAuth": true});
        let snapshot = json!({"limitId": "codex", "primary": {"usedPercent": 3,
            "windowDurationMins": 300, "resetsAt": 1_797_599_241_u64}, "secondary": {"usedPercent": 91,
            "windowDurationMins": 10_080, "resetsAt": 1_798_039_308_u64}, "planType": "team"});
        let limits = json!({"ordinaryUsageAllowed": true, "rateLimits": snapshot,
            "rateLimitsByLimitId": {"codex": snapshot}, "accountId": "x"});
        let read = parse(&account, &limits);
        assert_eq!(read.email.as_deref(), Some("dev@example.com"));
        let rows: Vec<_> = read
            .windows
            .iter()
            .map(|l| (l.label.as_str(), l.percent, l.severity))
            .collect();
        assert_eq!(
            rows,
            [
                ("5h limit", 3., Severity::Normal),
                ("Weekly limit", 91., Severity::Critical),
            ]
        );
        assert_eq!(
            read.windows[0].resets_at,
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_599_241))
        );
    }

    #[test]
    fn falls_back_to_the_single_bucket_and_skips_missing_windows() {
        let account = json!({"account": {"type": "apiKey"}});
        let limits = json!({"rateLimits": {"primary": {"usedPercent": 40.5,
            "windowDurationMins": null, "resetsAt": null}, "secondary": null},
            "rateLimitsByLimitId": null});
        let read = parse(&account, &limits);
        assert_eq!(read.email, None);
        assert_eq!(read.windows.len(), 1);
        assert_eq!(read.windows[0].label, "Limit");
        assert_eq!(read.windows[0].resets_at, None);
        assert_eq!(label(Some(120)), "2h limit");
        assert_eq!(label(Some(45)), "45 min limit");
    }
}
