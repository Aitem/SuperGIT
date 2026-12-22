//! Control requests to a `claude -p` stream-json process of their own, which
//! is stopped once it answered. No model is called; it keeps no session and
//! has no tools or MCP servers.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};

/// The answers to `requests`, in their order, from `program` (`claude` from
/// PATH by default) started in `cwd` with `args` added. Gives up after
/// `timeout`. Blocks: call it off the UI thread.
pub(crate) fn ask<const N: usize>(
    program: Option<PathBuf>,
    cwd: &Path,
    args: &[&str],
    requests: [Value; N],
    timeout: Duration,
) -> Result<[Value; N]> {
    let program = program.unwrap_or_else(|| PathBuf::from("claude"));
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
        ])
        .args(args)
        .current_dir(cwd)
        .env("PWD", cwd)
        // Not a session of the Claude Code SuperGIT may run under.
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot start `{}`", program.display()))?;
    let answers = exchange(&mut child, requests, timeout);
    // The CLI waits for turns until its stdin closes: done with it.
    let _ = child.kill();
    let _ = child.wait();
    answers
}

/// Sends the requests (stdin stays open: the CLI quits on its end before
/// answering) and waits for their answers.
fn exchange<const N: usize>(
    child: &mut Child,
    requests: [Value; N],
    timeout: Duration,
) -> Result<[Value; N]> {
    let mut stdin = child.stdin.take().context("no stdin")?;
    for (index, request) in requests.iter().enumerate() {
        let line = json!({
            "type": "control_request",
            "request_id": request_id(index),
            "request": request,
        });
        writeln!(stdin, "{line}")?;
    }
    stdin.flush()?;
    let stdout = child.stdout.take().context("no stdout")?;
    let (tx, lines) = mpsc::channel();
    std::thread::Builder::new()
        .name("claude-query".into())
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
    let mut answers = [const { None }; N];
    while answers.iter().any(Option::is_none) {
        let left = deadline.saturating_duration_since(Instant::now());
        let v = match lines.recv_timeout(left) {
            Ok(v) => v,
            Err(RecvTimeoutError::Timeout) => bail!("Claude Code did not answer in time"),
            Err(RecvTimeoutError::Disconnected) => bail!("Claude Code quit before it answered"),
        };
        let Some(response) = v
            .get("response")
            .filter(|_| v.get("type").and_then(Value::as_str) == Some("control_response"))
        else {
            continue;
        };
        let id = response.get("request_id").and_then(Value::as_str);
        let Some(index) = (0..N).find(|index| id == Some(request_id(*index).as_str())) else {
            continue;
        };
        if response.get("subtype").and_then(Value::as_str) == Some("error") {
            let error = response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("an error");
            bail!("Claude Code answered: {error}");
        }
        answers[index] = Some(response.get("response").cloned().unwrap_or(Value::Null));
    }
    Ok(answers.map(Option::unwrap_or_default))
}

fn request_id(index: usize) -> String {
    format!("query-{index}")
}
