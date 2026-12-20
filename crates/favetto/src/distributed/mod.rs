//! Distributed execution: control-plane side (lease manager, scheduler,
//! worker-facing WebSocket endpoint).
//!
//! See `DISTRIBUTED_EXECUTION_PLAN.md` for the full design. This module
//! implements the daemon side: worker registry, lease fencing, the reaper,
//! and the `/worker` WebSocket endpoint.

pub mod artifacts;
pub mod lease;
pub mod scheduler;
pub mod worker_server;
