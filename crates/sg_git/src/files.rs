//! The files a worktree holds, as a file browser lists them: what Git
//! tracks, untracked files, and what its ignore rules leave out, marked as
//! such. A folder ignored whole (`target/`, `node_modules/`) is one entry:
//! its contents, which can run to hundreds of thousands of files, are
//! listed only while it is open, one level at a time. Tracked files
//! deleted from the working tree are left out: there is nothing to show. A
//! folder without Git is walked instead, its `.gitignore` files read the
//! same way.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use anyhow::{Result, anyhow};

use crate::git_bytes;

/// More than this many files are cut off (an untracked folder nobody
/// ignored can hold hundreds of thousands).
pub const MAX_FILES: usize = 100_000;

/// What kind of entry a listed path is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// A file Git tracks (symlinks included).
    Tracked,
    /// A file Git does not track and does not ignore (every file of a
    /// folder without Git).
    Untracked,
    /// A submodule's checkout: its files belong to its own repository.
    Submodule,
    /// A file the ignore rules leave out (`.env`, `build.log`), or one
    /// inside a folder they leave out.
    Ignored,
    /// A folder the ignore rules leave out whole (`target/`), or one inside
    /// such a folder. Its path ends in `/`; its contents are listed while
    /// it is open.
    IgnoredDir,
}

/// One listed path, `/`-separated, relative to the worktree's top (a
/// [`FileKind::IgnoredDir`]'s ends in `/`).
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
/// tracked ones (gitlinks are submodules), the untracked ones and the
/// ignored ones (folders ignored whole as one entry), side by side; then
/// the contents of the ignored folders `open` holds (paths without the
/// trailing `/`), see [`FileKind::IgnoredDir`].
pub fn list_files(dir: &Path, open: &BTreeSet<String>) -> Result<FileListing> {
    let (tracked, (untracked, ignored)) = crate::parallel::join(
        || git_bytes(dir, ["ls-files", "-z", "--stage"]),
        || {
            crate::parallel::join(
                || git_bytes(dir, ["ls-files", "-z", "--others", "--exclude-standard"]),
                || {
                    git_bytes(
                        dir,
                        [
                            "ls-files",
                            "-z",
                            "--others",
                            "--ignored",
                            "--exclude-standard",
                            "--directory",
                        ],
                    )
                },
            )
        },
    );
    let (tracked, untracked, ignored) = (tracked?, untracked?, ignored?);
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
    for path in String::from_utf8_lossy(&ignored).split('\0') {
        if !path.is_empty() && seen.insert(path.to_string()) {
            files.push(ignored_entry(path.to_string()));
        }
    }
    list_open_ignored(dir, open, &mut files);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let truncated = files.len() > MAX_FILES;
    files.truncate(MAX_FILES);
    Ok(FileListing { files, truncated })
}

/// An ignored path as listed: a folder's ends in `/`.
fn ignored_entry(path: String) -> WorktreeFile {
    let kind = if path.ends_with('/') {
        FileKind::IgnoredDir
    } else {
        FileKind::Ignored
    };
    WorktreeFile { path, kind }
}

/// Adds the contents of the ignored folders in `files` that `open` holds,
/// one level each: their files, and their folders (listed in turn when
/// open too). Nested repositories' `.git` folders stay out; unreadable
/// folders are skipped. Stops past [`MAX_FILES`].
fn list_open_ignored(dir: &Path, open: &BTreeSet<String>, files: &mut Vec<WorktreeFile>) {
    let mut pending: Vec<String> = files
        .iter()
        .filter(|file| file.kind == FileKind::IgnoredDir)
        .map(|file| file.path.clone())
        .collect();
    while let Some(folder) = pending.pop() {
        let name = folder.trim_end_matches('/');
        if !open.contains(name) || files.len() > MAX_FILES {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir.join(name)) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            if file_name == ".git" {
                continue;
            }
            // Symlinks are listed, not followed.
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            let path = if is_dir {
                format!("{name}/{file_name}/")
            } else {
                format!("{name}/{file_name}")
            };
            if is_dir {
                pending.push(path.clone());
            }
            files.push(ignored_entry(path));
        }
    }
}

/// Lists the files of a folder that is no Git repository, as [`list_files`]
/// lists a worktree's: hidden ones too, [`FileKind::Untracked`], except
/// what its `.gitignore` and `.ignore` files and Git's global excludes
/// ignore: [`FileKind::Ignored`] files and [`FileKind::IgnoredDir`]
/// folders (their contents while `open` holds them). The `.git` folders of
/// repositories inside it stay out. Symlinks are listed, not followed.
/// Unreadable entries are left out.
pub fn list_folder_files(dir: &Path, open: &BTreeSet<String>) -> Result<FileListing> {
    std::fs::read_dir(dir).map_err(|error| anyhow!("Cannot read {}: {error}", dir.display()))?;
    let walk = ignore::WalkBuilder::new(dir)
        .hidden(false)
        // Only the folder's own rules: nothing above it, no repository's.
        .parents(false)
        .require_git(false)
        .git_exclude(false)
        .follow_links(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    let mut files = Vec::new();
    // What the walk let through (folders too): the rest is ignored.
    let mut walked = HashSet::new();
    let mut folders = Vec::new();
    let mut truncated = false;
    for entry in walk.flatten() {
        let Some(kind) = entry.file_type() else {
            continue;
        };
        let Ok(path) = entry.path().strip_prefix(dir) else {
            continue;
        };
        let path = path.to_string_lossy().into_owned();
        if kind.is_dir() {
            walked.insert(path.clone());
            folders.push(path);
            continue;
        }
        if files.len() == MAX_FILES {
            truncated = true;
            break;
        }
        walked.insert(path.clone());
        files.push(WorktreeFile {
            path,
            kind: FileKind::Untracked,
        });
    }
    // Each folder walked, read once more for what the rules left out.
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(dir.join(&folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = if folder.is_empty() {
                name.to_string()
            } else {
                format!("{folder}/{name}")
            };
            if name == ".git" || walked.contains(&path) {
                continue;
            }
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            files.push(ignored_entry(if is_dir {
                format!("{path}/")
            } else {
                path
            }));
        }
    }
    list_open_ignored(dir, open, &mut files);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    truncated |= files.len() > MAX_FILES;
    files.truncate(MAX_FILES);
    Ok(FileListing { files, truncated })
}
