# Distributed execution plan

Status: proposed
Goal: run a fleet of favetto tasks (for example 100 independent tasks) in
parallel across many machines, while the daemon remains the single control
plane, source of truth, and observation point.

## 1. Problem

Today every part of a run is local to the daemon process:

- `executor::dispatch_loop` polls SQLite (`db::next_pending_tasks`), claims a
  task with `db::claim_task`, creates a local git worktree, and spawns the ACP
  agent as a child of the daemon (`run_one` in `crates/favetto/src/executor.rs`).
- Worktrees, agent processes, session files, and any branches live on the
  daemon host.
- Events, permission prompts, and results are exchanged in-process through
  `State`, `EventBus`, and the agent manager.
- The remote API (`/rpc` over WebSocket) lets clients observe and control one
  daemon; it is not a worker protocol.

Scaling to 100 concurrent tasks on one machine hits CPU, disk, agent CLI, and
credential limits, and couples task lifetime to the daemon host. The target is
a control plane plus a pool of workers: tasks are queued once, leased to
workers, executed in isolated workspaces, streamed back as events, and settled
exactly once from the control plane's point of view.

## 2. Design principles

1. **One control plane, many dumb workers.** SQLite stays authoritative and is
   never exposed over the network. Workers do not open the daemon database or
   load the global catalog.
2. **Workers dial out.** A worker opens an authenticated WebSocket to the
   daemon. No inbound ports, no NAT/firewall changes, and workers can live on
   another network or cloud.
3. **Leases with fencing, not locks.** Every assignment has a lease token and
   deadline. A partition or slow machine loses the lease; a late result from
   the old worker is rejected by a conditional database update.
4. **At-least-once execution, exactly-once state transitions.** A worker may
   be retried after a lease expiry, but the daemon's task/run transitions are
   fenced and idempotent. Side effects inside a task are the task's
   responsibility (documented).
5. **The worker owns execution, the daemon owns policy.** Scheduling, retry,
   rate limits, catalog snapshots, auth, and persistence are daemon decisions.
   The worker only runs the lease it was given and reports what happened.
6. **Minimal fork of the existing runtime.** Reuse the existing `run_one`,
   ACP supervisor, event normalization, and retry policies where possible;
   extract them from daemon-only assumptions instead of writing a second agent
   runner.

## 3. Target architecture

```text
                       ┌────────────────────────────────────────────┐
 TUI / GPUI ── /rpc ──►│              favetto daemon                │
 (existing clients)    │  catalog · SQLite · event bus · scheduler  │
                       │  worker registry · lease reaper · /worker  │
                       └───────▲───────────▲───────────▲────────────┘
                               │ wss       │ wss       │ wss  (outbound)
                    ┌──────────┴──┐ ┌──────┴──────┐ ┌──┴──────────┐
                    │  worker A   │ │  worker B   │ │  worker C   │
                    │  10 slots   │ │  10 slots   │ │  10 slots   │
                    │  10 ACP     │ │  10 ACP     │ │  10 ACP     │
                    │  processes  │ │  processes  │ │  processes  │
                    └──────┬──────┘ └──────┬──────┘ └──────┬──────┘
                           │ git fetch/push│               │
                           └───────────────┴───────────────┘
                                  git remote / artifact store
```

A fleet of 10 workers with 10 slots each serves 100 concurrent tasks. Workers
may be long-lived VMs, containers, or autoscaled instances; they are
interchangeable apart from labels and repo caches.

### Components

- **Control plane (existing daemon, extended):**
  - keeps the existing task graph, `needs`/`spawn` semantics, retry policy, and
    event log;
  - maintains the worker registry and capacity;
  - leases runnable tasks to compatible workers and enforces global limits;
  - reaps expired leases, fences late worker reports, and persists events;
  - serves `/rpc` (clients) and `/worker` (workers) on the same axum server.
- **Worker runtime (`favetto worker`, new subcommand in the same binary):**
  - connects outbound over `wss://` and registers identity, slots, labels, and
    available agents;
  - accepts leases up to its slot count and starts one ACP agent per lease;
  - prepares an isolated git workspace, runs the agent, streams normalized
    events, handles cancel, and settles the run;
  - spools events/outcomes locally across brief disconnects;
  - cleans up worktrees with local retention rules.
