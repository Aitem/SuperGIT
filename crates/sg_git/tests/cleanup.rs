#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use sg_git::{CleanupOutcome, CleanupPlan, CleanupPolicy, Repo};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    task: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let this = Self {
            task: temp.path().join("task"),
            root,
            _temp: temp,
        };
        this.git(&this.root, &["init", "-q", "-b", "main"]);
        this.git(&this.root, &["config", "user.name", "Tester"]);
        this.git(&this.root, &["config", "user.email", "test@example.com"]);
        this.git(&this.root, &["config", "commit.gpgsign", "false"]);
        this.git(&this.root, &["config", "core.hooksPath", "/dev/null"]);
        std::fs::write(this.root.join("file.txt"), "base\n").unwrap();
        this.git(&this.root, &["add", "."]);
        this.git(&this.root, &["commit", "-qm", "base"]);
        sg_git::add_worktree(&this.root, &this.task, Some("task"), None).unwrap();
        this
    }
    fn git(&self, path: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(path)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn plan(&self) -> CleanupPlan {
        let repo = Repo::discover(&self.root).unwrap();
        let worktree = sg_git::list_worktrees(&repo.root)
            .unwrap()
            .into_iter()
            .find(|worktree| worktree.path == self.task.canonicalize().unwrap())
            .unwrap();
        let identity = sg_git::worktree_identity(&repo.common_dir, &worktree).unwrap();
        CleanupPlan::snapshot(
            &repo,
            &worktree,
            &sg_git::status(&worktree.path).unwrap(),
            identity,
        )
        .unwrap()
    }
    fn branch_exists(&self) -> bool {
        sg_git::git(&self.root, ["show-ref", "--verify", "refs/heads/task"]).is_ok()
    }
    fn commit_task(&self) {
        std::fs::write(self.task.join("file.txt"), "task work\n").unwrap();
        self.git(&self.task, &["commit", "-qam", "task work"]);
    }
}

#[test]
fn clean_worktree_and_local_branch_are_removed_together() {
    let fixture = Fixture::new();
    assert!(matches!(
        sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default()).unwrap(),
        CleanupOutcome::Complete
    ));
    assert!(!fixture.task.exists());
    assert!(!fixture.branch_exists());
    assert_eq!(sg_git::list_worktrees(&fixture.root).unwrap().len(), 1);
}

#[test]
fn dirty_locked_and_protected_targets_preserve_both_resources() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    std::fs::write(fixture.task.join("unsent.txt"), "keep me").unwrap();
    assert!(sg_git::cleanup_worktree(&plan, &CleanupPolicy::default()).is_err());
    std::fs::remove_file(fixture.task.join("unsent.txt")).unwrap();
    fixture.git(
        &fixture.root,
        &["worktree", "lock", fixture.task.to_str().unwrap()],
    );
    assert!(sg_git::cleanup_worktree(&plan, &CleanupPolicy::default()).is_err());
    fixture.git(
        &fixture.root,
        &["worktree", "unlock", fixture.task.to_str().unwrap()],
    );
    let policy = CleanupPolicy {
        protected_branches: vec!["task".into()],
        ..Default::default()
    };
    assert!(sg_git::cleanup_worktree(&plan, &policy).is_err());
    assert!(fixture.task.exists() && fixture.branch_exists());
}

#[test]
fn changed_commits_and_recreated_branch_names_invalidate_the_preview() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    fixture.commit_task();
    assert!(sg_git::cleanup_worktree(&plan, &CleanupPolicy::default()).is_err());
    let plan = fixture.plan();
    fixture.git(&fixture.root, &["update-ref", "-d", "refs/heads/task"]);
    fixture.git(&fixture.root, &["branch", "task", &plan.tip]);
    assert!(sg_git::cleanup_worktree(&plan, &CleanupPolicy::default()).is_err());
    assert!(fixture.task.exists() && fixture.branch_exists());
}

