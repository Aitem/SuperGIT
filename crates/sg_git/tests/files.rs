#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

//! The worktree's files as the file browser lists them.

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

#[test]
fn tracked_and_untracked_files_without_ignored_or_deleted_ones() {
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

    let listing = list_files(root).unwrap();
    assert!(!listing.truncated);
    assert_eq!(
        listing.files,
        vec![
            file(".gitignore", FileKind::Tracked),
            file("notes/new file.txt", FileKind::Untracked),
            file("src/main.rs", FileKind::Tracked),
            file("Документы/заметка.md", FileKind::Tracked),
        ]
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

    let listing = list_files(&app).unwrap();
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
fn a_folder_without_git_lists_its_files_minus_what_its_ignore_files_ignore() {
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

    let listing = list_folder_files(root).unwrap();
    assert!(!listing.truncated);
    assert_eq!(
        listing.files,
        [
            ".config/settings.toml",
            ".gitignore",
            "link",
            "src/main.rs",
            "vendor/lib/.gitignore",
            "vendor/lib/lib.rs",
            "Документы/заметка.md",
        ]
        .map(|path| file(path, FileKind::Untracked))
    );
}

#[test]
fn a_missing_folder_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(list_folder_files(&dir.path().join("gone")).is_err());
}
