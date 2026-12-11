//! One file through time, for the Files plugin: the commits that changed
//! it (renames followed, as Emacs' git-timemachine steps through them), its
//! content at any of them, and who wrote each of its lines (`git blame`).

use std::path::Path;

use anyhow::{Result, anyhow};

use crate::log::{CommitAgent, FIELD, RECORD};
use crate::runner::git_bytes_with_input;
use crate::{Commit, git_bytes};

/// A commit that changed the file, newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRevision {
    pub commit: Commit,
    /// The file's path at this commit, from the worktree's top: renames
    /// are followed, so older commits may name it differently.
    pub path: String,
}

/// The commits reachable from `HEAD` that changed `path` (relative to the
/// worktree's top at `dir`), newest first, at most `limit`; renames are
/// followed. A file Git does not track has none.
pub fn file_history(dir: &Path, path: &str, limit: usize) -> Result<Vec<FileRevision>> {
    let format = format!(
        "--format={RECORD}%H{FIELD}%P{FIELD}%an{FIELD}%ae{FIELD}%at{FIELD}%s{FIELD}%(trailers:key=Co-authored-by,valueonly,separator=%x2C)"
    );
    let limit = format!("-n{limit}");
    let out = git_bytes(
        dir,
        [
            "log",
            "--follow",
            "-z",
            "--name-status",
            &format,
            &limit,
            "HEAD",
            "--",
            path,
        ],
    )?;
    Ok(parse_file_history(&String::from_utf8_lossy(&out), path))
}

/// `git log --follow -z --name-status` records: `RECORD` + the fields,
/// NUL, then the status and path(s) NUL-separated (`R100`, old, new for a
/// rename). Merges list no paths: they keep the path of the newer record.
fn parse_file_history(out: &str, path: &str) -> Vec<FileRevision> {
    let mut current = path.to_string();
    let mut revisions = Vec::new();
    for record in out.split(RECORD) {
        let Some((header, names)) = record.split_once('\0') else {
            continue;
        };
        let fields: Vec<&str> = header.split(FIELD).collect();
        if fields.len() < 7 {
            continue;
        }
        let names: Vec<&str> = names
            .trim_start_matches('\n')
            .split('\0')
            .filter(|name| !name.is_empty())
            .collect();
        // `R100 old new` / `C75 old new`: the new name is this commit's,
        // the old one the older commits'.
        let at = match names.as_slice() {
            [status, old, new, ..] if status.starts_with(['R', 'C']) => {
                let at = new.to_string();
                current = old.to_string();
                at
            }
            [_, name, ..] => {
                current = name.to_string();
                current.clone()
            }
            _ => current.clone(),
        };
        revisions.push(FileRevision {
            commit: Commit {
                sha: fields[0].to_string(),
                parents: fields[1].split_whitespace().map(Into::into).collect(),
                author: fields[2].to_string(),
                email: fields[3].to_string(),
                time: fields[4].trim().parse().unwrap_or(0),
                subject: fields[5].to_string(),
                refs: Vec::new(),
                agent: CommitAgent::from_trailers(fields[6]),
            },
            path: at,
        });
    }
    revisions
}

/// A file as a commit holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blob {
    Bytes(Vec<u8>),
    /// Larger than asked for: not read.
    TooLarge(u64),
    /// A submodule's commit: its files belong to its own repository.
    Submodule,
    /// The commit has no such path.
    Missing,
}

/// The file at `path` (from the worktree's top) as commit `rev` holds it,
/// unless it is larger than `max` bytes.
pub fn file_at(dir: &Path, rev: &str, path: &str, max: u64) -> Result<Blob> {
    let listing = git_bytes(dir, ["ls-tree", "-l", "-z", "--full-tree", rev, "--", path])?;
    let listing = String::from_utf8_lossy(&listing);
    // `<mode> <type> <object> <size>\t<path>`; the size is padded.
    let Some((meta, _)) = listing.split('\0').next().and_then(|e| e.split_once('\t')) else {
        return Ok(Blob::Missing);
    };
    let mut meta = meta.split_whitespace();
    let (_mode, kind, object, size) = (meta.next(), meta.next(), meta.next(), meta.next());
    match (kind, object) {
        (Some("commit"), _) => Ok(Blob::Submodule),
        (Some("blob"), Some(object)) => {
            let size: u64 = size.and_then(|size| size.parse().ok()).unwrap_or(0);
            if size > max {
                return Ok(Blob::TooLarge(size));
            }
            Ok(Blob::Bytes(git_bytes(dir, ["cat-file", "blob", object])?))
        }
        _ => Ok(Blob::Missing),
    }
}

/// Who last changed each line of a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blame {
    /// The commits lines come from, in the order they were first seen.
    pub commits: Vec<BlameCommit>,
    /// Consecutive lines from one commit, in line order; neighbours come
    /// from different commits.
    pub runs: Vec<BlameRun>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlameCommit {
    pub sha: String,
    pub author: String,
    pub email: String,
    /// Author time, unix seconds.
    pub time: i64,
    pub summary: String,
    /// Lines not committed yet (the working tree's own).
    pub uncommitted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlameRun {
    /// The first line, 0-based.
    pub start: usize,
    pub len: usize,
    /// Index into [`Blame::commits`].
    pub commit: usize,
}

impl Blame {
    /// The run holding line `line` (0-based).
    pub fn run_at(&self, line: usize) -> Option<&BlameRun> {
        let ix = self.runs.partition_point(|run| run.start + run.len <= line);
        self.runs.get(ix).filter(|run| run.start <= line)
    }
}

/// What to blame.
#[derive(Clone, Copy, Debug)]
pub enum BlameTarget<'a> {
    /// The file as commit `rev` holds it at `path`.
    Commit { rev: &'a str, path: &'a str },
    /// The working tree's file at `path` with this content (as it was read,
    /// so the lines match what is shown): its own lines are uncommitted.
    Contents { path: &'a str, text: &'a [u8] },
}

