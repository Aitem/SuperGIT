#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use std::path::Path;
use std::process::Command;

use sg_git::{BlameTarget, Blob, blame, file_at, file_history};

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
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

fn commit(path: &Path, message: &str, author: &str) {
    git(path, &["add", "-A"]);
    git(
        path,
        &[
            "-c",
            &format!("user.name={author}"),
            "commit",
            "-qm",
            message,
        ],
    );
}

#[test]
fn steps_through_a_renamed_file_and_blames_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    git(root, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("user.name", "Tester"),
        ("user.email", "test@example.com"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", "/dev/null"),
    ] {
        git(root, &["config", key, value]);
    }
    std::fs::write(root.join("old.txt"), "one\ntwo\nthree\n").unwrap();
    commit(root, "add", "Ann");
    std::fs::create_dir(root.join("src")).unwrap();
    git(root, &["mv", "old.txt", "src/new.txt"]);
    commit(root, "move", "Ann");
    std::fs::write(root.join("src/new.txt"), "one\nTWO\nthree\n").unwrap();
    commit(root, "shout", "Bob");
    std::fs::write(root.join("unrelated.txt"), "x\n").unwrap();
    commit(root, "unrelated", "Bob");

    let history = file_history(root, "src/new.txt", 100).unwrap();
    let steps: Vec<(&str, &str)> = history
        .iter()
        .map(|r| (r.commit.subject.as_str(), r.path.as_str()))
        .collect();
    assert_eq!(
        steps,
        [
            ("shout", "src/new.txt"),
            ("move", "src/new.txt"),
            ("add", "old.txt"),
        ]
    );
    assert_eq!(history[0].commit.author, "Bob");
    assert_eq!(file_history(root, "src/new.txt", 1).unwrap().len(), 1);

    // The oldest version under its old name.
    let oldest = &history[2];
    assert_eq!(
        file_at(root, &oldest.commit.sha, &oldest.path, 1024).unwrap(),
        Blob::Bytes(b"one\ntwo\nthree\n".to_vec())
    );
    assert_eq!(
        file_at(root, &oldest.commit.sha, &oldest.path, 4).unwrap(),
        Blob::TooLarge(14)
    );
    assert_eq!(
        file_at(root, &oldest.commit.sha, "src/new.txt", 1024).unwrap(),
        Blob::Missing
    );

    // At the newest commit: Bob wrote the second line, Ann the others.
    let at_head = blame(
        root,
        BlameTarget::Commit {
            rev: &history[0].commit.sha,
            path: &history[0].path,
        },
    )
    .unwrap();
    let authors: Vec<(usize, usize, &str)> = at_head
        .runs
        .iter()
        .map(|run| {
            (
                run.start,
                run.len,
                at_head.commits[run.commit].author.as_str(),
            )
        })
        .collect();
    assert_eq!(authors, [(0, 1, "Ann"), (1, 1, "Bob"), (2, 1, "Ann")]);
    assert_eq!(
        at_head.commits[at_head.run_at(1).unwrap().commit].summary,
        "shout"
    );

    // The working tree's text as read: a new last line is not committed.
    let edited = b"one\nTWO\nthree\nfour\n";
    let working = blame(
        root,
        BlameTarget::Contents {
            path: "src/new.txt",
            text: edited,
        },
    )
    .unwrap();
    let last = working.run_at(3).unwrap();
    assert!(working.commits[last.commit].uncommitted);
    assert!(!working.commits[working.run_at(0).unwrap().commit].uncommitted);

    // Not in Git: no history, and nothing to blame.
    std::fs::write(root.join("fresh.txt"), "new\n").unwrap();
    assert!(file_history(root, "fresh.txt", 100).unwrap().is_empty());
}