- **Artifact/data path:** git remote for branches and commits, plus an
  authenticated daemon artifact endpoint for bundles/patches/output files when
  workers cannot push.

### Non-goals for the first version

- Distributed or replicated SQLite, leader election, and multi-daemon HA.
- Migrating a live interactive session between workers.
- Distributed execution of built-in `kind = "action"` tasks (they stay on the
  control plane in v1; see §7).
- Network filesystems as a workspace strategy.
- Exactly-once external side effects.

## 4. Worker protocol

Reuse the existing MessagePack `Frame` codec and WebSocket transport
(`crates/favetto-wire`, `crates/favetto-core/src/wire.rs`) on a dedicated
`/worker` endpoint. Do not overload public `/rpc` methods that clients can call.
Worker frames are versioned; the daemon rejects workers with incompatible
protocol versions.

### Connection lifecycle

1. Worker connects to `/worker` with a worker credential (see §9).
2. `worker.hello` sends worker id, protocol version, labels, slot count, and
   agent inventory (name, command resolution, version, provider/model catalog
   fingerprint).
3. Daemon registers/refreshes the worker and replies with scheduler settings:
   heartbeat interval, lease TTL, max concurrent leases, and whether draining
   is requested.
4. Worker advertises free capacity with `worker.capacity` whenever it changes.
5. Daemon sends `lease.grant { lease_id, task snapshot, workspace spec,
   limits }` when it has work and the worker has an accepted slot. The worker
   answers `lease.accept` or `lease.reject { reason }`.
6. During execution the worker sends batched `run.events`, answers
   `permission.request`/`elicitation.request` from the daemon, renews the lease
   with `lease.heartbeat`, and finally sends `run.complete` or `run.failed`.
7. Daemon may send `lease.cancel` or `worker.drain`. If a lease is revoked or
   reassigned, the worker kills the local agent and discards its result.

Worker request/response calls carry a request id and are idempotent by
`(worker_id, lease_id, message_seq)` so reconnects can retry safely.

### Lease payload

The lease is a self-contained snapshot so a worker never needs the catalog or
database:

```text
lease_id            UUID, fencing token
run_id / task_id    persisted by the control plane
attempt             u32
task_name           for logs
agent               resolved external ACP agent name + launch config id
prompt              rendered prompt body (after variables and templates)
input / prev        bounded JSON values, same bounds as local execution
permission_policy   "allow" | "deny" | "relay"
timeout             optional wall-clock deadline
workspace           { kind: "git", remote, commit, submodules, branch }
env                 names/overrides only; secret values stay worker-local
artifact_upload     optional short-lived upload token + size limits
event_seq_start     last event sequence daemon has for this run
```

The control plane renders templates, validates required variables, resolves the
catalog definition, and computes the workspace spec before leasing. This keeps
worker behavior deterministic and prevents a worker from running a stale task
definition.

### Lease state machine

```text
pending ──lease──► leased ──accept──► running ──complete──► succeeded
  ▲                   │                 │
  │                   └──reject/expire──┤
  │                                     ├──failed──► failed (retry policy may requeue)
  └──────────expire/reap────────────────┴──cancel──► cancelled
```

- `leased` and `running` are both represented as `running` on the public
  `Task` for compatibility; add worker/lease detail to `task_runs` and a
  worker-facing view.
- Lease TTL defaults: 30 s, heartbeat every 10 s, reaper every 2 s. All
  deadlines are computed on the daemon; workers use monotonic elapsed time and
  server-provided TTL rather than trusting local wall clocks.
- On expiry, the reaper marks the attempt `interrupted` with
  `FailureKind::Infrastructure` and applies the existing retry policy
  (`[executor.retry]`). The task becomes pending again only when an attempt is
  available; otherwise it is terminal with a clear failure.
- Every settlement runs in a transaction with
  `WHERE task_id = ? AND lease_id = ? AND status = 'running'`. A stale worker's
  `run.complete` is rejected with `lease_lost`; it must clean up its workspace
  and stop.

## 5. Scheduling and capacity for a 100-task fleet

The scheduler replaces "pull next pending row in the daemon" with "lease the
next compatible pending row to a connected worker with capacity".

