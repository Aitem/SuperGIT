//! The signed-in account and its plan's usage limits: a `claude -p`
//! stream-json process asked two control requests, `initialize` (its
//! `account`) and `get_usage` (`rate_limits.limits`, the rows `/usage`
//! shows), then stopped. No model is called; as for summaries, it keeps no
//! session, has no tools or MCP servers and reads none of the user's
//! settings (none of their hooks run), in the temporary directory.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use sg_agents::limits::{Limit, Limits, Severity};

const INITIALIZE: &str = "usage-initialize";
const GET_USAGE: &str = "usage-get";

/// Reads the account and its limits with `program` (`claude` from PATH by
/// default), giving up after `timeout`. Blocks: call it off the UI thread.
pub fn read(program: Option<PathBuf>, timeout: Duration) -> Result<Limits> {
    let program = program.unwrap_or_else(|| PathBuf::from("claude"));
    let cwd = std::env::temp_dir();
    let mut child = Command::new(&program)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--tools",
            "",
            "--strict-mcp-config",
            "--setting-sources",
            "",
        ])
        .current_dir(&cwd)
        .env("PWD", &cwd)
        // Not a session of the Claude Code SuperGIT may run under.
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot start `{}`", program.display()))?;
    let answers = ask(&mut child, timeout);
    // The CLI waits for turns until its stdin closes: done with it.
    let _ = child.kill();
    let _ = child.wait();
    let (initialize, usage) = answers?;
    Ok(parse(&initialize, &usage))
}

/// Sends both requests (stdin stays open: the CLI quits on its end before
/// answering) and waits for their answers.
fn ask(child: &mut std::process::Child, timeout: Duration) -> Result<(Value, Value)> {
    let mut stdin = child.stdin.take().context("no stdin")?;
    for (id, request) in [
        (INITIALIZE, json!({ "subtype": "initialize" })),
        (
            GET_USAGE,
            json!({ "subtype": "get_usage", "skip_behaviors": true }),
        ),
    ] {
        let line = json!({ "type": "control_request", "request_id": id, "request": request });
        writeln!(stdin, "{line}")?;
    }
    stdin.flush()?;
    let stdout = child.stdout.take().context("no stdout")?;
    let (tx, lines) = mpsc::channel();
    std::thread::Builder::new()
        .name("claude-usage".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line)
                    && tx.send(v).is_err()
                {
                    return;
                }
            }
        })?;
    let deadline = Instant::now() + timeout;
    let (mut initialize, mut usage) = (None, None);
    while initialize.is_none() || usage.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        let v = match lines.recv_timeout(left) {
            Ok(v) => v,
            Err(RecvTimeoutError::Timeout) => bail!("Claude Code did not say its limits in time"),
            Err(RecvTimeoutError::Disconnected) => {
                bail!("Claude Code quit before it said its limits")
            }
        };
        let Some(response) = v
            .get("response")
            .filter(|_| v.get("type").and_then(Value::as_str) == Some("control_response"))
        else {
            continue;
        };
        let slot = match response.get("request_id").and_then(Value::as_str) {
            Some(INITIALIZE) => &mut initialize,
            Some(GET_USAGE) => &mut usage,
            _ => continue,
        };
        if response.get("subtype").and_then(Value::as_str) == Some("error") {
            let error = response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("an error");
            bail!("Claude Code could not say its limits: {error}");
        }
        *slot = Some(response.get("response").cloned().unwrap_or(Value::Null));
    }
    Ok((
        initialize.unwrap_or(Value::Null),
        usage.unwrap_or(Value::Null),
    ))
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
