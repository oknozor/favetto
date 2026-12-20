//! Workspace preparation on the worker.
//!
//! Workers maintain a bare mirror per canonical remote under
//! `<cache_dir>/repos/<hash>`, fetch the exact commit, and create a per-run
//! worktree under `<work_dir>/runs/<task>-<attempt>`.

use std::path::{Path, PathBuf};

use favetto_core::worker::WorkspaceSpec;

/// Prepare a workspace for a lease. Returns the path to the run checkout.
pub async fn prepare_workspace(
    spec: &WorkspaceSpec,
    cache_dir: &Path,
    work_dir: &Path,
    task_id: &str,
    attempt: u32,
) -> anyhow::Result<PathBuf> {
    match spec {
        WorkspaceSpec::Git {
            remote,
            commit,
            branch,
            ..
        } => prepare_git_workspace(remote, commit, branch, cache_dir, work_dir, task_id, attempt)
            .await,
        WorkspaceSpec::Bundle { url, sha256, commit, branch } => {
            prepare_bundle_workspace(url, sha256, commit, branch, cache_dir, work_dir, task_id, attempt)
                .await
        }
    }
}

async fn prepare_git_workspace(
    remote: &str,
    commit: &str,
    branch: &str,
    cache_dir: &Path,
    work_dir: &Path,
    task_id: &str,
    attempt: u32,
) -> anyhow::Result<PathBuf> {
    // TODO: Phase 2 — implement git mirror + worktree.
    // 1. Compute mirror path: <cache_dir>/repos/<hash-of-remote>
    // 2. If mirror doesn't exist: git clone --bare <remote> <mirror>
    // 3. Otherwise: git -C <mirror> fetch origin
    // 4. Create worktree: git -C <mirror> worktree add <work_dir>/runs/<task>-<attempt> <commit>
    // 5. Create branch: git -C <worktree> checkout -b <branch>
    let _ = (remote, commit, branch, cache_dir, work_dir, task_id, attempt);
    anyhow::bail!("workspace preparation not yet implemented (Phase 2)")
}

async fn prepare_bundle_workspace(
    url: &str,
    sha256: &str,
    commit: &str,
    branch: &str,
    cache_dir: &Path,
    work_dir: &Path,
    task_id: &str,
    attempt: u32,
) -> anyhow::Result<PathBuf> {
    // TODO: Phase 2 — download bundle, verify SHA-256, unpack into mirror.
    let _ = (url, sha256, commit, branch, cache_dir, work_dir, task_id, attempt);
    anyhow::bail!("bundle workspace not yet implemented (Phase 2)")
}

/// Clean up a run workspace.
pub async fn cleanup_workspace(path: &Path) -> anyhow::Result<()> {
    // TODO: Phase 2 — remove worktree, prune mirror if unused.
    let _ = path;
    Ok(())
}
