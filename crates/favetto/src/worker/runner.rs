//! Lease runner: executes one leased task on the worker.
//!
//! For each accepted lease the runner:
//! 1. Prepares an isolated workspace directory.
//! 2. Spawns the ACP agent process.
//! 3. Sends the prompt and captures output.
//! 4. Settles the run (complete/failed) with output and usage.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, Mutex};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use favetto_core::model::{Failure, FailureKind};
use favetto_core::worker::{LeaseGrant, RunComplete, RunFailed, WorkerFrame};

use crate::worker::workspace;

/// Registry of running child processes keyed by lease_id, for cancellation.
pub type ProcessRegistry = Arc<Mutex<HashMap<Uuid, Arc<Mutex<Option<Child>>>>>>;

/// Handle a single lease grant: prepare workspace, run agent, settle.
pub async fn run_lease(
    grant: LeaseGrant,
    out_tx: Arc<mpsc::Sender<WorkerFrame>>,
    work_dir: PathBuf,
    cache_dir: PathBuf,
    registry: ProcessRegistry,
) -> anyhow::Result<()> {
    info!(
        lease_id = %grant.lease_id,
        task_name = %grant.task_name,
        agent = %grant.agent,
        "starting lease execution"
    );

    let lease_id = grant.lease_id;
    let result = execute_lease(&grant, &work_dir, &cache_dir, &registry).await;

    // Remove from registry.
    registry.lock().await.remove(&lease_id);

    match result {
        Ok(output) => {
            let complete = WorkerFrame::RunComplete(Box::new(RunComplete {
                lease_id: grant.lease_id,
                run_id: grant.run_id,
                output,
                session_id: None,
                session_title: None,
                exit_code: Some(0),
                usage: None,
                branch: None,
                commits: vec![],
                pushed: false,
                artifacts: vec![],
            }));
            if out_tx.send(complete).await.is_err() {
                warn!(lease_id = %grant.lease_id, "failed to send run.complete");
            }
        }
        Err(e) => {
            error!(lease_id = %grant.lease_id, error = %e, "lease execution failed");
            let failed = WorkerFrame::RunFailed(Box::new(RunFailed {
                lease_id: grant.lease_id,
                run_id: grant.run_id,
                failure: Failure::new(FailureKind::Agent, e.to_string()),
                output: None,
                session_id: None,
                exit_code: Some(1),
                usage: None,
            }));
            if out_tx.send(failed).await.is_err() {
                warn!(lease_id = %grant.lease_id, "failed to send run.failed");
            }
        }
    }

    Ok(())
}

/// Kill a running lease's agent process.
pub async fn cancel_lease(registry: &ProcessRegistry, lease_id: Uuid) -> bool {
    let child = {
        let reg = registry.lock().await;
        reg.get(&lease_id).cloned()
    };
    if let Some(child) = child {
        let mut guard = child.lock().await;
        if let Some(mut c) = guard.take() {
            if let Err(e) = c.kill().await {
                warn!(error = %e, %lease_id, "failed to kill agent process");
            }
            info!(%lease_id, "killed agent process for cancelled lease");
            true
        } else {
            false
        }
    } else {
        false
    }
}

/// Execute the lease: prepare workspace, spawn agent, capture output.
async fn execute_lease(
    grant: &LeaseGrant,
    work_dir: &Path,
    cache_dir: &Path,
    registry: &ProcessRegistry,
) -> anyhow::Result<serde_json::Value> {
    // Prepare the workspace.
    let task_id_str = grant.task_id.to_string();
    let run_dir = match workspace::prepare_workspace(
        &grant.workspace,
        cache_dir,
        work_dir,
        &task_id_str,
        grant.attempt,
    )
    .await
    {
        Ok(dir) => dir,
        Err(e) => {
            // If workspace prep fails (e.g. empty remote), fall back to a
            // plain directory so the agent can still run.
            warn!(error = %e, "workspace preparation failed, using plain directory");
            let dir = work_dir.join(format!("{}-{}", grant.task_id, grant.attempt));
            std::fs::create_dir_all(&dir)?;
            dir
        }
    };

    debug!(run_dir = %run_dir.display(), "prepared run directory");

    // If the agent command is empty, fail fast.
    if grant.agent_config.command.is_empty() {
        let _ = workspace::cleanup_workspace(&run_dir, None).await;
        anyhow::bail!("no agent command configured for lease");
    }

    // Build the agent command.
    let mut cmd = Command::new(&grant.agent_config.command);
    cmd.args(&grant.agent_config.args);
    cmd.current_dir(&run_dir);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);

    // Apply environment overrides.
    for (k, v) in &grant.agent_config.env_overrides {
        cmd.env(k, v);
    }
    // Forward named environment variables from the worker's environment.
    for name in &grant.agent_config.env_names {
        if let Ok(val) = std::env::var(name) {
            cmd.env(name, val);
        }
    }

    debug!(command = %grant.agent_config.command, "spawning agent process");

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = workspace::cleanup_workspace(&run_dir, None).await;
            anyhow::bail!(
                "failed to spawn agent '{}': {e}",
                grant.agent_config.command
            );
        }
    };

    // Register the child process for cancellation.
    let child_slot = Arc::new(Mutex::new(Some(child)));
    registry
        .lock()
        .await
        .insert(grant.lease_id, child_slot.clone());

    // Send the prompt to the agent's stdin, then take the child out of the
    // slot and wait for it. The slot is left as None so cancel_lease knows
    // the process is no longer tracked here.
    let output = {
        let mut guard = child_slot.lock().await;
        let Some(mut child) = guard.take() else {
            let _ = workspace::cleanup_workspace(&run_dir, None).await;
            anyhow::bail!("child process slot unexpectedly empty");
        };

        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(grant.prompt.as_bytes()).await {
                warn!(error = %e, "failed to write prompt to agent stdin");
            }
            let _ = stdin.shutdown().await;
        }

        match child.wait_with_output().await {
            Ok(o) => o,
            Err(e) => {
                let _ = workspace::cleanup_workspace(&run_dir, None).await;
                anyhow::bail!("failed waiting for agent: {e}");
            }
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    debug!(
        exit_code = output.status.code(),
        stdout_len = stdout.len(),
        stderr_len = stderr.len(),
        "agent process exited"
    );

    // Clean up the run directory.
    let _ = workspace::cleanup_workspace(&run_dir, None).await;

    if !output.status.success() {
        anyhow::bail!(
            "agent exited with status {}: {}",
            output.status.code().unwrap_or(-1),
            stderr
        );
    }

    Ok(serde_json::json!({
        "stdout": stdout,
        "stderr": stderr,
        "exit_code": output.status.code(),
    }))
}
