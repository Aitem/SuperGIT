//! What a notification says about a conversation's latest event, in a
//! sentence: the call the agent asks to make, its question, the error it
//! hit, or what its turn did (Claude Haiku sums the turn up off the main
//! thread; without it, the reply's opening stands in).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use sg_agents::Provider;
use sg_agents::chat::{Item, PermissionRequest, UserInputRequest};
use sg_agents::digest::TurnDigest;

use super::ChatSession;
use crate::attention::Kind;

/// How long a finished turn's notification waits for Haiku's sentence.
const SUMMARY_TIMEOUT: Duration = Duration::from_secs(8);

/// Longest body, in characters (a banner shows about two lines).
const BODY_CHARS: usize = 160;

/// What a notification's body is made of, taken on the main thread;
/// [`Source::body`] finishes it off it.
pub struct Source {
    kind: Kind,
    provider: Provider,
    cwd: PathBuf,
    known: Known,
}

enum Known {
    /// Said already: a native chat's approval, question or failure.
    Text(Option<String>),
    /// A native chat's finished turn.
    Turn(TurnDigest),
    /// The agent's own TUI: only its transcript knows.
    Transcript(Option<PathBuf>),
}

impl Source {
    /// The body. Blocks on reading a transcript and, for a finished turn, on
    /// Haiku (at most [`SUMMARY_TIMEOUT`]): run it off the main thread.
    pub fn body(self) -> Option<String> {
        let digest = match self.known {
            Known::Text(text) => return text.map(|text| one_line(&text)),
            Known::Turn(digest) => digest,
            Known::Transcript(path) => {
                let path = path?;
                match self.provider {
                    Provider::Claude => sg_agents::digest::claude_last_turn(&path)?,
                    Provider::Codex => sg_codex::sessions::last_turn(&path)?,
                }
            }
        };
        let text = match self.kind {
            Kind::Completed => summarize(&digest).or_else(|| digest.opening()),
            Kind::Approval | Kind::Question => {
                let (name, input) = digest.pending_tool.as_ref()?;
                match self.provider {
                    Provider::Claude => claude_call(name, input, &self.cwd),
                    Provider::Codex => None,
                }
            }
            _ => None,
        };
        text.map(|text| one_line(&text))
    }
}

/// Haiku's sentence on the turn; none in screenshot runs (they stay
/// offline and free) or when `claude` cannot answer in time.
fn summarize(digest: &TurnDigest) -> Option<String> {
    if std::env::var_os("SUPERGIT_SCREENSHOT").is_some() {
        return None;
    }
    sg_claude::summary::one_sentence(digest, None, SUMMARY_TIMEOUT)
        .inspect_err(|e| eprintln!("SuperGIT: notification summary: {e:#}"))
        .ok()
}

impl ChatSession {
    /// What a notification about `kind` will say, as far as the main thread
    /// knows it.
    pub fn notice_source(&self, kind: Kind) -> Source {
        let known = if self.is_terminal() {
            Known::Transcript(self.transcript_file())
        } else {
            match kind {
                Kind::Approval => Known::Text(
                    self.convo
                        .pending_permission()
                        .map(|p| self.permission_notice(p)),
                ),
                Kind::Question => {
                    Known::Text(self.convo.pending_user_input().and_then(question_notice))
                }
                Kind::Failed => Known::Text(self.failure_notice()),
                Kind::Completed => Known::Turn(self.turn_digest()),
                Kind::Idle | Kind::Running => Known::Text(None),
            }
        };
        Source {
            kind,
            provider: self.provider(),
            cwd: self.cwd.clone(),
            known,
        }
    }

    /// The latest prompt (without attached context) and the agent's last
    /// message after it.
    fn turn_digest(&self) -> TurnDigest {
        let (start, request) = match self.latest_prompt() {
            Some((row, prompt)) => (row + 1, Some(prompt.trim().to_string())),
            None => (0, None),
        };
        let reply = self.convo.items.get(start..).and_then(|items| {
            items.iter().rev().find_map(|item| match item {
                Item::Text { text, .. } if !text.trim().is_empty() => Some(text.clone()),
                _ => None,
            })
        });
        TurnDigest {
            request: request.filter(|r| !r.is_empty()),
            reply,
            pending_tool: None,
        }
    }

