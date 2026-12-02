//! The files a worktree holds, as a file browser lists them: what Git
//! tracks plus untracked files its ignore rules let through, never what
//! they ignore (`target/`, `node_modules/`). Tracked files deleted from the
//! working tree are left out: there is nothing to show.

use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;

use crate::git_bytes;

/// More than this many files are cut off (an untracked folder nobody
/// ignored can hold hundreds of thousands).
pub const MAX_FILES: usize = 100_000;

/// What kind of entry a listed path is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// A file Git tracks (symlinks included).
    Tracked,
    /// A file Git does not track and does not ignore.
    Untracked,
    /// A submodule's checkout: its files belong to its own repository.
    Submodule,
}

/// One listed path, `/`-separated, relative to the worktree's top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeFile {
    pub path: String,
    pub kind: FileKind,
}

/// The worktree's files, sorted by path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileListing {
    pub files: Vec<WorktreeFile>,
    /// More files than [`MAX_FILES`]: the rest are not listed.
    pub truncated: bool,
}

/// Lists the files of the worktree at `dir`: `git ls-files` for the
/// tracked ones (gitlinks are submodules) and the untracked ones Git does
/// not ignore, side by side.
pub fn list_files(dir: &Path) -> Result<FileListing> {
    let (tracked, untracked) = crate::parallel::join(
        || git_bytes(dir, ["ls-files", "-z", "--stage"]),
        || git_bytes(dir, ["ls-files", "-z", "--others", "--exclude-standard"]),
    );
    let (tracked, untracked) = (tracked?, untracked?);
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for entry in String::from_utf8_lossy(&tracked).split('\0') {
        // `<mode> <object> <stage>\t<path>`; a conflicted path is listed
        // once per stage.
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        if path.is_empty() || !seen.insert(path.to_string()) {
            continue;
        }
        let kind = if meta.starts_with("160000 ") {
            FileKind::Submodule
        } else {
            FileKind::Tracked
        };
        // Deleted in the working tree: nothing to show.
        if dir.join(path).symlink_metadata().is_err() {
            continue;
        }
        files.push(WorktreeFile {
            path: path.to_string(),
            kind,
        });
    }
    for path in String::from_utf8_lossy(&untracked).split('\0') {
        if !path.is_empty() && seen.insert(path.to_string()) {
            files.push(WorktreeFile {
                path: path.to_string(),
                kind: FileKind::Untracked,
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let truncated = files.len() > MAX_FILES;
    files.truncate(MAX_FILES);
    Ok(FileListing { files, truncated })
}