#[test]
fn partial_cleanup_retries_only_the_preserved_branch_after_the_base_updates() {
    let fixture = Fixture::new();
    fixture.git(&fixture.root, &["branch", "integration"]);
    fixture.commit_task();
    fixture.git(&fixture.root, &["merge", "--ff-only", "task"]);
    let policy = CleanupPolicy {
        base_branch: Some("integration".into()),
        ..Default::default()
    };
    let result = sg_git::cleanup_worktree(&fixture.plan(), &policy).unwrap();
    let CleanupOutcome::BranchPreserved { pending, error } = result else {
        panic!("expected branch preservation");
    };
    assert!(error.contains("not reachable"));
    assert!(!fixture.task.exists());
    assert!(fixture.branch_exists());
    fixture.git(&fixture.root, &["branch", "-f", "integration", "main"]);
    sg_git::delete_cleanup_branch(&pending, &policy).unwrap();
    sg_git::delete_cleanup_branch(&pending, &policy).unwrap();
    assert!(!fixture.task.exists() && !fixture.branch_exists());
}

#[test]
fn squash_merge_preserves_unreachable_branch_commits_and_auto_cleanup_skips_it() {
    let fixture = Fixture::new();
    fixture.commit_task();
    fixture.git(&fixture.root, &["merge", "--squash", "task"]);
    fixture.git(&fixture.root, &["commit", "-qm", "squashed task"]);
    let automatic = CleanupPolicy {
        automatic: true,
        ..Default::default()
    };
    assert!(sg_git::cleanup_worktree(&fixture.plan(), &automatic).is_err());
    assert!(fixture.task.exists() && fixture.branch_exists());
    let result = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default()).unwrap();
    let CleanupOutcome::BranchPreserved { pending, error } = result else {
        panic!("squashed commits must be preserved");
    };
    assert!(error.contains("Squash or rebase"));
    assert!(!fixture.task.exists() && fixture.branch_exists());
    assert!(sg_git::delete_cleanup_branch(&pending, &CleanupPolicy::default()).is_err());
}

#[test]
fn a_branch_checked_out_elsewhere_is_preserved() {
    let fixture = Fixture::new();
    let other = fixture._temp.path().join("other");
    fixture.git(
        &fixture.root,
        &[
            "worktree",
            "add",
            "--force",
            other.to_str().unwrap(),
            "task",
        ],
    );
    let result = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default()).unwrap();
    assert!(matches!(result, CleanupOutcome::BranchPreserved { .. }));
    assert!(fixture.branch_exists() && other.exists() && !fixture.task.exists());
}

#[test]
fn retry_never_deletes_a_newer_tip_or_a_reused_branch() {
    let fixture = Fixture::new();
    fixture.commit_task();
    let result = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default()).unwrap();
    let CleanupOutcome::BranchPreserved { pending, .. } = result else {
        panic!("expected partial result");
    };
    fixture.git(&fixture.root, &["branch", "-D", "task"]);
    fixture.git(&fixture.root, &["branch", "task", "main"]);
    assert!(sg_git::delete_cleanup_branch(&pending, &CleanupPolicy::default()).is_err());
    assert!(fixture.branch_exists());
}

#[test]
fn ref_transaction_hooks_can_refuse_deletion_without_losing_the_branch() {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = Fixture::new();
    let hook_dir = fixture._temp.path().join("hooks");
    std::fs::create_dir(&hook_dir).unwrap();
    let hook = hook_dir.join("reference-transaction");
    std::fs::write(&hook,"#!/bin/sh\nif [ \"$1\" = prepared ]; then\nwhile read old new ref; do\nif [ \"$ref\" = refs/heads/task ] && [ \"$new\" = 0000000000000000000000000000000000000000 ]; then exit 1; fi\ndone\nfi\nexit 0\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    fixture.git(
        &fixture.root,
        &["config", "core.hooksPath", hook_dir.to_str().unwrap()],
    );
    let result = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default()).unwrap();
    let CleanupOutcome::BranchPreserved { pending, .. } = result else {
        panic!("hook must preserve branch");
    };
    assert!(!fixture.task.exists() && fixture.branch_exists());
    fixture.git(&fixture.root, &["config", "core.hooksPath", "/dev/null"]);
    sg_git::delete_cleanup_branch(&pending, &CleanupPolicy::default()).unwrap();
    assert!(!fixture.branch_exists());
}

