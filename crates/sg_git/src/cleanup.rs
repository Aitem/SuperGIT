//! Combined local cleanup with immutable identity and compare-and-delete guards.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    Repo, Worktree, WorktreeStatus, git, git_bytes, list_worktrees, remove_worktree, status,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    device: u64,
    inode: u64,
    created: SystemTime,
}

impl FileIdentity {
    fn read(path: &Path) -> Result<Self> {
        let meta = std::fs::metadata(path)?;
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
            created: meta.created()?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchIdentity {
    file: FileIdentity,
    len: u64,
    modified: SystemTime,
}

impl BranchIdentity {
    fn read(common_dir: &Path, branch: &str) -> Result<Self> {
        ensure!(
            Path::new(branch)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
            "Invalid local branch name"
        );
        let path = common_dir.join("logs/refs/heads").join(branch);
        let meta = std::fs::metadata(&path)
            .context("Branch history identity is unavailable; cleanup needs a local reflog")?;
        Ok(Self {
            file: FileIdentity::read(&path)?,
            len: meta.len(),
            modified: meta.modified()?,
        })
    }
    pub fn created(&self) -> SystemTime {
        self.file.created
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeIdentity {
    git_dir: PathBuf,
    registration: FileIdentity,
    /// The branch's history; none on a detached HEAD.
    branch: Option<BranchIdentity>,
}

impl WorktreeIdentity {
    pub fn same_lifecycle(&self, other: &Self) -> bool {
        self.git_dir == other.git_dir
            && self.registration == other.registration
            && self.branch.as_ref().map(|branch| &branch.file)
                == other.branch.as_ref().map(|branch| &branch.file)
    }
    pub fn predates(&self, time: SystemTime) -> bool {
        self.registration.created <= time
            && self
                .branch
                .as_ref()
                .is_none_or(|branch| branch.created() <= time)
    }
}

/// Filesystem metadata avoids another Git subprocess in each status poll.
pub fn worktree_identity(common_dir: &Path, worktree: &Worktree) -> Result<WorktreeIdentity> {
    ensure!(
        !worktree.is_main && !worktree.is_bare,
        "Only a linked worktree has a cleanup identity"
    );
    let pointer = std::fs::read_to_string(worktree.path.join(".git"))?;
    let pointer = pointer
        .trim()
        .strip_prefix("gitdir: ")
        .context("Invalid worktree registration")?;
    let git_dir = worktree.path.join(pointer).canonicalize()?;
    ensure!(
        git_dir.starts_with(common_dir.join("worktrees").canonicalize()?),
        "Worktree belongs to another repository"
    );
    Ok(WorktreeIdentity {
        registration: FileIdentity::read(&git_dir)?,
        git_dir,
        branch: worktree
            .branch
            .as_deref()
            .map(|branch| BranchIdentity::read(common_dir, branch))
            .transpose()?,
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CleanupPlan {
    pub root: PathBuf,
    pub common_dir: PathBuf,
    pub path: PathBuf,
    /// The worktree's branch, deleted with it; none on a detached HEAD,
    /// where only the folder goes.
    pub branch: Option<String>,
    pub tip: String,
    pub identity: WorktreeIdentity,
}

impl CleanupPlan {
    pub fn snapshot(
        repo: &Repo,
        worktree: &Worktree,
        status: &WorktreeStatus,
        identity: WorktreeIdentity,
    ) -> Result<Self> {
        ensure!(
            !worktree.is_main && !worktree.is_bare,
            "The main worktree is protected"
        );
        Ok(Self {
            root: repo.root.clone(),
            common_dir: repo.common_dir.clone(),
            path: worktree.path.clone(),
            branch: worktree.branch.clone(),
            tip: status
                .head_oid
                .clone()
                .context("An unborn branch cannot be cleaned up")?,
            identity,
        })
    }
}

#[derive(Clone, Debug)]
pub struct CleanupPolicy {
    pub protected_branches: Vec<String>,
    pub base_branch: Option<String>,
    pub automatic: bool,
    /// Delete even what would be lost: local changes, submodule work, and
    /// the branch with commits its base lacks. Only ever asked for by the
    /// user (never with `automatic`); the main worktree, locked worktrees
    /// and protected branches stay refused.
    pub force: bool,
}

impl Default for CleanupPolicy {
    fn default() -> Self {
        Self {
            protected_branches: vec!["main".into(), "master".into()],
            base_branch: None,
            automatic: false,
            force: false,
        }
    }
}

/// What deleting a worktree would cost, for its preview
/// ([`cleanup_check`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CleanupCheck {
    /// Work any deletion of the folder loses (uncommitted changes, work
    /// only a submodule checkout holds): a normal cleanup refuses it.
    pub unsaved: Vec<String>,
    /// Commits of the branch its base lacks: a normal cleanup keeps the
    /// branch for them, a forced one deletes it.
    pub unmerged: usize,
    /// Of those, the commits no remote has either: gone for good when forced.
    pub unpushed: usize,
    /// The base the branch is compared with ("main"), when known.
    pub base: Option<String>,
}

impl CleanupCheck {
    /// Nothing at all would be lost, even by a forced cleanup.
    pub fn is_safe(&self) -> bool {
        self.unsaved.is_empty() && self.unmerged == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchDeletion {
    pub root: PathBuf,
    pub common_dir: PathBuf,
    pub branch: String,
    pub tip: String,
    pub base_ref: String,
    identity: BranchIdentity,
}

#[derive(Debug)]
pub enum CleanupOutcome {
    Complete,
    BranchPreserved {
        pending: BranchDeletion,
        error: String,
    },
}

fn verify_repository(root: &Path, expected_common: &Path) -> Result<Repo> {
    let repo = Repo::discover(root)?;
    ensure!(
        repo.common_dir.canonicalize()? == expected_common.canonicalize()?,
        "The repository changed; cleanup was stopped"
    );
    Ok(repo)
}

fn origin_default(root: &Path) -> Option<String> {
    git(
        root,
        [
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    )
    .ok()
    .and_then(|name| name.trim().strip_prefix("origin/").map(str::to_string))
}

pub fn cleanup_base_branch(root: &Path, policy: &CleanupPolicy) -> Result<String> {
    let branch = policy
        .base_branch
        .clone()
        .or_else(|| origin_default(root))
        .or_else(|| {
            list_worktrees(root)
                .ok()?
                .into_iter()
                .find(|worktree| worktree.is_main)?
                .branch
        })
        .context("Choose a default base branch before cleanup")?;
    git(root, ["check-ref-format", "--branch", &branch])?;
    Ok(branch)
}

fn ensure_unprotected(root: &Path, branch: &str, policy: &CleanupPolicy) -> Result<()> {
    let primary = list_worktrees(root)?
        .into_iter()
        .find(|worktree| worktree.is_main)
        .and_then(|worktree| worktree.branch);
    let default = origin_default(root);
    ensure!(
        primary.as_deref() != Some(branch)
            && default.as_deref() != Some(branch)
            && policy.base_branch.as_deref() != Some(branch)
            && !policy
                .protected_branches
                .iter()
                .any(|protected| protected == branch),
        "Local branch '{branch}' is protected"
    );
    git(root, ["check-ref-format", "--branch", branch])?;
    ensure!(
        git(
            root,
            ["symbolic-ref", "--quiet", &format!("refs/heads/{branch}")]
        )
        .is_err(),
        "Symbolic branches need manual Git management"
    );
    Ok(())
}

fn base_ref(root: &Path, policy: &CleanupPolicy) -> Result<String> {
    let base = cleanup_base_branch(root, policy)?;
    let local = format!("refs/heads/{base}");
    let remote = format!("refs/remotes/origin/{base}");
    let candidates = if policy.automatic {
        [remote, local]
    } else {
        [local, remote]
    };
    candidates
        .into_iter()
        .find(|reference| git(root, ["show-ref", "--verify", "--hash", reference]).is_ok())
        .context("The cleanup base is unavailable; fetch or update it first")
}

/// Fetch only the default tracking ref; never pull, prune, force or switch a checkout.
pub fn fetch_cleanup_base(
    root: &Path,
    policy: &CleanupPolicy,
    expected_origin: &str,
) -> Result<()> {
    ensure!(
        git(root, ["remote", "get-url", "origin"])?.trim() == expected_origin,
        "Origin changed; cleanup was stopped"
    );
    let base = cleanup_base_branch(root, policy)?;
    let refspec = format!("refs/heads/{base}:refs/remotes/origin/{base}");
    crate::runner::git_timeout(
        root,
        &["fetch", "--no-tags", "origin", &refspec],
        std::time::Duration::from_secs(30),
    )?;
    ensure!(
        git(root, ["remote", "get-url", "origin"])?.trim() == expected_origin,
        "Origin changed; cleanup was stopped"
    );
    Ok(())
}

/// The previewed worktree, unchanged and safe to remove; its branch's
/// deletion to follow, none on a detached HEAD.
fn validate_plan(plan: &CleanupPlan, policy: &CleanupPolicy) -> Result<Option<BranchDeletion>> {
    let repo = verify_repository(&plan.root, &plan.common_dir)?;
    let worktree = list_worktrees(&repo.root)?
        .into_iter()
        .find(|worktree| worktree.path == plan.path)
        .context("This worktree is no longer registered")?;
    ensure!(
        !worktree.is_main && !worktree.is_bare,
        "The main worktree is protected"
    );
    ensure!(worktree.locked.is_none(), "This worktree is locked");
    ensure!(worktree.prunable.is_none(), "This worktree is unavailable");
    ensure!(
        worktree.branch == plan.branch && worktree.head.as_deref() == Some(plan.tip.as_str()),
        "The worktree branch or commit changed; preview cleanup again"
    );
    let status = status(&plan.path)?;
    ensure!(
        status.is_clean(),
        "It has uncommitted changes. Nothing was deleted."
    );
    ensure!(
        status.branch == plan.branch && status.head_oid.as_deref() == Some(plan.tip.as_str()),
        "The worktree changed; preview cleanup again"
    );
    ensure!(
        worktree_identity(&repo.common_dir, &worktree)? == plan.identity,
        "The worktree or branch was recreated or changed; preview cleanup again"
    );
    let (Some(branch), Some(identity)) = (&plan.branch, &plan.identity.branch) else {
        // A detached HEAD: no branch keeps its commits once it is gone.
        let lost = only_on_head(&repo.root, &plan.tip)?;
        ensure!(
            lost == 0,
            "Its detached HEAD has {} that no branch, tag or remote has. Nothing was deleted.",
            commits(lost)
        );
        return Ok(None);
    };
    ensure_unprotected(&repo.root, branch, policy)?;
    Ok(Some(BranchDeletion {
        root: repo.root,
        common_dir: repo.common_dir,
        branch: branch.clone(),
        tip: plan.tip.clone(),
        base_ref: base_ref(&plan.root, policy)?,
        identity: identity.clone(),
    }))
}

/// Commits reachable from `tip` and from no branch, tag or remote: what a
/// detached HEAD loses with its worktree.
fn only_on_head(root: &Path, tip: &str) -> Result<usize> {
    count(
        root,
        &[
            "rev-list",
            "--count",
            tip,
            "--not",
            "--branches",
            "--tags",
            "--remotes",
        ],
    )
}

/// "1 commit", "3 commits".
fn commits(count: usize) -> String {
    match count {
        1 => "1 commit".to_string(),
        n => format!("{n} commits"),
    }
}

fn safe_deletion_base(
    pending: &BranchDeletion,
    policy: &CleanupPolicy,
    exclude: Option<&Path>,
) -> Result<String> {
    verify_repository(&pending.root, &pending.common_dir)?;
    ensure_unprotected(&pending.root, &pending.branch, policy)?;
    ensure!(
        !list_worktrees(&pending.root)?
            .iter()
            .any(
                |worktree| worktree.branch.as_deref() == Some(pending.branch.as_str())
                    && exclude != Some(worktree.path.as_path())
            ),
        "The local branch is still used by another worktree"
    );
    ensure!(
        BranchIdentity::read(&pending.common_dir, &pending.branch)? == pending.identity,
        "The local branch changed or was reused; it was preserved"
    );
    let branch_ref = format!("refs/heads/{}", pending.branch);
    ensure!(
        git(
            &pending.root,
            ["show-ref", "--verify", "--hash", &branch_ref]
        )?
        .trim()
            == pending.tip,
        "The branch tip changed; it was preserved"
    );
    ensure!(
        pending.base_ref.starts_with("refs/heads/")
            || pending.base_ref.starts_with("refs/remotes/"),
        "Invalid cleanup base"
    );
    git(&pending.root, ["check-ref-format", &pending.base_ref])?;
    let base_oid = git(
        &pending.root,
        ["show-ref", "--verify", "--hash", &pending.base_ref],
    )?
    .trim()
    .to_string();
    ensure!(
        git(
            &pending.root,
            ["merge-base", "--is-ancestor", &pending.tip, &base_oid]
        )
        .is_ok(),
        "{} lacks some of its commits (they are not reachable from it). Squash or rebase merges do that: delete the branch if its work is merged.",
        short_ref(&pending.base_ref)
    );
    Ok(base_oid)
}

/// Retry only the remaining branch step. No worktree path is removed here.
pub fn delete_cleanup_branch(pending: &BranchDeletion, policy: &CleanupPolicy) -> Result<()> {
    verify_repository(&pending.root, &pending.common_dir)?;
    if let Err(error) = git(
        &pending.root,
        [
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{}", pending.branch),
        ],
    ) {
        if error
            .downcast_ref::<crate::GitError>()
            .is_some_and(|error| error.code == Some(1))
        {
            return Ok(());
        }
        return Err(error);
    }
    let base_oid = safe_deletion_base(pending, policy, None)?;
    let input = format!(
        "start\nverify {} {}\ndelete refs/heads/{} {}\nprepare\ncommit\n",
        pending.base_ref, base_oid, pending.branch, pending.tip
    );
    // The transaction checks both refs under their locks: a concurrent commit
    // or base update must fail instead of deleting a newer branch tip.
    crate::runner::git_input(
        &pending.root,
        &["update-ref", "--no-deref", "--stdin"],
        &input,
    )?;
    // Preserve configuration if another process has already recreated the name.
    if git(
        &pending.root,
        [
            "show-ref",
            "--verify",
            "--hash",
            &format!("refs/heads/{}", pending.branch),
        ],
    )
    .is_err()
    {
        let _ = git(
            &pending.root,
            [
                "config",
                "--local",
                "--remove-section",
                &format!("branch.{}", pending.branch),
            ],
        );
    }
    Ok(())
}

/// Initialized submodule checkouts under `dir`, nested ones included.
fn submodule_checkouts(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let listed = git_bytes(dir, ["ls-files", "-z", "--stage"])?;
    for entry in String::from_utf8_lossy(&listed).split('\0') {
        // `<mode> <object> <stage>\t<path>`; gitlinks have mode 160000.
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let checkout = dir.join(path);
        if meta.starts_with("160000 ")
            && checkout.join(".git").exists()
            && !found.contains(&checkout)
        {
            found.extend(submodule_checkouts(&checkout)?);
            found.push(checkout);
        }
    }
    Ok(found)
}

/// What removing these submodule checkouts would lose. A linked worktree's
/// submodule repositories live in its admin directory
/// (`.git/worktrees/<name>/modules`) and go with it, so anything only they
/// hold — uncommitted work, commits no remote has, stashes — would be gone.
/// A commit the main checkout's copy of the same submodule (`main`: the
/// main worktree) also has stays there, so it is no loss: that matters
/// because `submodule update` fetches commits, not remote-tracking refs,
/// which leaves "on no remote" true for commits every clone has.
fn submodule_losses(worktree: &Path, main: &Path, checkouts: &[PathBuf]) -> Result<Vec<String>> {
    let mut losses = Vec::new();
    for checkout in checkouts {
        let relative = checkout.strip_prefix(worktree).unwrap_or(checkout);
        let name = relative.display().to_string();
        let changes = git(checkout, ["status", "--porcelain", "--untracked-files=all"])?;
        if !changes.trim().is_empty() {
            losses.push(format!("{name} has uncommitted changes"));
        }
        let local = git(
            checkout,
            ["rev-list", "HEAD", "--branches", "--not", "--remotes"],
        )?;
        let local: Vec<&str> = local.lines().filter(|line| !line.is_empty()).collect();
        let twin = main.join(relative);
        let only_here = if local.is_empty() || twin == *checkout || !twin.join(".git").exists() {
            local.len()
        } else {
            let input = local
                .iter()
                .map(|oid| format!("{oid}\n"))
                .collect::<String>();
            match crate::runner::git_bytes_with_input(
                &twin,
                &["cat-file", "--batch-check"],
                input.into_bytes(),
            ) {
                Ok(out) => String::from_utf8_lossy(&out)
                    .lines()
                    .filter(|line| line.ends_with(" missing"))
                    .count(),
                Err(_) => local.len(),
            }
        };
        match only_here {
            0 => {}
            1 => losses.push(format!("{name} has 1 commit that no remote has")),
            n => losses.push(format!("{name} has {n} commits that no remote has")),
        }
        if !git(checkout, ["stash", "list"])?.trim().is_empty() {
            losses.push(format!("{name} has stashed changes"));
        }
    }
    Ok(losses)
}

/// `refs/heads/main` → `main`, `refs/remotes/origin/main` → `origin/main`.
fn short_ref(reference: &str) -> &str {
    reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("refs/remotes/"))
        .unwrap_or(reference)
}

fn count(dir: &Path, args: &[&str]) -> Result<usize> {
    Ok(git(dir, args)?.trim().parse().unwrap_or(0))
}

/// What deleting the planned worktree would lose, for its preview: the
/// same checks `cleanup_worktree` makes, plus the branch's unmerged and
/// unpushed commits (a normal cleanup keeps the branch for those).
pub fn cleanup_check(plan: &CleanupPlan, policy: &CleanupPolicy) -> Result<CleanupCheck> {
    let mut check = CleanupCheck::default();
    let changed = status(&plan.path)?.files.len();
    if changed > 0 {
        check.unsaved.push(match changed {
            1 => "1 file with uncommitted changes in the worktree".to_string(),
            n => format!("{n} files with uncommitted changes in the worktree"),
        });
    }
    check.unsaved.extend(submodule_losses(
        &plan.path,
        &plan.root,
        &submodule_checkouts(&plan.path)?,
    )?);
    let tip = plan.tip.as_str();
    if plan.branch.is_none() {
        // No branch keeps the commits only this HEAD has: they are unsaved.
        let lost = only_on_head(&plan.root, tip)?;
        if lost > 0 {
            check.unsaved.push(format!(
                "{} on its detached HEAD that no branch, tag or remote has",
                commits(lost)
            ));
        }
        return Ok(check);
    }
    match base_ref(&plan.root, policy) {
        Ok(base) => {
            check.unmerged = count(&plan.root, &["rev-list", "--count", tip, "--not", &base])?;
            if check.unmerged > 0 {
                check.unpushed = count(
                    &plan.root,
                    &["rev-list", "--count", tip, "--not", &base, "--remotes"],
                )?;
            }
            check.base = Some(short_ref(&base).to_string());
        }
        // No base to compare with: count what no remote has.
        Err(_) => {
            check.unpushed = count(
                &plan.root,
                &["rev-list", "--count", tip, "--not", "--remotes"],
            )?;
            check.unmerged = check.unpushed;
        }
    }
    Ok(check)
}

/// The user asked to delete the worktree whatever it holds: still the
/// previewed worktree and branch (registration and branch history are the
/// same ones), still not main, locked or protected — but its changes, a
/// newer tip and unmerged commits no longer stop it.
fn validate_forced(plan: &CleanupPlan, policy: &CleanupPolicy) -> Result<Repo> {
    ensure!(!policy.automatic, "Automatic cleanup is never forced");
    let repo = verify_repository(&plan.root, &plan.common_dir)?;
    let worktree = list_worktrees(&repo.root)?
        .into_iter()
        .find(|worktree| worktree.path == plan.path)
        .context("This worktree is no longer registered")?;
    ensure!(
        !worktree.is_main && !worktree.is_bare,
        "The main worktree is protected"
    );
    ensure!(worktree.locked.is_none(), "This worktree is locked");
    ensure!(
        worktree.branch == plan.branch,
        "The worktree switched to another branch; preview again"
    );
    ensure!(
        worktree_identity(&repo.common_dir, &worktree)?.same_lifecycle(&plan.identity),
        "The worktree or branch was recreated; preview again"
    );
    if let Some(branch) = &plan.branch {
        ensure_unprotected(&repo.root, branch, policy)?;
    }
    Ok(repo)
}

/// Delete a local branch whatever its commits: the branch it was (same
/// branch history, not recreated), not protected, not checked out
/// anywhere. Its tip is read now and checked under the ref's lock, so a
/// commit landing in between makes it fail instead.
pub fn force_delete_branch(pending: &BranchDeletion, policy: &CleanupPolicy) -> Result<()> {
    verify_repository(&pending.root, &pending.common_dir)?;
    let branch_ref = format!("refs/heads/{}", pending.branch);
    let Ok(tip) = git(
        &pending.root,
        ["show-ref", "--verify", "--hash", &branch_ref],
    ) else {
        return Ok(());
    };
    let tip = tip.trim().to_string();
    ensure_unprotected(&pending.root, &pending.branch, policy)?;
    ensure!(
        !list_worktrees(&pending.root)?
            .iter()
            .any(|worktree| worktree.branch.as_deref() == Some(pending.branch.as_str())),
        "The local branch is still used by another worktree"
    );
    ensure!(
        BranchIdentity::read(&pending.common_dir, &pending.branch)?.file == pending.identity.file,
        "The local branch was recreated; it was kept"
    );
    crate::runner::git_input(
        &pending.root,
        &["update-ref", "--no-deref", "--stdin"],
        &format!("start\ndelete {branch_ref} {tip}\nprepare\ncommit\n"),
    )?;
    let _ = git(
        &pending.root,
        [
            "config",
            "--local",
            "--remove-section",
            &format!("branch.{}", pending.branch),
        ],
    );
    Ok(())
}

/// Remove the worktree with everything in it, then its branch.
fn cleanup_forced(plan: &CleanupPlan, policy: &CleanupPolicy) -> Result<CleanupOutcome> {
    let repo = validate_forced(plan, policy)?;
    let Some(branch) = &plan.branch else {
        remove_worktree(&repo.root, &plan.path, true)?;
        return Ok(CleanupOutcome::Complete);
    };
    let tip = git(
        &repo.root,
        [
            "show-ref",
            "--verify",
            "--hash",
            &format!("refs/heads/{branch}"),
        ],
    )?
    .trim()
    .to_string();
    let pending = BranchDeletion {
        root: repo.root.clone(),
        common_dir: repo.common_dir.clone(),
        branch: branch.clone(),
        tip,
        // Only a later normal retry needs it; a forced one does not.
        base_ref: base_ref(&repo.root, policy).unwrap_or_default(),
        identity: BranchIdentity::read(&repo.common_dir, branch)?,
    };
    remove_worktree(&repo.root, &plan.path, true)?;
    match force_delete_branch(&pending, policy) {
        Ok(()) => Ok(CleanupOutcome::Complete),
        Err(error) => Ok(CleanupOutcome::BranchPreserved {
            pending,
            error: error.to_string(),
        }),
    }
}

pub fn cleanup_worktree(plan: &CleanupPlan, policy: &CleanupPolicy) -> Result<CleanupOutcome> {
    if policy.force {
        return cleanup_forced(plan, policy);
    }
    let pending = validate_plan(plan, policy)?;
    if policy.automatic {
        let pending = pending
            .as_ref()
            .context("Automatic cleanup needs the worktree's branch")?;
        safe_deletion_base(pending, policy, Some(&plan.path))?;
    }
    // Git removes a worktree with initialized submodules only with --force,
    // which also skips its own last check for local changes: do both checks
    // here, right before removing.
    let submodules = submodule_checkouts(&plan.path)?;
    if !submodules.is_empty() {
        let losses = submodule_losses(&plan.path, &plan.root, &submodules)?;
        ensure!(
            losses.is_empty(),
            "Its submodules hold work that would be lost: {}. Nothing was deleted.",
            losses.join("; ")
        );
        ensure!(
            status(&plan.path)?.is_clean(),
            "It has uncommitted changes. Nothing was deleted."
        );
    }
    remove_worktree(&plan.root, &plan.path, !submodules.is_empty())?;
    let Some(pending) = pending else {
        return Ok(CleanupOutcome::Complete);
    };
    match delete_cleanup_branch(&pending, policy) {
        Ok(()) => Ok(CleanupOutcome::Complete),
        Err(error) => Ok(CleanupOutcome::BranchPreserved {
            pending,
            error: error.to_string(),
        }),
    }
}