- **Capacity:** each worker advertises `slots` (max concurrent ACP processes)
  and maintains free slots. The daemon never grants more leases than the
  worker's currently advertised free capacity. A worker rejection immediately
  returns the slot and requeues the task without consuming an attempt.
- **Compatibility filters:** required agent name/version present, workspace
  repo allowed or fetchable, labels/selector match (region, arch, repo,
  tier), and task `worktree = false` policy honored.
- **Scoring:** least-loaded worker first, with optional affinity to a worker
  that already has the repo mirror cached. Deterministic tie-break by worker id
  for testability.
- **Global limits:** in addition to worker slots, enforce daemon-side limits
  per agent, provider, model, and workflow root. A hundred ACP agents sharing
  one provider credential need a configured limit (for example
  `max_concurrent = 20` for `opencode`), or they will all hit rate limits at
  once. Limits can be configured per provider/model in the config.
- **Fairness:** cap active leases per workflow root (configurable) so one
  100-child fan-out cannot starve unrelated tasks. Default: no cap per root
  when total capacity is sufficient; optional per-root cap for multi-tenant
  daemons.
- **Retry delay:** keep `retry_at` handling in the claim query so backoff is
  unchanged.
- **Batching:** claim/lease in small batches only when workers have capacity;
  keep SQLite write transactions short. With SQLite WAL and one dispatcher
  this comfortably handles hundreds of leases per minute; the 100-task case is
  burst scheduling, not high transaction throughput.

## 6. Workspace and results on a worker

Workers do not share a filesystem with the daemon. A task's source and output
must cross a network boundary explicitly.

### Input workspace

Resolve the workspace on the daemon into one of:

1. **Git remote (default):** `workspace = { remote, commit, ref? }`. The
   worker maintains a bare mirror per canonical remote under
   `<worker.cache_dir>/repos/<hash>`, serializes fetches with a per-repo lock
   and singleflight, fetches the exact commit, and creates a per-run worktree
   or detached checkout under `<worker.work_dir>/runs/<task>-<attempt>`. The
   run branch is `favetto/<task>-<task_id>` as today. The daemon only leases
   tasks whose commit is reachable from the configured remote, or selects the
   bundle path below.
2. **Git bundle (local/unpushed commits):** the daemon creates a bundle for
   the base commit (or serves a prebuilt one) and the worker downloads it over
   an authenticated, resumable artifact URL, unpacks it into the mirror, then
   creates the run checkout. Use for local repos or commits not yet pushed.
3. **Snapshot (phase 4):** tarball of a non-git directory with an explicit
   size cap and digest; not needed for the 100-task git use case.

Repo identity, base SHA, and whether the commit is remotely reachable are
recorded on the lease so the task fails fast with `InvalidInput` rather than
starting an agent in the wrong tree.

### Output

At completion the worker reports:

- git branch name and commit SHA(s), and whether it pushed the branch to the
  target remote or provides a bundle/patch artifact;
- structured result envelope and bounded output (same shape as today);
- usage/token/cost, exit code, failure classification;
- artifact manifests with path, size, SHA-256, and upload/keep location.

Two supported result modes:

- **Push (recommended):** the worker pushes the run branch to the git remote
  using worker-local credentials. The daemon records the branch/commit, and
  the existing TUI/GPUI workflow views can inspect it via the remote.
- **Upload:** the worker uploads a git bundle/patch and selected files to the
  daemon artifact endpoint with a short-lived token. The daemon stores them
  under `<data_dir>/artifacts/<task_id>/<run_id>/`, records metadata in SQLite,
  and serves them to clients. Caps and checksums are mandatory.

Worktree and mirror retention become worker-local settings (same shape as
`[executor.worktree_retention]`). The daemon's `prune_worktrees` only handles
local execution; worker-side GC is reported in worker heartbeats so orphaned
space is visible.

### Branch/commit collision on retry

A reassigned task may start a second attempt while the first attempt's work
exists on a worker. Settlement is fenced, so only one attempt can win in the
database, but both may have pushed commits. Use branch names scoped by task
and attempt (`favetto/<task>-<id>-<attempt>`) for distributed runs, or require
tasks to be idempotent; document that a lease expiry can duplicate external
side effects.

## 7. Execution scope and features per phase

### Agent tasks

