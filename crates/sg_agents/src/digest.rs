//! What a turn came to, for a notification: the user's request, the agent's
//! last message and the call it waits on, from a live conversation or from
//! the end of a transcript (an agent's own TUI).

use std::fs::File;
use std::path::Path;

use serde_json::Value;

/// The latest turn of a conversation, as far as a notification needs it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TurnDigest {
    /// What the user asked for: the latest prompt.
    pub request: Option<String>,
    /// The agent's last message in that turn.
    pub reply: Option<String>,
    /// The tool call the turn stopped at (name, input): a permission prompt
    /// or a question in a TUI.
    pub pending_tool: Option<(String, Value)>,
}

impl TurnDigest {
    /// The reply's opening as plain text, about a sentence: what a
    /// notification says when no model summarizes the turn.
    pub fn opening(&self) -> Option<String> {
        self.reply.as_deref().and_then(|reply| opening(reply, 140))
    }
}

/// The first sentences of a Markdown `text`, plain and on one line, until
/// they say something (a bare "Done." does not) or reach `max` characters.
/// Code blocks, tables and rules are skipped; headings and list items count
/// as text.
pub fn opening(text: &str, max: usize) -> Option<String> {
    let mut out = String::new();
    let mut in_code = false;
    'lines: for line in text.lines() {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if in_code
            || line.is_empty()
            || line.starts_with('|')
            || line
                .chars()
                .all(|c| matches!(c, '-' | '*' | '_' | '=' | ' '))
        {
            continue;
        }
        let plain = plain_line(line);
        if plain.is_empty() {
            continue;
        }
        for sentence in sentences(&plain) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(sentence);
            if out.chars().count() >= 40 {
                break 'lines;
            }
        }
    }
    let out = out.trim().trim_end_matches(':').trim_end();
    if out.is_empty() {
        return None;
    }
    Some(if out.chars().count() > max {
        let cut: String = out.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    } else {
        out.to_string()
    })
}

/// A Markdown line without its block marker (`#`, `-`, `1.`, `>`) and
/// emphasis/code marks.
fn plain_line(line: &str) -> String {
    let mut rest = line.trim_start_matches(['#', '>']).trim_start();
    for marker in ["- ", "* ", "+ ", "• "] {
        if let Some(stripped) = rest.strip_prefix(marker) {
            rest = stripped;
        }
    }
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits > 0
        && let Some(stripped) = rest[digits..]
            .strip_prefix(". ")
            .or_else(|| rest[digits..].strip_prefix(") "))
    {
        rest = stripped;
    }
    rest.replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `text` cut after each sentence end (`.`, `!`, `?`, `…` before a space).
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if matches!(c, '.' | '!' | '?' | '…')
            && chars.peek().is_some_and(|(_, next)| next.is_whitespace())
        {
            let end = i + c.len_utf8();
            out.push(text[start..end].trim());
            start = end;
        }
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

const TAIL_BYTES: u64 = 512 * 1024;

/// The latest turn of a Claude Code transcript (its last 512 KiB).
pub fn claude_last_turn(transcript: &Path) -> Option<TurnDigest> {
    let mut file = File::open(transcript).ok()?;
    let len = file.metadata().ok()?.len();
    let tail = crate::read_range(&mut file, len.saturating_sub(TAIL_BYTES), len)?;
    Some(claude_turn(&tail))
}

/// Walk the transcript lines back to the latest real prompt: the last text
/// the agent wrote after it, and the tool call it ended on.
fn claude_turn(tail: &str) -> TurnDigest {
    let mut digest = TurnDigest::default();
    // Until a later record shows otherwise, the last call is still waiting.
    let mut answered = false;
    // The first line may be cut, which just fails to parse.
    for line in tail.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("isSidechain") == Some(&Value::Bool(true)) {
            continue;
        }
        match v.get("type").and_then(Value::as_str) {
            Some("user") => {
                if let Some(prompt) = crate::prompt_text(&v) {
                    digest.request = Some(prompt);
                    break;
                }
                answered = true;
            }
            Some("assistant") => {
                let blocks = v.pointer("/message/content").and_then(Value::as_array);
                for block in blocks.into_iter().flatten().rev() {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") if digest.reply.is_none() => {
                            digest.reply = block
                                .get("text")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|t| !t.is_empty())
                                .map(String::from);
                        }
                        Some("tool_use") if !answered && digest.reply.is_none() => {
                            answered = true;
                            digest.pending_tool = block
                                .get("name")
                                .and_then(Value::as_str)
                                .map(|name| (name.to_string(), block["input"].clone()));
                        }
                        _ => {}
                    }
                }
                answered = true;
            }
            _ => {}
        }
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_reads_past_a_bare_done_and_markdown() {
        let text = "## Готово.\n\n**Добавил** `micro summary` в уведомления. Тесты проходят.\n";
        assert_eq!(
            opening(text, 140).as_deref(),
            Some("Готово. Добавил micro summary в уведомления.")
        );
        assert_eq!(
            opening("```rust\nfn x() {}\n```\n- Fixed the build: the lock", 140).as_deref(),
            Some("Fixed the build: the lock")
        );
        assert_eq!(opening("Сделал:\n\n", 140).as_deref(), Some("Сделал"));
        assert_eq!(opening("```\ncode\n```", 140), None);
    }

    #[test]
    fn opening_cuts_long_text_by_characters() {
        let long = "Переписал ".repeat(30);
        let cut = opening(&long, 20).expect("text");
        assert_eq!(cut.chars().count(), 20);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn claude_turn_takes_the_last_text_after_the_latest_prompt() {
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"Old request"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Old reply"}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":"Fix the notifications"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"1","name":"Edit","input":{}}]}}"#,
            r#"{"type":"user","toolUseResult":{},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"1"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"subagent"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Notifications now say what was done."}]}}"#,
            r#"{"type":"system","subtype":"turn_duration"}"#,
        ];
        let digest = claude_turn(&lines.join("\n"));
        assert_eq!(digest.request.as_deref(), Some("Fix the notifications"));
        assert_eq!(
            digest.reply.as_deref(),
            Some("Notifications now say what was done.")
        );
        assert_eq!(digest.pending_tool, None);
    }

    #[test]
    fn claude_turn_reports_the_call_it_waits_on() {
        let lines = [
            r#"{"type":"user","message":{"role":"user","content":"Run the tests"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Running them."}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"2","name":"Bash","input":{"command":"cargo test"}}]}}"#,
        ];
        let digest = claude_turn(&lines.join("\n"));
        assert_eq!(digest.reply.as_deref(), Some("Running them."));
        let (name, input) = digest.pending_tool.expect("pending call");
        assert_eq!(name, "Bash");
        assert_eq!(input["command"], "cargo test");
        // A prompt with no answer yet: no reply from an earlier turn.
        let digest = claude_turn(r#"{"type":"user","message":{"role":"user","content":"Hello"}}"#);
        assert_eq!(digest.request.as_deref(), Some("Hello"));
        assert_eq!(digest.reply, None);
    }
}
