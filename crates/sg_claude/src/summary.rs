//! One sentence on what a turn did, for a notification: Claude Haiku through
//! a one-shot `claude -p` that keeps no session, has no tools or MCP servers
//! and reads none of the user's settings (so none of their hooks run), in
//! the temporary directory (no project's `CLAUDE.md` or hooks either).

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use sg_agents::digest::TurnDigest;

const MODEL: &str = "haiku";

const INSTRUCTIONS: &str = "You write the text of a desktop notification about a coding agent's \
finished turn. Reply with one short sentence, at most 12 words, saying what the agent did or \
found. Write it in the language of the user's request. Past tense, as the agent \
(\"Added…\", \"Fixed…\"). No preamble, quotes, Markdown or trailing period.";

/// The request and the reply are cut to this many characters: the gist is
/// at their start, and the call stays fast and cheap.
const REQUEST_CHARS: usize = 1_000;
const REPLY_CHARS: usize = 4_000;

/// What the model reads.
fn prompt(digest: &TurnDigest) -> Option<String> {
    let reply = digest
        .reply
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())?;
    let mut prompt = String::new();
    if let Some(request) = digest.request.as_deref().map(str::trim)
        && !request.is_empty()
    {
        prompt.push_str("The user's request:\n");
        prompt.push_str(&head(request, REQUEST_CHARS));
        prompt.push_str("\n\n");
    }
    prompt.push_str("The agent's final message:\n");
    prompt.push_str(&head(reply, REPLY_CHARS));
    Some(prompt)
}

fn head(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// The model's answer as one notification line.
fn tidy(answer: &str) -> Option<String> {
    let line = answer.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '*' | '«' | '»' | '“' | '”'))
        .trim()
        .trim_end_matches('.')
        .trim_end();
    if line.is_empty() {
        return None;
    }
    Some(head(line, 160))
}

/// Summarize `digest` in a sentence with `program` (`claude` from PATH by
/// default), giving up after `timeout`. Blocks: call it off the UI thread.
pub fn one_sentence(
    digest: &TurnDigest,
    program: Option<PathBuf>,
    timeout: Duration,
) -> Result<String> {
    let Some(prompt) = prompt(digest) else {
        bail!("the turn has no reply to summarize");
    };
    let program = program.unwrap_or_else(|| PathBuf::from("claude"));
    let cwd = std::env::temp_dir();
    let mut child = Command::new(&program)
        .args([
            "-p",
            "--model",
            MODEL,
            "--no-session-persistence",
            "--tools",
            "",
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--system-prompt",
            INSTRUCTIONS,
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

    // The prompt is far below a pipe's buffer: write it whole, then close.
    let written = child
        .stdin
        .take()
        .context("no stdin")
        .and_then(|mut stdin| Ok(stdin.write_all(prompt.as_bytes())?));
    let mut stdout = child.stdout.take().context("no stdout")?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("summary".into())
        .spawn(move || {
            let mut answer = String::new();
            let read = stdout.read_to_string(&mut answer).map(|_| answer);
            let _ = tx.send(read);
        })?;
    let answer = match written.and_then(|()| Ok(rx.recv_timeout(timeout)?)) {
        Ok(answer) => answer,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.context("no summary in time"));
        }
    };
    let status = child.wait()?;
    let answer = answer?;
    if !status.success() {
        bail!("`claude -p` failed ({status})");
    }
    tidy(&answer).context("an empty summary")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_needs_a_reply_and_cuts_by_characters() {
        assert_eq!(prompt(&TurnDigest::default()), None);
        let digest = TurnDigest {
            request: Some("Почини".repeat(500)),
            reply: Some("Готово.".into()),
            pending_tool: None,
        };
        let prompt = prompt(&digest).expect("prompt");
        assert!(prompt.starts_with("The user's request:\nПочини"));
        assert!(prompt.contains("…\n\nThe agent's final message:\nГотово."));
    }

    #[test]
    fn tidy_keeps_one_plain_line() {
        assert_eq!(
            tidy("\n«Добавил саммари в уведомления.»\nmore").as_deref(),
            Some("Добавил саммари в уведомления")
        );
        assert_eq!(tidy("  \n "), None);
        assert_eq!(tidy("\"\"").as_deref(), None);
    }

    #[test]
    fn a_missing_program_fails_fast() {
        let digest = TurnDigest {
            reply: Some("Done.".into()),
            ..TurnDigest::default()
        };
        let program = Some(PathBuf::from("/nonexistent/claude"));
        assert!(one_sentence(&digest, program, Duration::from_secs(1)).is_err());
    }

    /// Costs a fraction of a cent: `cargo test -p sg_claude -- --ignored`.
    #[test]
    #[ignore = "runs the real claude CLI"]
    fn summarizes_with_the_real_cli() {
        let digest = TurnDigest {
            request: Some("Покажи в уведомлениях, что сделал агент".into()),
            reply: Some(
                "Готово. Уведомления теперь показывают проект и ветку в заголовке, а в тексте — \
                 одно предложение о сделанном."
                    .into(),
            ),
            pending_tool: None,
        };
        let sentence = one_sentence(&digest, None, Duration::from_secs(30)).expect("summary");
        assert!(
            !sentence.is_empty() && !sentence.contains('\n'),
            "{sentence}"
        );
    }
}