Remote workers run `TaskKind::Agent` tasks only in v1. They invoke the same
ACP agent runtime and normalization code as local execution. The daemon
already resolved the prompt and variables; the worker needs the agent launch
config and local secrets.

### Action tasks

Built-in `kind = "action"` tasks stay on the control plane in v1. They are
deterministic, cheap, may gate `spawn` on the result, and often depend on
daemon-local files. If an action task later needs remote execution, package its
implementation into the worker binary and lease it like an agent task, with
the same snapshot rules.

### Interactive sessions and permission prompts

- Non-interactive tasks are the default and required for remote execution in
  v1.
- Task permission policy `ask` must be resolved without a human: v1 allows
  `allow`/`deny` on workers; `ask` tasks are rejected for remote leasing until
  relay exists (or fail closed with a clear lease error).
- Phase 4 adds relayed prompts: worker sends a permission/elicitation request
  through the lease channel, daemon forwards it to a connected client (existing
  pending-prompt UI), and the answer returns over the same lease. If no client
  answers before the policy timeout, it fails closed as today.
- Remote interactive sessions are not reattachable on a different worker. Pin
  them to the worker that owns the workspace or keep interactive sessions
  local; the UI shows the owning worker.

### Sessions

`agent_sessions` rows gain `worker_id` / `execution = "local" | "remote"`.
Session event persistence stays in the daemon (events are relayed by the
worker), but session artifacts (ACP session state, worktree refs) live on the
worker. Session resume/load for remote sessions requires the original worker
or a synced workspace snapshot; defer unless a concrete use case appears.

## 8. Reliability and backpressure

- **Connection loss:** worker keeps running its leases until a local lease
  deadline passes without a successful renewal, then kills the agents and
  requeues locally spooled completions for retry on reconnect. If the daemon
  already reassigned the lease, the old worker receives `lease_lost` and
  discards its result.
- **Daemon restart:** workers reconnect with exponential backoff plus jitter.
  Startup reconciliation marks leases whose worker is not connected as
  recoverable after TTL, using the existing `reconcile` path with the new lease
  fields. Worker reconnect does not silently revive an expired lease.
- **Worker crash:** lease expires, reaper requeues per retry policy. The worker
  identity stays known (last heartbeat, labels) for diagnostics; subprocesses
  die with the worker/host.
- **Duplicate/late messages:** event batches carry monotonic per-run sequence
  numbers; daemon ignores duplicate `(run_id, seq)` and rejects events for a
  lease it no longer owns. Completion and failure are idempotent by lease id.
- **Event backpressure:** batch events (for example 100 ms or 64 KiB), spool
  to a bounded local queue, and cap disk usage per worker. Text output keeps
  the existing output-byte truncation; never drop terminal state. If the spool
  is full, stop the agent or fail the lease with an infrastructure failure
  rather than OOMing the worker.
- **Cancellation:** `lease.cancel` reaches the worker immediately over the
  connection; the worker kills the agent process group and reports
  `cancelled`. Persistent cancellation survives reconnect through daemon state.
  If the worker is unreachable, the reaper marks the lease revoked; on
  reconnect the worker gets `lease_lost` and kills the process.
- **Clock skew:** daemon timestamps and lease deadlines are authoritative.

## 9. Security

- **Worker authentication:** separate worker identity and token scope from the
  client bearer token. Recommended: an enrollment token exchanged once for a
  per-worker credential stored in a mode-0600 file (`~/.local/share/favetto/worker-token`),
  with rotation and revocation via CLI/RPC. Require `wss://` (or mTLS) for
  non-loopback workers; reject worker auth on public `/rpc` and client auth
  scope on `/worker`.
- **Least privilege:** workers may only register, receive leases for their
  identity, stream events for their leases, and settle them. They cannot read
  the catalog, list other tasks, call admin RPCs, or alter scheduler policy.
- **Secrets:** API keys, git credentials, signing keys, and MCP secrets stay
  worker-local from the worker config/environment. The lease carries names and
  non-secret overrides only. Never persist secret values in events, task
  output, or lease records.
- **Artifacts:** short-lived scoped upload/download URLs, size limits, SHA-256
  verification, and path traversal protection on file paths in manifests.
- **Agent isolation:** each run stays in its own directory/worktree with the
  existing worktree isolation assumptions; worker-level container/VM isolation
  is an operator deployment choice and documented as recommended for
  untrusted repositories.

