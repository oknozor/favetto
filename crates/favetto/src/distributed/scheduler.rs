//! Distributed scheduler: placement, capacity, and compatibility filters.
//!
//! The scheduler decides which connected worker should receive the next
//! pending task. It enforces:
//!
//! - **Capacity:** never grant more leases than a worker's free slots.
//! - **Compatibility:** required agent present, label selectors match.
//! - **Scoring:** least-loaded worker first, deterministic tie-break by id.
//! - **Global limits:** per-agent/provider/model caps on top of worker slots.
//!
//! Note: the lease dispatch in `worker_server.rs` currently calls
//! `db::lease_next_task` directly. This scheduler provides the placement
//! logic for a future centralized dispatch loop.

#[allow(dead_code)]
use std::collections::BTreeMap;
#[allow(dead_code)]
use std::sync::Arc;

use favetto_core::config::DistributedSettings;
use favetto_core::worker::WorkerId;

use crate::db::{self, WorkerRow};
use crate::state::State;

/// A scheduling decision: which worker should get the next lease.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SchedulingDecision {
    pub worker_id: WorkerId,
    pub worker_name: String,
}

/// The distributed scheduler.
#[allow(dead_code)]
pub struct DistributedScheduler {
    state: Arc<State>,
    settings: DistributedSettings,
}

#[allow(dead_code)]
impl DistributedScheduler {
    pub fn new(state: Arc<State>, settings: DistributedSettings) -> Self {
        Self { state, settings }
    }

    /// Find the best worker for a task requiring the given agent.
    ///
    /// Returns `None` when no connected worker has compatible capacity.
    pub async fn select_worker(
        &self,
        required_agent: Option<&str>,
        required_labels: &BTreeMap<String, String>,
    ) -> anyhow::Result<Option<SchedulingDecision>> {
        let workers = db::list_workers(&self.state.db).await?;

        let mut candidates: Vec<&WorkerRow> = workers
            .iter()
            .filter(|w| {
                // Must be connected and not draining.
                if w.status != "connected" || w.draining {
                    return false;
                }
                // Must have free slots.
                if w.free_slots == 0 {
                    return false;
                }
                // Must not exceed max leases per worker.
                let active = w.slots - w.free_slots;
                if active >= self.settings.max_leases_per_worker {
                    return false;
                }
                // Must have the required agent.
                if let Some(agent) = required_agent {
                    if !w.agents.contains_key(agent) {
                        return false;
                    }
                }
                // Must match required labels.
                for (k, v) in required_labels {
                    if w.labels.get(k) != Some(v) {
                        return false;
                    }
                }
                // Check global per-agent limits.
                if let Some(agent) = required_agent {
                    if let Some(&limit) = self.settings.limits.get(agent) {
                        if active >= limit {
                            return false;
                        }
                    }
                }
                true
            })
            .collect();

        // Score: least-loaded first (most free slots), tie-break by worker id.
        candidates.sort_by(|a, b| {
            b.free_slots
                .cmp(&a.free_slots)
                .then_with(|| a.id.cmp(&b.id))
        });

        Ok(candidates.first().map(|w| SchedulingDecision {
            worker_id: w.id,
            worker_name: w.name.clone(),
        }))
    }

    /// Check whether distributed execution is enabled.
    pub fn enabled(&self) -> bool {
        self.settings.enabled
    }
}