/// Like [`Fixture::new`], but `main` records a submodule `vendor/lib`
/// (cloned from a local repository) and the task worktree has it checked
/// out — Git then removes the worktree only with `--force`.
fn with_submodule() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    let lib = temp.path().join("lib");
    let this = Fixture {
        task: temp.path().join("task"),
        root,
        _temp: temp,
    };
    for dir in [&this.root, &lib] {
        std::fs::create_dir(dir).unwrap();
        this.git(dir, &["init", "-q", "-b", "main"]);
        this.git(dir, &["config", "user.name", "Tester"]);
        this.git(dir, &["config", "user.email", "test@example.com"]);
        this.git(dir, &["config", "commit.gpgsign", "false"]);
        this.git(dir, &["config", "core.hooksPath", "/dev/null"]);
        std::fs::write(dir.join("file.txt"), "base\n").unwrap();
        this.git(dir, &["add", "."]);
        this.git(dir, &["commit", "-qm", "base"]);
    }
    let file = ["-c", "protocol.file.allow=always"];
    let add = [
        &file[..],
        &[
            "submodule",
            "add",
            "-q",
            lib.to_str().unwrap(),
            "vendor/lib",
        ],
    ];
    this.git(&this.root, &add.concat());
    this.git(&this.root, &["commit", "-qm", "add lib"]);
    sg_git::add_worktree(&this.root, &this.task, Some("task"), None).unwrap();
    this.git(
        &this.task,
        &[&file[..], &["submodule", "update", "--init", "-q"]].concat(),
    );
    for (key, value) in [("user.name", "Tester"), ("user.email", "test@example.com")] {
        this.git(&this.task.join("vendor/lib"), &["config", key, value]);
    }
    this
}

#[test]
fn a_clean_worktree_with_submodules_is_removed() {
    let fixture = with_submodule();
    assert!(fixture.task.join("vendor/lib/file.txt").exists());
    // Plain `git worktree remove` refuses it.
    assert!(sg_git::remove_worktree(&fixture.root, &fixture.task, false).is_err());

    let outcome = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default()).unwrap();

    assert!(matches!(outcome, CleanupOutcome::Complete));
    assert!(!fixture.task.exists());
    assert!(!fixture.branch_exists());
}

#[test]
fn submodule_work_no_remote_has_keeps_the_worktree() {
    let fixture = with_submodule();
    let lib = fixture.task.join("vendor/lib");
    // A commit on a local branch, then back to the recorded commit: the
    // superproject looks clean, but the commit lives only in this checkout.
    fixture.git(&lib, &["switch", "-q", "-c", "experiment"]);
    std::fs::write(lib.join("file.txt"), "experiment\n").unwrap();
    fixture.git(&lib, &["commit", "-qam", "experiment"]);
    fixture.git(&lib, &["checkout", "-q", "--detach", "HEAD~1"]);
    assert!(sg_git::status(&fixture.task).unwrap().is_clean());

    let error = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default())
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("vendor/lib has 1 commit that no remote has"),
        "{error}"
    );
    assert!(fixture.task.join("vendor/lib/file.txt").exists());
    assert!(fixture.branch_exists());

    // A stash is work too.
    fixture.git(&lib, &["branch", "-q", "-D", "experiment"]);
    std::fs::write(lib.join("file.txt"), "stashed\n").unwrap();
    fixture.git(&lib, &["stash", "-q"]);
    let error = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("vendor/lib has stashed changes"), "{error}");
    assert!(fixture.task.exists());
}

fn forced() -> CleanupPolicy {
    CleanupPolicy {
        force: true,
        ..Default::default()
    }
}

#[test]
fn a_clean_merged_worktree_checks_safe() {
    let fixture = Fixture::new();
    let check = sg_git::cleanup_check(&fixture.plan(), &CleanupPolicy::default()).unwrap();
    assert!(check.is_safe(), "{check:?}");
    assert_eq!(check.base.as_deref(), Some("main"));
}