/// `git blame` of a file in the worktree at `dir`.
pub fn blame(dir: &Path, target: BlameTarget<'_>) -> Result<Blame> {
    let out = match target {
        BlameTarget::Commit { rev, path } => {
            git_bytes(dir, ["blame", "--incremental", rev, "--", path])?
        }
        BlameTarget::Contents { path, text } => git_bytes_with_input(
            dir,
            &["blame", "--incremental", "--contents", "-", "--", path],
            text.to_vec(),
        )?,
    };
    parse_blame(&String::from_utf8_lossy(&out))
}

/// `git blame --incremental`: per range `<sha> <source> <result> <count>`,
/// the commit's headers the first time it shows, then `filename`.
fn parse_blame(out: &str) -> Result<Blame> {
    let mut commits: Vec<BlameCommit> = Vec::new();
    let mut lines: Vec<(usize, usize, usize)> = Vec::new();
    let mut current: Option<usize> = None;
    for line in out.lines() {
        if let Some(ix) = current {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            let commit = &mut commits[ix];
            match key {
                "author" => commit.author = value.to_string(),
                "author-mail" => {
                    commit.email = value.trim_matches(['<', '>']).to_string();
                }
                "author-time" => commit.time = value.parse().unwrap_or(0),
                "summary" => commit.summary = value.to_string(),
                "filename" => current = None,
                _ => {}
            }
            continue;
        }
        let mut fields = line.split(' ');
        let (Some(sha), Some(_source), Some(result), Some(count)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(anyhow!("unexpected blame line: {line}"));
        };
        let (Ok(result), Ok(count)) = (result.parse::<usize>(), count.parse::<usize>()) else {
            return Err(anyhow!("unexpected blame line: {line}"));
        };
        let ix = match commits.iter().position(|commit| commit.sha == sha) {
            Some(ix) => ix,
            None => {
                commits.push(BlameCommit {
                    sha: sha.to_string(),
                    author: String::new(),
                    email: String::new(),
                    time: 0,
                    summary: String::new(),
                    uncommitted: sha.bytes().all(|b| b == b'0'),
                });
                commits.len() - 1
            }
        };
        lines.push((result.saturating_sub(1), count, ix));
        current = Some(ix);
    }
    lines.sort_unstable();
    let mut runs: Vec<BlameRun> = Vec::new();
    for (start, len, commit) in lines {
        match runs.last_mut() {
            Some(last) if last.commit == commit && last.start + last.len == start => {
                last.len += len;
            }
            _ => runs.push(BlameRun { start, len, commit }),
        }
    }
    Ok(Blame { commits, runs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_history_with_a_rename() {
        let out = format!(
            "{RECORD}c3{FIELD}c2{FIELD}Ann{FIELD}a@x{FIELD}300{FIELD}edit{FIELD}\0\nM\0src/new.rs\0\
             {RECORD}m{FIELD}c2 s1{FIELD}Ann{FIELD}a@x{FIELD}250{FIELD}merge{FIELD}\0\
             {RECORD}c2{FIELD}c1{FIELD}Bob{FIELD}b@x{FIELD}200{FIELD}move{FIELD}Claude <c@a>\0\nR095\0old.rs\0src/new.rs\0\
             {RECORD}c1{FIELD}{FIELD}Bob{FIELD}b@x{FIELD}100{FIELD}add{FIELD}\0\nA\0old.rs\0"
        );
        let history = parse_file_history(&out, "src/new.rs");
        let paths: Vec<(&str, &str)> = history
            .iter()
            .map(|r| (r.commit.sha.as_str(), r.path.as_str()))
            .collect();
        assert_eq!(
            paths,
            [
                ("c3", "src/new.rs"),
                ("m", "src/new.rs"),
                ("c2", "src/new.rs"),
                ("c1", "old.rs"),
            ]
        );
        assert_eq!(history[2].commit.agent, Some(CommitAgent::Claude));
        assert_eq!(history[1].commit.parents, ["c2", "s1"]);
        assert_eq!(history[0].commit.time, 300);
    }

    #[test]
    fn parses_incremental_blame_into_runs() {
        let out = "\
bbbb 3 3 1
author Bob
author-mail <b@x>
author-time 200
summary second
previous aaaa f.txt
filename f.txt
aaaa 1 1 2
author Ann
author-mail <a@x>
author-time 100
summary first
boundary
filename f.txt
aaaa 3 4 1
filename f.txt
0000000000000000000000000000000000000000 5 5 2
author External file (--contents)
author-mail <external.file>
author-time 300
summary Version of f.txt from standard input
filename f.txt
";
        let blame = parse_blame(out).unwrap();
        assert_eq!(blame.commits.len(), 3);
        assert_eq!(blame.commits[0].author, "Bob");
        assert_eq!(blame.commits[1].email, "a@x");
        assert!(blame.commits[2].uncommitted);
        assert_eq!(
            blame.runs,
            [
                BlameRun {
                    start: 0,
                    len: 2,
                    commit: 1
                },
                BlameRun {
                    start: 2,
                    len: 1,
                    commit: 0
                },
                BlameRun {
                    start: 3,
                    len: 1,
                    commit: 1
                },
                BlameRun {
                    start: 4,
                    len: 2,
                    commit: 2
                },
            ]
        );
        assert_eq!(blame.run_at(1).map(|run| run.commit), Some(1));
        assert_eq!(blame.run_at(5).map(|run| run.start), Some(4));
        assert_eq!(blame.run_at(6), None);
    }
}