## 10. Data model and config changes

Additive SQLite migrations (same style as existing `task_runs` migrations):

```sql
CREATE TABLE workers (
  id TEXT PRIMARY KEY,              -- daemon-issued UUID or stable name id
  name TEXT UNIQUE NOT NULL,
  labels_json TEXT NOT NULL DEFAULT '{}',
  slots INTEGER NOT NULL,
  free_slots INTEGER NOT NULL DEFAULT 0,
  protocol_version INTEGER NOT NULL,
  agent_inventory_json TEXT NOT NULL DEFAULT '{}',
  status TEXT NOT NULL,             -- connected | lost | draining
  draining INTEGER NOT NULL DEFAULT 0,
  connected_at INTEGER,
  last_heartbeat_at INTEGER,
  last_seen_at INTEGER
);

-- task_runs additions
ALTER TABLE task_runs ADD COLUMN worker_id TEXT;
ALTER TABLE task_runs ADD COLUMN lease_id TEXT;
ALTER TABLE task_runs ADD COLUMN lease_expires_at INTEGER;
ALTER TABLE task_runs ADD COLUMN heartbeat_at INTEGER;
ALTER TABLE task_runs ADD COLUMN queued_at INTEGER;  -- when leased vs started

CREATE TABLE artifacts (
  id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL,
  run_id TEXT NOT NULL,
  kind TEXT NOT NULL,               -- branch | bundle | patch | file
  path_or_ref TEXT,
  sha256 TEXT,
  size_bytes INTEGER,
  created_at INTEGER NOT NULL
);
```

Add indexes for `(status, lease_expires_at)` and `(worker_id, status)`. Extend
`db::prune` for `workers` (keep recently lost for diagnostics), `artifacts`
(delete blobs with task retention or a separate artifact retention), and keep
`task_runs` pruning consistent.

Config sketch:

```toml
[executor]
parallel = true
max_concurrency = 4          # local slots; keep existing behavior

[distributed]
enabled = false              # or mode = "local" | "distributed"
lease_ttl_ms = 30000
heartbeat_interval_ms = 10000
sweep_interval_ms = 2000
max_leases_per_worker = 100
artifact_dir = "~/.local/share/favetto/artifacts"
# require_tls = true
# allowed repo remotes via [repos] entries

[distributed.limits]
# Per-agent/provider/model caps applied on top of worker slots.
# opencode = 20
# provider.anthropic = 10

[worker]
name = "worker-01"           # default: hostname
slots = 10
work_dir = "~/.local/share/favetto/worker/runs"
cache_dir = "~/.local/share/favetto/worker/repos"
spool_dir = "~/.local/share/favetto/worker/spool"
labels = { region = "us-east", repo = "favetto" }
# control_url = "wss://favetto.example.com/worker"
# token_file = "~/.local/share/favetto/worker-token"
# labels can also be passed on the CLI: --label key=value
```

CLI additions:

```text
favetto worker [--config PATH] [--control wss://.../worker] [--name NAME]
               [--slots N] [--label k=v]... [--work-dir PATH]
favetto worker token [--data-dir PATH]       # enroll/issue/revoke helpers
favetto workers list                          # optional admin/CLI inspection
```

Wire/domain additions in `favetto-wire`/`favetto-core`: `WorkerId`,
`WorkerInfo`, `Lease`, `LeaseResult`, `WorkerEventBatch`, worker frame/version
types with legacy-safe serde defaults. Public `TaskRun` gains optional
`worker_id` and lease metadata; existing clients ignore unknown fields. Public
RPC additions (`workers.list`, optional `workers.drain`) and event kinds
(`WorkerConnected`, `WorkerLost`, `TaskLeased`, `LeaseExpired`) are generated
into `docs/reference/*` via `cargo run -p favetto -- __doc`.

## 11. Code touchpoints