#[test]
fn force_removes_a_dirty_worktree_and_its_unmerged_branch() {
    let fixture = Fixture::new();
    fixture.commit_task();
    std::fs::write(fixture.task.join("unsent.txt"), "scratch").unwrap();
    let plan = fixture.plan();

    let check = sg_git::cleanup_check(&plan, &CleanupPolicy::default()).unwrap();
    assert_eq!(
        check.unsaved,
        ["1 file with uncommitted changes in the worktree"]
    );
    assert_eq!((check.unmerged, check.unpushed), (1, 1));
    assert!(sg_git::cleanup_worktree(&plan, &CleanupPolicy::default()).is_err());

    // A commit after the preview does not stop a forced cleanup either.
    std::fs::write(fixture.task.join("file.txt"), "more work\n").unwrap();
    fixture.git(&fixture.task, &["commit", "-qam", "more work"]);
    let outcome = sg_git::cleanup_worktree(&plan, &forced()).unwrap();

    assert!(matches!(outcome, CleanupOutcome::Complete));
    assert!(!fixture.task.exists());
    assert!(!fixture.branch_exists());
    assert_eq!(sg_git::list_worktrees(&fixture.root).unwrap().len(), 1);
}

#[test]
fn force_removes_work_only_a_submodule_holds() {
    let fixture = with_submodule();
    let lib = fixture.task.join("vendor/lib");
    fixture.git(&lib, &["switch", "-q", "-c", "experiment"]);
    std::fs::write(lib.join("file.txt"), "experiment\n").unwrap();
    fixture.git(&lib, &["commit", "-qam", "experiment"]);
    let plan = fixture.plan();

    let check = sg_git::cleanup_check(&plan, &CleanupPolicy::default()).unwrap();
    assert!(
        check
            .unsaved
            .iter()
            .any(|loss| loss == "vendor/lib has 1 commit that no remote has"),
        "{check:?}"
    );
    assert!(sg_git::cleanup_worktree(&plan, &CleanupPolicy::default()).is_err());

    let outcome = sg_git::cleanup_worktree(&plan, &forced()).unwrap();

    assert!(matches!(outcome, CleanupOutcome::Complete));
    assert!(!fixture.task.exists());
    assert!(!fixture.branch_exists());
}

#[test]
fn force_still_refuses_locked_protected_and_automatic_cleanup() {
    let fixture = Fixture::new();
    let plan = fixture.plan();
    let task = fixture.task.to_str().unwrap();
    fixture.git(&fixture.root, &["worktree", "lock", task]);
    assert!(sg_git::cleanup_worktree(&plan, &forced()).is_err());
    fixture.git(&fixture.root, &["worktree", "unlock", task]);
    let protected = CleanupPolicy {
        protected_branches: vec!["task".into()],
        ..forced()
    };
    assert!(sg_git::cleanup_worktree(&plan, &protected).is_err());
    let automatic = CleanupPolicy {
        automatic: true,
        ..forced()
    };
    assert!(sg_git::cleanup_worktree(&plan, &automatic).is_err());
    assert!(fixture.task.exists() && fixture.branch_exists());
}

#[test]
fn a_kept_branch_can_be_deleted_by_force() {
    let fixture = Fixture::new();
    fixture.commit_task();
    fixture.git(&fixture.root, &["merge", "--squash", "task"]);
    fixture.git(&fixture.root, &["commit", "-qm", "squashed task"]);
    let result = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default()).unwrap();
    let CleanupOutcome::BranchPreserved { pending, .. } = result else {
        panic!("squashed commits keep the branch");
    };
    assert!(sg_git::delete_cleanup_branch(&pending, &CleanupPolicy::default()).is_err());

    sg_git::force_delete_branch(&pending, &CleanupPolicy::default()).unwrap();

    assert!(!fixture.branch_exists());
    // Already gone: nothing to do.
    sg_git::force_delete_branch(&pending, &CleanupPolicy::default()).unwrap();
}

#[test]
fn force_never_deletes_a_recreated_branch() {
    let fixture = Fixture::new();
    fixture.commit_task();
    let result = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default()).unwrap();
    let CleanupOutcome::BranchPreserved { pending, .. } = result else {
        panic!("unmerged commits keep the branch");
    };
    fixture.git(&fixture.root, &["branch", "-D", "task"]);
    std::thread::sleep(std::time::Duration::from_millis(20));
    fixture.git(&fixture.root, &["branch", "task", "main"]);

    assert!(sg_git::force_delete_branch(&pending, &CleanupPolicy::default()).is_err());
    assert!(fixture.branch_exists());
}

