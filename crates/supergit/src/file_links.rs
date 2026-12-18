//! File references in an agent's answer, opened in the Files plugin.
//!
//! Agents name files as code spans (`src/app.rs:42`, as Claude Code's and
//! Codex's prompts ask; a bare `app.rs` too) and sometimes as Markdown
//! links (`[app.rs](src/app.rs#L42)`, as the VS Code extension asks, or an
//! absolute path). A finished answer's code spans that look like a file
//! become links ([`link_code_spans`]: the text alone, no disk). A click
//! finds the file ([`resolve`], off the main thread): from the agent's
//! folder, from the worktree's top, else the one file of the worktree
//! whose path ends so. Files written after the answer work the same way.

use std::ops::Range;
use std::path::{Path, PathBuf};

use markdown::mdast::Node;

/// Extensions that make a bare name (`app.rs`, no folder) a file name
/// rather than a field or a method (`cx.notify`, `self.tab`).
const EXTENSIONS: &[&str] = &[
    "bash", "c", "cc", "cfg", "clj", "cljc", "cljs", "cmake", "conf", "cpp", "cs", "css", "csv",
    "dart", "diff", "edn", "env", "erl", "ex", "exs", "fish", "gif", "go", "gradle", "graphql",
    "h", "hpp", "hs", "html", "icns", "ini", "java", "jpeg", "jpg", "js", "json", "jsonl", "jsx",
    "kt", "kts", "lock", "log", "lua", "md", "mdx", "mjs", "cjs", "mk", "ml", "nix", "patch",
    "php", "plist", "png", "proto", "py", "rb", "rs", "sass", "scala", "scss", "sh", "sql",
    "svelte", "svg", "swift", "tf", "toml", "ts", "tsv", "tsx", "txt", "vue", "webp", "xml",
    "yaml", "yml", "zig", "zsh",
];

/// Lines a reference points at: 1-based, `first..=last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lines {
    pub first: u32,
    pub last: u32,
}

impl Lines {
    fn new(first: u32, last: u32) -> Self {
        Self {
            first,
            last: last.max(first),
        }
    }
}

/// A path as an agent wrote it, and the lines it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub path: String,
    pub lines: Option<Lines>,
}

impl Reference {
    /// `path`, `path:42`, `path:42-51`, `path:42:7`, `path#L42`,
    /// `path#L42-L51`, `path#L42C7`; a `file://` URL as well.
    pub fn parse(target: &str) -> Option<Self> {
        let target = target.trim();
        let target = target.strip_prefix("file://").unwrap_or(target);
        let (path, lines) = match target.rsplit_once("#L") {
            Some((path, fragment)) => match fragment_lines(fragment) {
                Some(lines) => (path, Some(lines)),
                None => (target, None),
            },
            None => colon_lines(target),
        };
        (!path.is_empty()).then(|| Self {
            path: path.to_string(),
            lines,
        })
    }
}

/// `42`, `42-L51`, `42-51`, `42C7`, `42C7-L51C3` (after `#L`).
fn fragment_lines(fragment: &str) -> Option<Lines> {
    let line = |text: &str| {
        let text = text.split_once('C').map_or(text, |(line, _)| line);
        number(text)
    };
    match fragment.split_once('-') {
        Some((first, last)) => Some(Lines::new(
            line(first)?,
            line(last.strip_prefix('L').unwrap_or(last))?,
        )),
        None => line(fragment).map(|first| Lines::new(first, first)),
    }
}

/// `path:42`, `path:42-51`, `path:42:7` (a column after the line).
fn colon_lines(target: &str) -> (&str, Option<Lines>) {
    let Some((rest, tail)) = target.rsplit_once(':') else {
        return (target, None);
    };
    // The line, then a column.
    if number(tail).is_some()
        && let Some((path, line)) = rest.rsplit_once(':')
        && let Some(line) = number(line)
    {
        return (path, Some(Lines::new(line, line)));
    }
    let lines = match tail.split_once('-') {
        Some((first, last)) => number(first).zip(number(last)),
        None => number(tail).map(|line| (line, line)),
    };
    match lines {
        Some((first, last)) => (rest, Some(Lines::new(first, last))),
        None => (target, None),
    }
}