| Area | Files / modules | Change |
|---|---|---|
| Worker protocol types | `crates/favetto-wire/src/worker.rs` (new), `model.rs` | Lease, worker snapshot, frames, additive serde |
| Config | `crates/favetto-core/src/config.rs` | `[distributed]`, `[worker]`, limits, validation |
| Persistence | `crates/favetto/src/db.rs` | Workers/leases/artifacts schema, atomic lease claim with fencing, heartbeats, reaper queries, prune |
| Scheduler | `crates/favetto/src/scheduler.rs` or new `distributed/scheduler.rs` | Placement, capacity, compatibility, provider limits |
| Lease manager | new `crates/favetto/src/distributed/lease.rs` | State machine, reaper, fencing, startup reconciliation |
| Worker edge | `crates/favetto/src/distributed/worker_server.rs`, `transport.rs` | `/worker` WebSocket auth, session handling, event/settlement ingestion |
| Worker runtime | new `crates/favetto/src/worker/` (connection, runner, workspace, spool, artifacts) | Connect, claim/accept, workspace prepare, run ACP, stream, settle |
| Executor extraction | `crates/favetto/src/executor.rs`, `agents.rs` | Split dispatch from `run_one`; make run context lease-driven; keep local execution intact |
| Auth | `crates/favetto/src/auth.rs`, `server.rs` | Worker-token scope, enrollment/rotation, `/worker` authorization |
| CLI | `crates/favetto/src/cli.rs`, `main.rs` | `worker` subcommand and flags |
| Observation | `server.rs`, TUI/GPUI | Worker status in task/run detail, worker list view, live event routing |
| Docs | `docs/guide/distributed.md` (new), `docs/reference/*`, `config.example.toml` | User guide, config, worker API/events; regenerate `__doc` |
| Tests | `crates/favetto/tests/distributed_*` | Fake ACP agent, multi-worker integration, chaos cases |

Keep the worker runtime in `crates/favetto` initially because it reuses the
ACP agent manager, event normalizers, and git helpers already in that crate.
Extract a `favetto-worker` crate only if independent deployment or binary size
makes it worthwhile; the protocol stays in `favetto-wire`.

## 12. Delivery phases

Each bullet is independently reviewable and shippable. Do not enable remote
workers until Phase 2 is complete and tested.

### Phase 0 — decisions and protocol spike

- Write the worker frame/serde structs with version negotiation and additive
  fields; add legacy-compat decode tests.
- Add the worker config types and CLI skeleton (`favetto worker --help`);
  reject `favetto worker` clearly when distributed mode is disabled.
- Spike: connect a fake worker over `/worker`, exchange hello/capacity/lease
  frames, and settle a no-op run through the existing SQLite transaction.
- Acceptance: unit tests for lease state machine and fencing; generated docs
  compile; existing behavior untouched with `[distributed].enabled = false`.

### Phase 1 — durable leases and worker registry

- Add `workers`, lease columns on `task_runs`, artifacts table; run additive
  migrations on a legacy DB.
- Implement `lease_next_task` (atomic claim + lease id + expiry) and
  `settle_lease` / `fail_lease` conditional updates; reuse existing retry
  policy.
- Implement reaper and startup reconciliation; make both idempotent and
  covered by tests for connection loss, expired lease, and late settlement.
- Add worker auth scope and enrollment/rotation commands. Require TLS for
  non-loopback worker connections.
- Acceptance: two simulated dispatchers cannot claim the same task; stale
  lease settlement is rejected; reaper requeues exactly once per expiry;
  `cargo nextest` and docs gates pass.

### Phase 2 — distributed agent execution MVP

- Worker runtime: persistent connection, register/heartbeat, capacity,
  accept/reject, cancel, reconnect with backoff, local lease watchdog.
- Workspace: canonical git remote + exact commit fetch, per-repo mirror lock,
  per-run worktree/checkout, branch naming, cleanup/retention; bundle fallback
  for locally reachable commits.
- Execute non-interactive `TaskKind::Agent` through the extracted ACP runner;
  stream batched normalized events to the daemon and persist them through the
  existing event/agent-event paths.
- Settlement: conditional complete/failed, output/usage/failure/report,
  branch push or artifact upload, worktree cleanup.
- Daemon scheduler: compatibility filters, slots, per-agent/provider limits,
  optional root fairness cap.
- Public visibility: `worker_id`/lease state on task runs in `tasks.get`, task
  detail, and events; worker connection/loss events; minimal `workers.list`
  RPC and TUI status line.
- Acceptance: one daemon + 3 workers in tests runs 20 fake-agent tasks
  concurrently, cancels one, kills one worker mid-run and sees the lease
  reassigned, and leaves no duplicate terminal state.

