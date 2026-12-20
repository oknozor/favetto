//! Lease runner: executes one leased task on the worker.
//!
//! For each accepted lease the runner:
//! 1. Prepares an isolated git workspace (mirror + worktree).
//! 2. Spawns the ACP agent process.
//! 3. Streams normalized events back to the daemon.
//! 4. Settles the run (complete/failed) with output and usage.

use std::sync::Arc;

use tokio::sync::mpsc;
use tracing::{debug, info};

use favetto_core::worker::{LeaseGrant, WorkerFrame};

/// Handle a single lease grant: prepare workspace, run agent, settle.
pub async fn run_lease(
    grant: LeaseGrant,
    out_tx: Arc<mpsc::Sender<WorkerFrame>>,
) -> anyhow::Result<()> {
    info!(
        lease_id = %grant.lease_id,
        task_name = %grant.task_name,
        agent = %grant.agent,
        "starting lease execution"
    );

    // TODO: Phase 2 — workspace preparation, ACP agent spawn, event streaming.
    // For now this is a stub that immediately reports success.

    debug!(lease_id = %grant.lease_id, "lease runner stub — not yet implemented");
    Ok(())
}
