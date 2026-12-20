//! Worker protocol types for distributed task execution.
//!
//! These types define the contract between the favetto daemon (control plane)
//! and remote workers. Workers dial out over an authenticated WebSocket to the
//! daemon's `/worker` endpoint and exchange versioned MessagePack frames.
//!
//! The protocol follows the design in `DISTRIBUTED_EXECUTION_PLAN.md`:
//!
//! - Workers register with `worker.hello`, advertising identity, slots, labels,
//!   and agent inventory.
//! - The daemon grants leases with `lease.grant`; workers accept or reject.
//! - During execution the worker streams `run.events`, answers permission
//!   requests, heartbeats with `lease.heartbeat`, and settles with
//!   `run.complete` / `run.failed`.
//! - The daemon may send `lease.cancel` or `worker.drain`.
//!
//! All types use additive serde defaults so older peers tolerate unknown
//! fields and newer fields decode as absent on legacy payloads.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::model::{AgentUsage, Failure};
use crate::timestamp::Timestamp;

/// Current worker protocol version. The daemon rejects workers whose version
/// is incompatible (major mismatch).
pub const WORKER_PROTOCOL_VERSION: u32 = 1;

/// A stable identifier for a registered worker.
pub type WorkerId = Uuid;

/// A lease identifier — the fencing token for one task assignment.
pub type LeaseId = Uuid;

// ---------------------------------------------------------------------------
// Worker → daemon frames
// ---------------------------------------------------------------------------

/// `worker.hello` — sent immediately after the WebSocket upgrade. Registers
/// the worker's identity, capacity, labels, and agent inventory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerHello {
    /// Worker-chosen stable name (e.g. hostname). Unique per daemon.
    pub name: String,
    /// Protocol version the worker speaks.
    pub protocol_version: u32,
    /// Maximum concurrent ACP processes this worker can run.
    pub slots: u32,
    /// Free-form labels for scheduling (region, arch, repo, tier, …).
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// Agents available on this worker: name → launch descriptor.
    #[serde(default)]
    pub agents: BTreeMap<String, WorkerAgentInfo>,
}

/// One agent's inventory entry as advertised by a worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerAgentInfo {
    /// Resolved command path or name.
    pub command: String,
    /// Arguments that start the agent in ACP mode.
    #[serde(default)]
    pub args: Vec<String>,
    /// Version string reported by the agent, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Provider/model catalog fingerprint for cache-affinity scheduling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_fingerprint: Option<String>,
}

/// `worker.capacity` — advertises current free slots whenever they change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerCapacity {
    pub free_slots: u32,
}

/// `lease.accept` — the worker accepted a lease and will start execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseAccept {
    pub lease_id: LeaseId,
}

/// `lease.reject` — the worker refused a lease; the daemon requeues the task
/// without consuming an attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseReject {
    pub lease_id: LeaseId,
    pub reason: String,
}

/// `lease.heartbeat` — renews the lease before its TTL expires.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseHeartbeat {
    pub lease_id: LeaseId,
    /// Monotonic sequence number for idempotent reconnect retries.
    pub message_seq: u64,
}

/// `run.events` — a batch of normalized events for a leased run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEventBatch {
    pub lease_id: LeaseId,
    pub run_id: Uuid,
    /// Monotonic per-run sequence start for dedupe.
    pub seq_start: u64,
    pub events: Vec<WorkerRunEvent>,
}

/// One normalized event streamed from a worker run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerRunEvent {
    pub seq: u64,
    pub kind: String,
    pub payload: serde_json::Value,
}

/// `run.complete` — the worker finished the lease successfully.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunComplete {
    pub lease_id: LeaseId,
    pub run_id: Uuid,
    /// Structured result envelope (same shape as local execution output).
    pub output: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AgentUsage>,
    /// Git branch the worker pushed (push result mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Commit SHA(s) produced by the run.
    #[serde(default)]
    pub commits: Vec<String>,
    /// Whether the branch was pushed to the remote.
    #[serde(default)]
    pub pushed: bool,
    /// Artifact manifests for uploaded outputs.
    #[serde(default)]
    pub artifacts: Vec<ArtifactManifest>,
}

/// `run.failed` — the worker failed the lease.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunFailed {
    pub lease_id: LeaseId,
    pub run_id: Uuid,
    pub failure: Failure,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AgentUsage>,
}

/// `permission.response` — answers a daemon-relayed permission request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionResponse {
    pub lease_id: LeaseId,
    pub request_id: String,
    pub outcome: PermissionOutcome,
}

/// The worker's answer to a permission request.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PermissionOutcome {
    Allow,
    Deny,
    /// Cancel the whole run.
    Cancel,
}