/// A line number: digits, at least 1.
fn number(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| *n > 0)
}

/// A code span's path names a file, by its look alone: a path whose last
/// part has an extension (`src/app.rs`, `.github/workflows/ci.yml`), or a
/// bare name with an extension files have (`app.rs`, `CLAUDE.md`; not
/// `cx.notify`, `origin/main`, `1.2.3`). An absolute path only inside the
/// worktree: nothing else can open.
fn names_file(path: &str, worktree: &Path) -> bool {
    if path.len() > 255 || path.starts_with('-') || path.contains("//") {
        return false;
    }
    if !path
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '@' | '+'))
    {
        return false;
    }
    if path.starts_with('/') && !Path::new(path).starts_with(worktree) {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    let extension_like = !stem.is_empty()
        && (1..=10).contains(&extension.len())
        && extension.bytes().all(|b| b.is_ascii_alphanumeric())
        && extension.bytes().any(|b| b.is_ascii_alphabetic());
    extension_like
        && (path.contains('/') || EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
}

/// Parsed as the chat's `TextView` parses it (GFM and math), so code spans
/// are the ones it draws.
fn parse_options() -> markdown::ParseOptions {
    let mut options = markdown::ParseOptions::gfm();
    options.constructs.math_text = true;
    options.constructs.math_flow = true;
    options
}

/// `text` with its code spans that name a file made links to it
/// (`` [`src/app.rs:42`](<src/app.rs:42>) ``), or `None` when it has none.
/// Spans in links and code blocks stay as they are.
pub fn link_code_spans(text: &str, worktree: &Path) -> Option<String> {
    if !text.contains('`') {
        return None;
    }
    let root = markdown::to_mdast(text, &parse_options()).ok()?;
    let mut spans = Vec::new();
    file_spans(&root, worktree, &mut spans);
    if spans.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len() + spans.len() * 24);
    let mut at = 0;
    for (range, target) in spans {
        out.push_str(text.get(at..range.start)?);
        out.push('[');
        out.push_str(text.get(range.clone())?);
        out.push_str("](<");
        out.push_str(&target);
        out.push_str(">)");
        at = range.end;
    }
    out.push_str(text.get(at..)?);
    Some(out)
}

/// The code spans under `node` that name a file: where they are in the
/// text, and the reference they hold.
fn file_spans(node: &Node, worktree: &Path, spans: &mut Vec<(Range<usize>, String)>) {
    match node {
        // A link in a link is none.
        Node::Link(_) | Node::LinkReference(_) => {}
        Node::InlineCode(code) => {
            let target = code.value.trim();
            if let Some(position) = node.position()
                && Reference::parse(target).is_some_and(|r| names_file(&r.path, worktree))
            {
                spans.push((position.start.offset..position.end.offset, target.into()));
            }
        }
        _ => {
            for child in node.children().into_iter().flatten() {
                file_spans(child, worktree, spans);
            }
        }
    }
}

/// A link the system opens: a web page, a mail. Anything else (`file:`, a
/// path) is a file for the Files plugin, never handed to the system's
/// opener, which would run a script the agent pointed at.
pub fn is_web_link(url: &str) -> bool {
    let url = url.trim_start();
    let has_scheme = |scheme: &str| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    };
    if has_scheme("file:") {
        return false;
    }
    if has_scheme("mailto:") {
        return true;
    }
    // `scheme://`: a letter, then letters, digits, `+`, `-`, `.`.
    url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// Where a clicked reference leads.
#[derive(Debug, PartialEq, Eq)]
pub enum Resolved {
    /// A file of the worktree: its path there.
    File { path: String, lines: Option<Lines> },
    /// Several files of the worktree end so: what to search for.
    Several { query: String },
    /// No file of the worktree goes by it; `outside`: a file elsewhere.
    Missing { path: String, outside: bool },
}