### Phase 3 — hardening and the 100-task milestone

- Local spool with bounded disk, event sequence dedupe, idempotent settlement
  across reconnects, and `lease_lost` cleanup.
- Graceful worker drain (`worker.drain`, shutdown deadline, unstarted leases
  returned).
- Artifact endpoint with scoped upload/download tokens, size caps, checksums,
  retention; git bundle mode end-to-end.
- Provider/model rate limits enforced globally across workers; worker metrics
  and health in `/metrics`; TUI/GPUI worker list and per-run worker detail.
- Load and chaos tests: 10 workers x 10 slots, 100 concurrent tasks against a
  fake ACP agent; kill/restart workers and daemon; simulate network partition;
  verify event completeness, lease expiry, bounded memory/disk, and no lost
  terminal outcomes.
- Deployment docs: config examples for VMs/systemd and containers/Kubernetes,
  worker image contents (agent CLIs, git, worker token), TLS/proxy setup, and
  secret placement.
- Acceptance: a scripted 100-task fan-out completes on the test fleet with
  all results recorded once, worker loss recovered within lease TTL + sweep,
  and a documented runbook for scaling up/down workers.

### Phase 4 — advanced features (only on demand)

- Permission/elicitation relay for remotely executed `ask` tasks and remote
  session viewing.
- Snapshot workspaces for non-git directories; content-addressed workspace
  cache to speed repeated runs of the same commit.
- Autoscaling integration (queue depth/capacity metrics to cloud autoscaler or
  Kubernetes worker Deployment); optional worker pools by label.
- Multi-daemon HA with shared Postgres (major project; SQLite remains the
  single-node control plane until then).

## 13. Testing strategy

- **Unit:** placement/scoring, capacity accounting, provider limits, workspace
  spec resolution, lease TTL/heartbeat arithmetic, event batch dedupe, spool
  bounds, artifact path safety.
- **Database:** legacy migration, concurrent lease claims, conditional
  settlement, reaper idempotence, prune including workers/artifacts/leases.
- **Protocol:** frame round-trips, version mismatch rejection, unknown-field
  tolerance, auth-scope isolation (`/worker` token cannot call `/rpc` and vice
  versa).
- **Integration:** in-process fake ACP agent; real ACP worker test over
  loopback WebSocket; disconnect/reconnect during a run; cancel while offline;
  lease expiry with a stalled worker; duplicate completion after reconnect;
  worker drain with queued and running leases.
- **End-to-end/chaos:** multi-process workers, `kill -9` worker mid-run, daemon
  restart with connected workers, 100 concurrent fake runs, bounded output
  and artifact limits.
- **Gates:** all `AGENT.md` checks, generated `docs/reference/*` regeneration
  (`cargo run -p favetto -- __doc` with clean diff), `docs_site` test, and
  VitePress `docs:check` in the same change as any config/RPC/event addition.

## 14. Risks and mitigations

| Risk | Mitigation |
|---|---|
| Duplicate side effects after lease expiry | Fencing prevents duplicate *state*; scope branches by attempt, document at-least-once semantics, and make retry policy conservative (infra retries only) |
| 100 agents overwhelm one provider | Global per-agent/provider/model concurrency limits plus configurable root fairness caps |
| Worker cannot access source or push results | Explicit `remote`/`bundle` repo strategies, artifact upload fallback, fail-fast validation before leasing |
| Agent permission prompts block remote runs | Restrict remote v1 to non-interactive tasks with `allow`/`deny`; add relay in Phase 4 |
| Event flood or reconnect storms | Batching, sequence dedupe, bounded local spool, backoff+jitter, capacity-based leasing |
| Secrets leak to daemon/events | Worker-local secrets only; lease carries names; artifact tokens short-lived; redact/validate output paths |
| SQLite becomes bottleneck/HA limitation | Keep transactions short, batch minimally, single active daemon; document Postgres/HA as later milestone if measured contention appears |
| Remote session state stranded on a worker | Pin remote interactive sessions to their worker or keep them local; record `worker_id` and surface it in UI |
| Wire/docs drift | Additive serde defaults, legacy-decode tests, regenerate reference in each PR per `AGENT.md` |