// ---------------------------------------------------------------------------
// Daemon → worker frames
// ---------------------------------------------------------------------------

/// `worker.hello_ack` — the daemon's reply to `worker.hello`, carrying
/// scheduler settings the worker must honor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerHelloAck {
    /// Daemon-issued worker id.
    pub worker_id: WorkerId,
    /// Heartbeat interval the worker should use, in milliseconds.
    pub heartbeat_interval_ms: u64,
    /// Lease TTL in milliseconds.
    pub lease_ttl_ms: u64,
    /// Maximum concurrent leases the daemon will grant this worker.
    pub max_concurrent_leases: u32,
    /// Whether the daemon is requesting this worker to drain.
    #[serde(default)]
    pub draining: bool,
}

/// `lease.grant` — the daemon offers a self-contained task snapshot to a
/// worker with free capacity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseGrant {
    pub lease_id: LeaseId,
    pub run_id: Uuid,
    pub task_id: Uuid,
    /// 1-based attempt counter.
    pub attempt: u32,
    /// Catalog task name, for logs.
    pub task_name: String,
    /// Resolved external ACP agent name.
    pub agent: String,
    /// Agent launch configuration (command, args, env names).
    pub agent_config: WorkerAgentLaunch,
    /// Rendered prompt body (after variables and templates).
    pub prompt: String,
    /// Bounded JSON input values.
    #[serde(default)]
    pub input: serde_json::Value,
    /// Bounded JSON previous-task output, when the task depends on another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_output: Option<serde_json::Value>,
    /// Permission policy: "allow" | "deny" | "relay".
    pub permission_policy: String,
    /// Optional wall-clock deadline (Unix epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_at: Option<i64>,
    /// Workspace specification.
    pub workspace: WorkspaceSpec,
    /// Environment variable names/overrides; secret values stay worker-local.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional short-lived artifact upload token + limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_upload: Option<ArtifactUploadGrant>,
    /// Last event sequence the daemon has for this run (for resume).
    #[serde(default)]
    pub event_seq_start: u64,
    /// Lease expiry (Unix epoch ms), computed by the daemon.
    pub lease_expires_at: i64,
}

/// Agent launch configuration as sent in a lease.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerAgentLaunch {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment variable *names* to forward from the worker's own
    /// environment; values are never sent by the daemon.
    #[serde(default)]
    pub env_names: Vec<String>,
    /// Non-secret environment overrides.
    #[serde(default)]
    pub env_overrides: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Workspace specification for a leased task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum WorkspaceSpec {
    /// Git remote: the worker fetches the exact commit from the remote.
    Git {
        remote: String,
        commit: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        #[serde(default)]
        submodules: bool,
        /// Run branch name, scoped by task and attempt.
        branch: String,
    },
    /// Git bundle: the daemon serves a bundle the worker downloads.
    Bundle {
        /// Authenticated, resumable download URL.
        url: String,
        /// Expected SHA-256 of the bundle file.
        sha256: String,
        commit: String,
        branch: String,
    },
}

/// Short-lived artifact upload credential included in a lease.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactUploadGrant {
    pub token: String,
    pub upload_url: String,
    pub max_size_bytes: u64,
    /// Unix epoch ms when the token expires.
    pub expires_at: i64,
}

/// `lease.cancel` — the daemon revokes a lease; the worker kills the agent
/// and discards its result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseCancel {
    pub lease_id: LeaseId,
    pub reason: String,
}

/// `lease.lost` — the daemon informs the worker its lease was reassigned or
/// expired; the worker must clean up and stop.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseLost {
    pub lease_id: LeaseId,
}

/// `worker.drain` — the daemon asks the worker to stop accepting new leases
/// and finish existing ones before a deadline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerDrain {
    /// Unix epoch ms by which the worker should be idle.
    pub deadline_at: i64,
    /// Human-readable reason.
    #[serde(default)]
    pub reason: String,
}

/// `permission.request` — the daemon relays a permission prompt from a client
/// to the worker (phase 4 relay).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub lease_id: LeaseId,
    pub request_id: String,
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<String>,
}

// ---------------------------------------------------------------------------
// Worker frame envelope
// ---------------------------------------------------------------------------