/// The file `reference` names, for an agent working in `cwd` in
/// `worktree`: the path from `cwd`, then from the worktree's top (and
/// without a diff's `a/` or `b/`), then the one file among `files` (the
/// worktree's, `/`-separated) whose path ends with it. Reads the disk:
/// off the main thread.
pub fn resolve(
    reference: &Reference,
    cwd: &Path,
    worktree: &Path,
    files: impl FnOnce() -> Vec<String>,
) -> Resolved {
    let path = Path::new(&reference.path);
    let root = std::fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
    let mut candidates: Vec<PathBuf> = Vec::new();
    if path.is_absolute() {
        candidates.push(path.to_path_buf());
    } else {
        candidates.push(cwd.join(path));
        candidates.push(worktree.join(path));
        let undiffed = ["a/", "b/"]
            .iter()
            .find_map(|prefix| reference.path.strip_prefix(prefix));
        candidates.extend(undiffed.map(|rest| worktree.join(rest)));
    }
    let mut outside = false;
    for candidate in candidates {
        let Ok(file) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !file.is_file() {
            continue;
        }
        match file.strip_prefix(&root).ok().and_then(Path::to_str) {
            Some(relative) => {
                return Resolved::File {
                    path: relative.to_string(),
                    lines: reference.lines,
                };
            }
            None => outside = true,
        }
    }
    let missing = |outside| Resolved::Missing {
        path: reference.path.clone(),
        outside,
    };
    if outside || path.is_absolute() {
        return missing(outside);
    }
    // A bare name or the end of a path (`chat.rs`, `src/chat.rs`).
    let wanted = reference.path.trim_start_matches("./");
    let suffix = format!("/{wanted}");
    let mut matches = files()
        .into_iter()
        .filter(|file| file == wanted || file.ends_with(&suffix));
    match (matches.next(), matches.next()) {
        (Some(path), None) => Resolved::File {
            path,
            lines: reference.lines,
        },
        (Some(_), Some(_)) => Resolved::Several {
            query: wanted.to_string(),
        },
        (None, _) => missing(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(path: &str, lines: Option<(u32, u32)>) -> Option<Reference> {
        Some(Reference {
            path: path.into(),
            lines: lines.map(|(first, last)| Lines { first, last }),
        })
    }

    #[test]
    fn references_take_lines_as_agents_write_them() {
        let parse = Reference::parse;
        assert_eq!(parse("src/app.rs"), reference("src/app.rs", None));
        assert_eq!(
            parse("src/app.rs:42"),
            reference("src/app.rs", Some((42, 42)))
        );
        assert_eq!(
            parse("src/app.rs:42-51"),
            reference("src/app.rs", Some((42, 51)))
        );
        assert_eq!(
            parse("src/app.rs:42:7"),
            reference("src/app.rs", Some((42, 42)))
        );
        assert_eq!(
            parse("src/app.rs#L42"),
            reference("src/app.rs", Some((42, 42)))
        );
        assert_eq!(
            parse("src/app.rs#L42-L51"),
            reference("src/app.rs", Some((42, 51)))
        );
        assert_eq!(
            parse("src/app.rs#L42C7"),
            reference("src/app.rs", Some((42, 42)))
        );
        assert_eq!(
            parse("file:///Users/me/repo/app.py:12"),
            reference("/Users/me/repo/app.py", Some((12, 12)))
        );
        // Not lines: kept in the path.
        assert_eq!(parse("notes:draft.md"), reference("notes:draft.md", None));
        assert_eq!(parse("src/app.rs:0"), reference("src/app.rs:0", None));
        assert_eq!(parse(""), None);
    }

    #[test]
    fn file_names_are_told_from_code() {
        let worktree = Path::new("/Users/me/repo");
        for path in [
            "src/app.rs",
            "app.rs",
            "CLAUDE.md",
            "Cargo.toml",
            ".github/workflows/ci.yml",
            "crates/sg_git/src/lib.rs",
            "/Users/me/repo/src/app.rs",
            "b/server/index.js",
        ] {
            assert!(names_file(path, worktree), "{path}");
        }
        for path in [
            "cx.notify",
            "self.tab",
            "origin/main",
            "crates/sg_git/",
            "1.2.3",
            "github.com",
            "Option<String>",
            "cargo test -p sg_git",
            "sg_git::list_files",
            "/etc/hosts.txt",
            "https://example.com/a.json",
            "--resume",
            ".env",
        ] {
            assert!(!names_file(path, worktree), "{path}");
        }
    }

    #[test]
    fn code_spans_naming_files_become_links() {
        let worktree = Path::new("/Users/me/repo");
        let text = "See `src/app.rs:42` and `app.rs`, not `cx.notify()`.";
        assert_eq!(
            link_code_spans(text, worktree).as_deref(),
            Some(
                "See [`src/app.rs:42`](<src/app.rs:42>) and [`app.rs`](<app.rs>), \
                 not `cx.notify()`."
            )
        );
        // Code blocks, links and texts without spans stay.
        let text = "```\n`src/app.rs`\n```\n\n[`main.rs`](src/main.rs) and `main.rs`";
        assert_eq!(
            link_code_spans(text, worktree).as_deref(),
            Some("```\n`src/app.rs`\n```\n\n[`main.rs`](src/main.rs) and [`main.rs`](<main.rs>)")
        );
        assert_eq!(link_code_spans("no code here: app.rs", worktree), None);
        assert_eq!(link_code_spans("`cx.notify`", worktree), None);
        // Cyrillic around a span: byte offsets stay on char boundaries.
        assert_eq!(
            link_code_spans("Правка в `src/лог.rs` — готово", worktree).as_deref(),
            Some("Правка в [`src/лог.rs`](<src/лог.rs>) — готово")
        );
    }

    #[test]
    fn web_links_are_told_from_files() {
        assert!(is_web_link("https://github.com/x"));
        assert!(is_web_link("HTTP://example.com"));
        assert!(is_web_link("mailto:me@example.com"));
        assert!(!is_web_link("file:///tmp/run.command"));
        assert!(!is_web_link("src/app.rs#L42"));
        assert!(!is_web_link("app.rs:42"));
        assert!(!is_web_link("/Users/me/repo/app.rs"));
    }

    #[test]
    fn references_resolve_to_files_of_the_worktree() {
        let dir = std::env::temp_dir().join(format!("supergit_file_links_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let worktree = dir.join("repo");
        let other = dir.join("other.rs");
        for file in [
            "src/app.rs",
            "src/chat.rs",
            "crates/a/lib.rs",
            "crates/b/lib.rs",
        ] {
            let path = worktree.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "fn main() {}\n").unwrap();
        }
        std::fs::write(&other, "").unwrap();
        let files = || {
            [
                "src/app.rs",
                "src/chat.rs",
                "crates/a/lib.rs",
                "crates/b/lib.rs",
            ]
            .map(String::from)
            .to_vec()
        };
        let open = |target: &str, cwd: &Path| {
            resolve(&Reference::parse(target).unwrap(), cwd, &worktree, files)
        };
        let file = |path: &str, lines: Option<(u32, u32)>| Resolved::File {
            path: path.into(),
            lines: lines.map(|(first, last)| Lines { first, last }),
        };

        assert_eq!(
            open("src/app.rs:3", &worktree),
            file("src/app.rs", Some((3, 3)))
        );
        // From the agent's folder, and from the worktree's top.
        assert_eq!(
            open("app.rs", &worktree.join("src")),
            file("src/app.rs", None)
        );
        assert_eq!(
            open("src/app.rs", &worktree.join("src")),
            file("src/app.rs", None)
        );
        let absolute = worktree.join("src/chat.rs");
        assert_eq!(
            open(&format!("{}#L2", absolute.display()), &worktree),
            file("src/chat.rs", Some((2, 2)))
        );
        assert_eq!(open("b/src/app.rs", &worktree), file("src/app.rs", None));
        // The one file whose path ends so; several: search for it.
        assert_eq!(
            open("chat.rs:9", &worktree),
            file("src/chat.rs", Some((9, 9)))
        );
        assert_eq!(
            open("lib.rs", &worktree),
            Resolved::Several {
                query: "lib.rs".into()
            }
        );
        assert_eq!(
            open("gone.rs", &worktree),
            Resolved::Missing {
                path: "gone.rs".into(),
                outside: false
            }
        );
        // A folder is no file; a file elsewhere does not open.
        assert_eq!(
            open("src", &worktree),
            Resolved::Missing {
                path: "src".into(),
                outside: false
            }
        );
        assert_eq!(
            open(&other.display().to_string(), &worktree),
            Resolved::Missing {
                path: other.display().to_string(),
                outside: true
            }
        );
        assert_eq!(
            open("../other.rs", &worktree),
            Resolved::Missing {
                path: "../other.rs".into(),
                outside: true
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
