//! Lease manager: state machine, reaper, and fencing for distributed leases.
//!
//! A lease is the daemon's grant of one task attempt to one worker. Every
//! assignment carries a `lease_id` (the fencing token) and an expiry. The
//! reaper sweeps expired leases and requeues the task per the retry policy;
//! late settlements from a stale worker are rejected by conditional updates.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use time::Duration as TimeDuration;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::db;
use crate::state::State;

/// Lease manager configuration.
#[derive(Debug, Clone)]
pub struct LeaseManagerConfig {
    /// Lease time-to-live.
    #[allow(dead_code)]
    pub lease_ttl: TimeDuration,
    /// How often the reaper sweeps for expired leases.
    pub sweep_interval: StdDuration,
}

impl Default for LeaseManagerConfig {
    fn default() -> Self {
        Self {
            lease_ttl: TimeDuration::milliseconds(30_000),
            sweep_interval: StdDuration::from_millis(2_000),
        }
    }
}

/// The lease manager owns the reaper loop and exposes lease operations.
pub struct LeaseManager {
    state: Arc<State>,
    config: LeaseManagerConfig,
    shutdown: broadcast::Sender<()>,
}

impl LeaseManager {
    pub fn new(state: Arc<State>, config: LeaseManagerConfig) -> Self {
        let (shutdown, _) = broadcast::channel(1);
        Self {
            state,
            config,
            shutdown,
        }
    }

    /// Start the reaper background task.
    pub fn start_reaper(&self) -> tokio::task::JoinHandle<()> {
        let state = self.state.clone();
        let sweep = self.config.sweep_interval;
        let mut shutdown_rx = self.shutdown.subscribe();

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(sweep);
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        if let Err(e) = reap_expired(&state).await {
                            warn!(error = %e, "lease reaper sweep failed");
                        }
                    }
                    _ = shutdown_rx.recv() => {
                        debug!("lease reaper shutting down");
                        break;
                    }
                }
            }
        })
    }

    /// Shut down the reaper.
    #[allow(dead_code)]
    pub fn shutdown(&self) {
        let _ = self.shutdown.send(());
    }

    #[allow(dead_code)]
    pub fn lease_ttl(&self) -> TimeDuration {
        self.config.lease_ttl
    }
}

/// Sweep for expired leases and reap them. Returns the number reaped.
pub async fn reap_expired(state: &Arc<State>) -> anyhow::Result<usize> {
    let expired = db::find_expired_leases(&state.db).await?;
    let mut reaped = 0;
    for (lease_id, worker_id, run_id, task_id) in expired {
        match db::reap_lease(&state.db, lease_id, worker_id, run_id, task_id).await {
            Ok(true) => {
                reaped += 1;
                info!(%lease_id, %worker_id, %task_id, "reaped expired lease");
                state
                    .emit_event(
                        favetto_core::model::EventKind::LeaseExpired,
                        serde_json::json!({
                            "lease_id": lease_id,
                            "worker_id": worker_id,
                            "run_id": run_id,
                            "task_id": task_id,
                        }),
                    )
                    .await;
            }
            Ok(false) => {
                debug!(%lease_id, "lease already settled, skipping reap");
            }
            Err(e) => {
                warn!(%lease_id, error = %e, "failed to reap lease");
            }
        }
    }
    Ok(reaped)
}

/// Startup reconciliation: mark leases whose worker is not connected as
/// recoverable. Called once at daemon boot before the reaper starts.
pub async fn reconcile_on_startup(state: &Arc<State>) -> anyhow::Result<usize> {
    use sqlx::Row;

    let rows = sqlx::query(
        "SELECT tr.lease_id, tr.worker_id, tr.id, tr.task_id, w.status \
         FROM task_runs tr LEFT JOIN workers w ON tr.worker_id = w.id \
         WHERE tr.status = 'running' AND tr.lease_id IS NOT NULL",
    )
    .fetch_all(&state.db)
    .await?;

    let mut reconciled = 0;
    for row in rows {
        let worker_status: Option<String> = row.try_get("status").ok().flatten();
        let lease_id_str: String = row.get("lease_id");
        let worker_id_str: String = row.get("worker_id");
        let run_id_str: String = row.get("id");
        let task_id_str: String = row.get("task_id");

        if worker_status.as_deref() != Some("connected") {
            let lease_id = Uuid::parse_str(&lease_id_str).unwrap_or_default();
            let worker_id = Uuid::parse_str(&worker_id_str).unwrap_or_default();
            let run_id = Uuid::parse_str(&run_id_str).unwrap_or_default();
            let task_id = Uuid::parse_str(&task_id_str).unwrap_or_default();

            if db::reap_lease(&state.db, lease_id, worker_id, run_id, task_id)
                .await
                .unwrap_or(false)
            {
                reconciled += 1;
                info!(%lease_id, %worker_id, "reconciled orphaned lease on startup");
            }
        }
    }
    Ok(reconciled)
}