/// Top-level worker protocol frame, tagged by direction and message kind.
///
/// Worker frames are separate from the client `/rpc` [`Frame`] so the two
/// auth scopes never mix. They share the same MessagePack codec.
///
/// Large variants are boxed to keep the enum size small.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerFrame {
    // Worker → daemon
    Hello(Box<WorkerHello>),
    Capacity(WorkerCapacity),
    LeaseAccept(LeaseAccept),
    LeaseReject(LeaseReject),
    LeaseHeartbeat(LeaseHeartbeat),
    RunEvents(Box<RunEventBatch>),
    RunComplete(Box<RunComplete>),
    RunFailed(Box<RunFailed>),
    PermissionResponse(PermissionResponse),
    // Daemon → worker
    HelloAck(WorkerHelloAck),
    LeaseGrant(Box<LeaseGrant>),
    LeaseCancel(LeaseCancel),
    LeaseLost(LeaseLost),
    WorkerDrain(WorkerDrain),
    PermissionRequest(PermissionRequest),
}

// ---------------------------------------------------------------------------
// Public domain types (stored in SQLite, exposed over /rpc)
// ---------------------------------------------------------------------------

/// A registered worker, as persisted and exposed via `workers.list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerInfo {
    pub id: WorkerId,
    pub name: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub slots: u32,
    pub free_slots: u32,
    pub protocol_version: u32,
    #[serde(default)]
    pub agents: BTreeMap<String, WorkerAgentInfo>,
    /// `connected` | `lost` | `draining`.
    pub status: String,
    #[serde(default)]
    pub draining: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heartbeat_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<Timestamp>,
}

/// Artifact metadata recorded at settlement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactManifest {
    pub kind: String,
    pub path_or_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// A persisted artifact record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactInfo {
    pub id: Uuid,
    pub task_id: Uuid,
    pub run_id: Uuid,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_or_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    pub created_at: Timestamp,
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_frame_round_trips() {
        let frame = WorkerFrame::Hello(Box::new(WorkerHello {
            name: "worker-01".to_string(),
            protocol_version: WORKER_PROTOCOL_VERSION,
            slots: 10,
            labels: BTreeMap::from([("region".to_string(), "us-east".to_string())]),
            agents: BTreeMap::from([(
                "opencode".to_string(),
                WorkerAgentInfo {
                    command: "opencode".to_string(),
                    args: vec!["acp".to_string()],
                    version: Some("1.0.0".to_string()),
                    catalog_fingerprint: None,
                },
            )]),
        }));
        let bytes = rmp_serde::to_vec_named(&frame).expect("encode");
        let decoded: WorkerFrame = rmp_serde::from_slice(&bytes).expect("decode");
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            serde_json::to_value(&decoded).unwrap()
        );
    }

    #[test]
    fn lease_grant_round_trips() {
        let grant = WorkerFrame::LeaseGrant(Box::new(LeaseGrant {
            lease_id: Uuid::new_v4(),
            run_id: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            attempt: 1,
            task_name: "build".to_string(),
            agent: "opencode".to_string(),
            agent_config: WorkerAgentLaunch {
                command: "opencode".to_string(),
                args: vec!["acp".to_string()],
                env_names: vec!["OPENCODE_API_KEY".to_string()],
                env_overrides: BTreeMap::new(),
                cwd: None,
            },
            prompt: "Build the project".to_string(),
            input: serde_json::json!({}),
            prev_output: None,
            permission_policy: "allow".to_string(),
            timeout_at: None,
            workspace: WorkspaceSpec::Git {
                remote: "https://github.com/example/repo.git".to_string(),
                commit: "abc123".to_string(),
                reference: None,
                submodules: false,
                branch: "favetto/build-123-1".to_string(),
            },
            env: BTreeMap::new(),
            artifact_upload: None,
            event_seq_start: 0,
            lease_expires_at: 1_700_000_000_000,
        }));
        let bytes = rmp_serde::to_vec_named(&grant).expect("encode");
        let decoded: WorkerFrame = rmp_serde::from_slice(&bytes).expect("decode");
        assert_eq!(
            serde_json::to_value(&grant).unwrap(),
            serde_json::to_value(&decoded).unwrap()
        );
    }

    #[test]
    fn unknown_fields_are_tolerated() {
        // A legacy peer that doesn't know `catalog_fingerprint` must still
        // decode a newer `WorkerAgentInfo`.
        let json = r#"{"command":"opencode","args":["acp"],"version":"1.0","catalog_fingerprint":"abc","future_field":42}"#;
        let info: WorkerAgentInfo = serde_json::from_str(json).expect("decode with unknown field");
        assert_eq!(info.command, "opencode");
        assert_eq!(info.catalog_fingerprint.as_deref(), Some("abc"));
    }

    #[test]
    fn missing_optional_fields_default() {
        let json = r#"{"command":"opencode"}"#;
        let info: WorkerAgentInfo = serde_json::from_str(json).expect("decode minimal");
        assert!(info.args.is_empty());
        assert!(info.version.is_none());
        assert!(info.catalog_fingerprint.is_none());
    }
}