#[test]
fn submodule_commits_the_main_checkout_also_has_are_not_lost() {
    let fixture = with_submodule();
    // The main checkout's copy of the submodule gets a commit no remote has…
    let main_lib = fixture.root.join("vendor/lib");
    for (key, value) in [("user.name", "Tester"), ("user.email", "test@example.com")] {
        fixture.git(&main_lib, &["config", key, value]);
    }
    fixture.git(&main_lib, &["switch", "-q", "-c", "shared"]);
    std::fs::write(main_lib.join("file.txt"), "shared\n").unwrap();
    fixture.git(&main_lib, &["commit", "-qam", "shared"]);
    // …and the worktree's copy has it too (as `submodule update` fetches a
    // recorded commit without updating remote-tracking refs).
    let lib = fixture.task.join("vendor/lib");
    fixture.git(
        &lib,
        &[
            "-c",
            "protocol.file.allow=always",
            "fetch",
            "-q",
            main_lib.to_str().unwrap(),
            "shared:shared",
        ],
    );

    let check = sg_git::cleanup_check(&fixture.plan(), &CleanupPolicy::default()).unwrap();
    assert!(check.unsaved.is_empty(), "{check:?}");
    let outcome = sg_git::cleanup_worktree(&fixture.plan(), &CleanupPolicy::default()).unwrap();
    assert!(matches!(outcome, CleanupOutcome::Complete));
    assert!(!fixture.task.exists());
}

#[test]
fn a_detached_worktree_goes_without_touching_any_branch() {
    let fixture = Fixture::new();
    fixture.git(&fixture.task, &["switch", "-q", "--detach"]);
    let plan = fixture.plan();
    assert_eq!(plan.branch, None);

    let check = sg_git::cleanup_check(&plan, &CleanupPolicy::default()).unwrap();
    assert!(check.is_safe(), "{check:?}");
    let outcome = sg_git::cleanup_worktree(&plan, &CleanupPolicy::default()).unwrap();

    assert!(matches!(outcome, CleanupOutcome::Complete));
    assert!(!fixture.task.exists());
    // The branch it had left is no business of this deletion.
    assert!(fixture.branch_exists());
    assert_eq!(sg_git::list_worktrees(&fixture.root).unwrap().len(), 1);
}

#[test]
fn commits_only_a_detached_head_has_stop_a_normal_delete() {
    let fixture = Fixture::new();
    fixture.git(&fixture.task, &["switch", "-q", "--detach"]);
    fixture.commit_task();
    let plan = fixture.plan();

    let check = sg_git::cleanup_check(&plan, &CleanupPolicy::default()).unwrap();
    assert_eq!(
        check.unsaved,
        ["1 commit on its detached HEAD that no branch, tag or remote has"]
    );
    let error = sg_git::cleanup_worktree(&plan, &CleanupPolicy::default()).unwrap_err();
    assert!(
        error.to_string().contains("detached HEAD has 1 commit"),
        "{error}"
    );
    assert!(fixture.task.exists());

    // A tag keeps the commit: nothing would be lost any more.
    fixture.git(&fixture.task, &["tag", "kept"]);
    assert!(
        sg_git::cleanup_check(&plan, &CleanupPolicy::default())
            .unwrap()
            .is_safe()
    );
    fixture.git(&fixture.root, &["tag", "-d", "kept"]);

    let outcome = sg_git::cleanup_worktree(&plan, &forced()).unwrap();
    assert!(matches!(outcome, CleanupOutcome::Complete));
    assert!(!fixture.task.exists());
    assert!(fixture.branch_exists());
}

#[test]
fn a_detached_worktree_is_never_cleaned_up_automatically() {
    let fixture = Fixture::new();
    fixture.git(&fixture.task, &["switch", "-q", "--detach"]);
    let automatic = CleanupPolicy {
        automatic: true,
        ..Default::default()
    };
    assert!(sg_git::cleanup_worktree(&fixture.plan(), &automatic).is_err());
    assert!(fixture.task.exists());
}
