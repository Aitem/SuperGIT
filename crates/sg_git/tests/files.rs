#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

//! The worktree's files as the file browser lists them.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use sg_git::{FileKind, WorktreeFile, list_files, list_folder_files};

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .current_dir(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn file(path: &str, kind: FileKind) -> WorktreeFile {
    WorktreeFile {
        path: path.into(),
        kind,
    }
}

fn open(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|path| path.to_string()).collect()
}

#[test]
fn tracked_untracked_and_ignored_files_without_deleted_ones() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    write(root, ".gitignore", "target/\n*.log\n");
    write(root, "src/main.rs", "fn main() {}\n");
    write(root, "Документы/заметка.md", "# Привет\n");
    write(root, "gone.txt", "soon deleted\n");
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "init"]);
    fs::remove_file(root.join("gone.txt")).unwrap();
    write(root, "notes/new file.txt", "untracked\n");
    write(root, "target/debug/app", "ignored\n");
    write(root, "build.log", "ignored\n");

    write(root, "target/release/app", "ignored\n");
    write(root, "target/CACHEDIR.TAG", "ignored\n");

    // An ignored folder is one entry while it is closed.
    let listing = list_files(root, &open(&[])).unwrap();
    assert!(!listing.truncated);
    assert_eq!(
        listing.files,
        vec![
            file(".gitignore", FileKind::Tracked),
            file("build.log", FileKind::Ignored),
            file("notes/new file.txt", FileKind::Untracked),
            file("src/main.rs", FileKind::Tracked),
            file("target/", FileKind::IgnoredDir),
            file("Документы/заметка.md", FileKind::Tracked),
        ]
    );

    // Open, it lists one level; an open folder inside it its own too.
    let listing = list_files(root, &open(&["target", "target/debug"])).unwrap();
    let target: Vec<WorktreeFile> = listing
        .files
        .into_iter()
        .filter(|file| file.path.starts_with("target"))
        .collect();
    assert_eq!(
        target,
        vec![
            file("target/", FileKind::IgnoredDir),
            file("target/CACHEDIR.TAG", FileKind::Ignored),
            file("target/debug/", FileKind::IgnoredDir),
            file("target/debug/app", FileKind::Ignored),
            file("target/release/", FileKind::IgnoredDir),
        ]
    );

    // A folder open inside a closed one stays unlisted.
    let listing = list_files(root, &open(&["target/debug"])).unwrap();
    assert!(
        !listing
            .files
            .iter()
            .any(|file| file.path.starts_with("target/d"))
    );
}

#[test]
fn a_submodule_is_one_entry() {
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("lib");
    fs::create_dir(&lib).unwrap();
    git(&lib, &["init", "-q", "-b", "main"]);
    write(&lib, "a.txt", "a\n");
    git(&lib, &["add", "."]);
    git(&lib, &["commit", "-qm", "lib"]);

    let app = dir.path().join("app");
    fs::create_dir(&app).unwrap();
    git(&app, &["init", "-q", "-b", "main"]);
    write(&app, "README.md", "app\n");
    git(
        &app,
        &[
            "submodule",
            "add",
            "-q",
            lib.to_str().unwrap(),
            "vendor/lib",
        ],
    );
    git(&app, &["add", "."]);
    git(&app, &["commit", "-qm", "app"]);

    let listing = list_files(&app, &open(&[])).unwrap();
    assert_eq!(
        listing.files,
        vec![
            file(".gitmodules", FileKind::Tracked),
            file("README.md", FileKind::Tracked),
            file("vendor/lib", FileKind::Submodule),
        ]
    );
}

#[test]
fn a_folder_without_git_marks_what_its_ignore_files_ignore() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, ".gitignore", "target/\n*.log\n");
    write(root, ".config/settings.toml", "a = 1\n");
    write(root, "src/main.rs", "fn main() {}\n");
    write(root, "Документы/заметка.md", "# Привет\n");
    write(root, "target/debug/app", "ignored\n");
    write(root, "build.log", "ignored\n");
    // A repository inside: its files by its own rules, without its `.git`.
    write(root, "vendor/lib/.gitignore", "dist/\n");
    write(root, "vendor/lib/.git/HEAD", "ref: refs/heads/main\n");
    write(root, "vendor/lib/lib.rs", "\n");
    write(root, "vendor/lib/dist/out.js", "ignored\n");
    // Listed, not followed.
    std::os::unix::fs::symlink(root.join("src"), root.join("link")).unwrap();

    let listing = list_folder_files(root, &open(&["vendor/lib/dist"])).unwrap();
    assert!(!listing.truncated);
    let untracked = |path| file(path, FileKind::Untracked);
    assert_eq!(
        listing.files,
        [
            untracked(".config/settings.toml"),
            untracked(".gitignore"),
            file("build.log", FileKind::Ignored),
            untracked("link"),
            untracked("src/main.rs"),
            file("target/", FileKind::IgnoredDir),
            untracked("vendor/lib/.gitignore"),
            file("vendor/lib/dist/", FileKind::IgnoredDir),
            file("vendor/lib/dist/out.js", FileKind::Ignored),
            untracked("vendor/lib/lib.rs"),
            untracked("Документы/заметка.md"),
        ]
    );
}

#[test]
fn a_missing_folder_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(list_folder_files(&dir.path().join("gone"), &open(&[])).is_err());
}
