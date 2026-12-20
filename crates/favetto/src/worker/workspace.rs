//! Workspace preparation on the worker.
//!
//! Workers maintain a bare mirror per canonical remote under
//! `<cache_dir>/repos/<hash>`, fetch the exact commit, and create a per-run
//! worktree under `<work_dir>/runs/<task>-<attempt>`.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;
use tracing::debug;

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
        } => {
            prepare_git_workspace(
                remote, commit, branch, cache_dir, work_dir, task_id, attempt,
            )
            .await
        }
        WorkspaceSpec::Bundle {
            url,
            sha256,
            commit,
            branch,
        } => {
            prepare_bundle_workspace(
                url, sha256, commit, branch, cache_dir, work_dir, task_id, attempt,
            )
            .await
        }
    }
}

/// Hash a remote URL to a stable directory name.
fn mirror_dir_name(remote: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(remote.as_bytes());
    hex::encode(&digest[..8])
}

async fn run_git(args: &[&str], cwd: Option<&Path>) -> anyhow::Result<String> {
    let mut cmd = Command::new("git");
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let output = cmd.output().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git {} failed: {}", args.join(" "), stderr);
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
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
    if remote.is_empty() {
        anyhow::bail!("git workspace spec has empty remote");
    }

    let repos_dir = cache_dir.join("repos");
    std::fs::create_dir_all(&repos_dir)?;

    let mirror = repos_dir.join(mirror_dir_name(remote));

    // Clone or fetch the mirror.
    if mirror.exists() {
        debug!(mirror = %mirror.display(), "fetching existing mirror");
        run_git(&["fetch", "origin", "--prune"], Some(&mirror)).await?;
    } else {
        debug!(mirror = %mirror.display(), remote = %remote, "cloning mirror");
        run_git(
            &["clone", "--bare", remote, mirror.to_str().unwrap_or("")],
            None,
        )
        .await?;
    }

    // Resolve the commit.
    let commit = if commit == "HEAD" || commit.is_empty() {
        run_git(&["rev-parse", "HEAD"], Some(&mirror)).await?
    } else {
        commit.to_string()
    };

    // Create the run worktree.
    let runs_dir = work_dir.join("runs");
    std::fs::create_dir_all(&runs_dir)?;
    let run_path = runs_dir.join(format!("{task_id}-{attempt}"));

    // Remove any stale worktree at this path.
    if run_path.exists() {
        let _ = run_git(
            &[
                "worktree",
                "remove",
                "--force",
                run_path.to_str().unwrap_or(""),
            ],
            Some(&mirror),
        )
        .await;
        let _ = std::fs::remove_dir_all(&run_path);
    }

    debug!(run_path = %run_path.display(), commit = %commit, "creating worktree");
    run_git(
        &[
            "worktree",
            "add",
            "--detach",
            run_path.to_str().unwrap_or(""),
            &commit,
        ],
        Some(&mirror),
    )
    .await?;

    // Create and checkout the run branch.
    if !branch.is_empty() {
        run_git(&["checkout", "-b", branch], Some(&run_path)).await?;
    }

    Ok(run_path)
}

#[allow(clippy::too_many_arguments)]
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
    // Download the bundle to a temp file.
    let bundle_path = cache_dir.join(format!("bundle-{task_id}-{attempt}.git"));
    std::fs::create_dir_all(cache_dir)?;

    debug!(url = %url, path = %bundle_path.display(), "downloading bundle");

    let response = reqwest::get(url).await?;
    if !response.status().is_success() {
        anyhow::bail!("bundle download failed: HTTP {}", response.status());
    }
    let bytes = response.bytes().await?;

    // Verify SHA-256.
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(&bytes);
    let actual = hex::encode(digest);
    if actual != sha256 {
        anyhow::bail!("bundle SHA-256 mismatch: expected {sha256}, got {actual}");
    }

    std::fs::write(&bundle_path, &bytes)?;

    // Clone from the bundle into a mirror.
    let repos_dir = cache_dir.join("repos");
    std::fs::create_dir_all(&repos_dir)?;
    let mirror = repos_dir.join(mirror_dir_name(url));

    if mirror.exists() {
        let _ = std::fs::remove_dir_all(&mirror);
    }

    run_git(
        &[
            "clone",
            "--bare",
            bundle_path.to_str().unwrap_or(""),
            mirror.to_str().unwrap_or(""),
        ],
        None,
    )
    .await?;

    // Clean up the bundle file.
    let _ = std::fs::remove_file(&bundle_path);

    // Now create the worktree from the mirror.
    let runs_dir = work_dir.join("runs");
    std::fs::create_dir_all(&runs_dir)?;
    let run_path = runs_dir.join(format!("{task_id}-{attempt}"));

    let commit = if commit == "HEAD" || commit.is_empty() {
        run_git(&["rev-parse", "HEAD"], Some(&mirror)).await?
    } else {
        commit.to_string()
    };

    run_git(
        &[
            "worktree",
            "add",
            "--detach",
            run_path.to_str().unwrap_or(""),
            &commit,
        ],
        Some(&mirror),
    )
    .await?;

    if !branch.is_empty() {
        run_git(&["checkout", "-b", branch], Some(&run_path)).await?;
    }

    Ok(run_path)
}

/// Clean up a run workspace: remove the worktree and its directory.
pub async fn cleanup_workspace(path: &Path, mirror: Option<&Path>) -> anyhow::Result<()> {
    if let Some(mirror) = mirror {
        let _ = run_git(
            &["worktree", "remove", "--force", path.to_str().unwrap_or("")],
            Some(mirror),
        )
        .await;
    }
    let _ = std::fs::remove_dir_all(path);
    Ok(())
}