    /// "Bash: Run the tests", "Edit: src/app.rs", "Plan ready: …".
    fn permission_notice(&self, p: &PermissionRequest) -> String {
        let what = match self.provider() {
            Provider::Claude => {
                if p.tool_name == sg_claude::tools::PLAN {
                    return claude_call(&p.tool_name, &p.input, &self.cwd)
                        .unwrap_or_else(|| "Plan ready".into());
                }
                p.description.clone().or_else(|| {
                    Some(sg_claude::tools::summary(
                        &p.tool_name,
                        &p.input,
                        Some(&self.cwd),
                    ))
                })
            }
            Provider::Codex => match p.tool_name.as_str() {
                "Shell" => sg_codex::tools::permission_text(p),
                "Edit" => p
                    .input
                    .get("changes")
                    .and_then(Value::as_array)
                    .map(|changes| {
                        changes
                            .iter()
                            .filter_map(|c| c.get("path").and_then(Value::as_str))
                            .map(|path| sg_codex::tools::short_path(path, Some(&self.cwd)))
                            .collect::<Vec<_>>()
                            .join(", ")
                    }),
                _ => p.reason.clone(),
            },
        };
        labelled(&p.display_name, what)
    }

    /// The error the turn ended with.
    fn failure_notice(&self) -> Option<String> {
        self.convo.items.iter().rev().find_map(|item| match item {
            Item::TurnEnd {
                is_error: true,
                message: Some(message),
                ..
            } => Some(message.clone()),
            Item::Notice {
                text,
                is_error: true,
            } => Some(text.clone()),
            _ => None,
        })
    }
}

/// A Claude tool call in a sentence, as its row or approval card names it.
fn claude_call(name: &str, input: &Value, cwd: &Path) -> Option<String> {
    if name == sg_claude::questions::TOOL {
        return input
            .pointer("/questions/0/question")
            .and_then(Value::as_str)
            .map(String::from);
    }
    let summary = sg_claude::tools::summary(name, input, Some(cwd));
    if name == sg_claude::tools::PLAN {
        return Some(if summary.is_empty() {
            "Plan ready".into()
        } else {
            format!("Plan ready: {summary}")
        });
    }
    Some(labelled(
        &sg_claude::tools::display_name(name),
        Some(summary),
    ))
}

/// The first question, and how many follow.
fn question_notice(request: &UserInputRequest) -> Option<String> {
    let first = request.questions.first()?;
    let text = [&first.prompt, &first.header]
        .into_iter()
        .map(|text| text.trim())
        .find(|text| !text.is_empty())?;
    Some(match request.questions.len() {
        1 => text.to_string(),
        n => format!("{text} (+{} more)", n - 1),
    })
}

/// "Label: what", the label capitalized; the label alone when there is
/// nothing to add.
fn labelled(label: &str, what: Option<String>) -> String {
    let mut chars = label.chars();
    let label: String = chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default();
    match what.map(|what| what.trim().to_string()) {
        Some(what) if !what.is_empty() => format!("{label}: {what}"),
        _ => label,
    }
}

/// One line of at most [`BODY_CHARS`] characters.
fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= BODY_CHARS {
        return line;
    }
    let cut: String = line.chars().take(BODY_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn calls_read_as_their_rows() {
        let cwd = Path::new("/work/repo");
        assert_eq!(
            claude_call(
                "Bash",
                &json!({"command": "cargo test", "description": "Run the tests"}),
                cwd
            )
            .as_deref(),
            Some("Bash: Run the tests")
        );
        assert_eq!(
            claude_call("Edit", &json!({"file_path": "/work/repo/src/app.rs"}), cwd).as_deref(),
            Some("Edit: src/app.rs")
        );
        assert_eq!(
            claude_call(
                sg_claude::questions::TOOL,
                &json!({"questions": [{"question": "Который вариант?", "options": []}]}),
                cwd
            )
            .as_deref(),
            Some("Который вариант?")
        );
    }

    #[test]
    fn labels_are_capitalized_and_lines_cut_by_characters() {
        assert_eq!(labelled("command", Some("ls".into())), "Command: ls");
        assert_eq!(labelled("more access", Some("  ".into())), "More access");
        let long = "уведомление ".repeat(40);
        let line = one_line(&long);
        assert_eq!(line.chars().count(), BODY_CHARS);
        assert!(line.ends_with('…'));
        assert_eq!(one_line("a\n  b"), "a b");
    }
}
