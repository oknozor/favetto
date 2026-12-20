//! Worker-facing WebSocket endpoint (`/worker`).
//!
//! Workers dial out over an authenticated WebSocket. This module handles the
//! connection lifecycle: auth, `worker.hello` registration, lease grants,
//! event ingestion, and settlement.
//!
//! The worker protocol is separate from the client `/rpc` protocol: worker
//! frames are versioned [`WorkerFrame`] values, and worker auth tokens are a
//! different scope from client bearer tokens.

use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State as AxumState;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use favetto_core::worker::{
    LeaseGrant, WorkerAgentLaunch, WorkerFrame, WorkerHelloAck, WorkspaceSpec,
    WORKER_PROTOCOL_VERSION,
};

use crate::db;
use crate::state::State;

/// Handle a `/worker` WebSocket upgrade request.
pub async fn handle_worker_ws(
    ws: WebSocketUpgrade,
    AxumState(state): AxumState<Arc<State>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // Verify the worker token from the Authorization header.
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));

    let Some(token) = token else {
        return axum::response::Response::builder()
            .status(axum::http::StatusCode::UNAUTHORIZED)
            .body(axum::body::Body::from("missing worker token"))
            .unwrap_or_else(|_| axum::http::StatusCode::UNAUTHORIZED.into_response());
    };

    // Verify against enrolled worker tokens.
    let worker_name = match db::verify_worker_token(&state.db, token).await {
        Ok(Some(name)) => name,
        Ok(None) => {
            return axum::http::StatusCode::UNAUTHORIZED.into_response();
        }
        Err(e) => {
            error!(error = %e, "worker token verification failed");
            return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    ws.on_upgrade(move |socket| async move {
        if let Err(e) = serve_worker(socket, state, worker_name).await {
            debug!(error = %e, "worker connection closed");
        }
    })
}

/// Serve one worker connection for its lifetime.
async fn serve_worker(
    socket: WebSocket,
    state: Arc<State>,
    worker_name: String,
) -> anyhow::Result<()> {
    let (mut sender, mut receiver) = socket.split();

    // Wait for worker.hello.
    let hello = loop {
        match receiver.next().await {
            Some(Ok(Message::Binary(bytes))) => {
                let frame: WorkerFrame = rmp_serde::from_slice(&bytes)?;
                if let WorkerFrame::Hello(h) = frame {
                    break h;
                }
                warn!("expected worker.hello, got other frame");
            }
            Some(Ok(Message::Close(_))) => return Ok(()),
            Some(Ok(_)) => continue,
            Some(Err(e)) => return Err(e.into()),
            None => return Ok(()),
        }
    };

    // Check protocol version compatibility.
    if hello.protocol_version != WORKER_PROTOCOL_VERSION {
        warn!(
            version = hello.protocol_version,
            "rejecting worker with incompatible protocol version"
        );
        return Ok(());
    }

    // Register the worker.
    let worker_id = db::register_worker(
        &state.db,
        &worker_name,
        hello.protocol_version,
        hello.slots,
        &hello.labels,
        &hello.agents,
    )
    .await?;

    info!(%worker_id, name = %worker_name, slots = hello.slots, "worker connected");

    state
        .emit_event(
            favetto_core::model::EventKind::WorkerConnected,
            serde_json::json!({
                "worker_id": worker_id,
                "name": worker_name,
                "slots": hello.slots,
            }),
        )
        .await;

    // Send hello_ack with scheduler settings.
    let dist_settings = &state.config.distributed;
    let ack = WorkerFrame::HelloAck(WorkerHelloAck {
        worker_id,
        heartbeat_interval_ms: dist_settings.heartbeat_interval_ms,
        lease_ttl_ms: dist_settings.lease_ttl_ms,
        max_concurrent_leases: dist_settings.max_leases_per_worker,
        draining: false,
    });
    let ack_bytes = rmp_serde::to_vec_named(&ack)?;
    sender.send(Message::Binary(ack_bytes.into())).await?;

    // Channel for outgoing frames (lease grants, cancels, etc.).
    let (out_tx, mut out_rx) = mpsc::channel::<WorkerFrame>(256);

    // Spawn the frame sender task.
    let send_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            let bytes = match rmp_serde::to_vec_named(&frame) {
                Ok(b) => b,
                Err(e) => {
                    warn!(error = %e, "failed to encode worker frame");
                    continue;
                }
            };
            if sender.send(Message::Binary(bytes.into())).await.is_err() {
                break;
            }
        }
    });

    // Spawn the lease dispatch task: periodically try to lease pending tasks
    // to this worker.
    let dispatch_state = state.clone();
    let dispatch_tx = out_tx.clone();
    let dispatch_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(500));
        loop {
            interval.tick().await;
            if let Err(e) = try_dispatch_leases(&dispatch_state, worker_id, &dispatch_tx).await {
                debug!(error = %e, "lease dispatch failed");
            }
        }
    });

    // Main loop: handle incoming worker frames.
    loop {
        match receiver.next().await {
            Some(Ok(Message::Binary(bytes))) => {
                let frame: WorkerFrame = match rmp_serde::from_slice(&bytes) {
                    Ok(f) => f,
                    Err(e) => {
                        warn!(error = %e, "failed to decode worker frame");
                        continue;
                    }
                };
                if let Err(e) = handle_worker_frame(&state, worker_id, frame, &out_tx).await {
                    warn!(error = %e, "error handling worker frame");
                }
            }
            Some(Ok(Message::Close(_))) => break,
            Some(Ok(_)) => continue,
            Some(Err(e)) => {
                debug!(error = %e, "worker socket error");
                break;
            }
            None => break,
        }
    }

    dispatch_task.abort();
    send_task.abort();

    // Mark worker as lost on disconnect.
    db::mark_worker_lost(&state.db, worker_id).await?;
    info!(%worker_id, "worker disconnected");

    state
        .emit_event(
            favetto_core::model::EventKind::WorkerLost,
            serde_json::json!({ "worker_id": worker_id, "name": worker_name }),
        )
        .await;

    Ok(())
}

/// Try to lease pending tasks to a specific worker.
///
/// Called periodically and after capacity updates. For each pending task that
/// is compatible with the worker, atomically claims it and sends a lease grant.
async fn try_dispatch_leases(
    state: &Arc<State>,
    worker_id: Uuid,
    out_tx: &mpsc::Sender<WorkerFrame>,
) -> anyhow::Result<()> {
    // Check the worker has free capacity.
    let Some(worker) = db::get_worker(&state.db, worker_id).await? else {
        return Ok(());
    };
    if worker.status != "connected" || worker.draining || worker.free_slots == 0 {
        return Ok(());
    }

    let ttl = time::Duration::milliseconds(state.config.distributed.lease_ttl_ms as i64);

    // Try to lease up to the worker's free slots.
    for _ in 0..worker.free_slots {
        let Some(leased) = db::lease_next_task(&state.db, worker_id, ttl, None).await? else {
            break;
        };

        info!(
            lease_id = %leased.lease_id,
            task_id = %leased.task.id,
            task_name = %leased.task.name,
            "leasing task to worker"
        );

        state
            .emit_event(
                favetto_core::model::EventKind::TaskLeased,
                serde_json::json!({
                    "lease_id": leased.lease_id,
                    "worker_id": worker_id,
                    "task_id": leased.task.id,
                    "run_id": leased.run.id,
                    "task_name": leased.task.name,
                }),
            )
            .await;

        // Build the lease grant. The prompt and workspace spec need to be
        // resolved from the catalog — for now we send a minimal grant and
        // the full resolution happens in Phase 2.
        let grant = build_lease_grant(state, &leased).await?;
        if out_tx
            .send(WorkerFrame::LeaseGrant(Box::new(grant)))
            .await
            .is_err()
        {
            // Worker disconnected; the reaper will handle the expired lease.
            break;
        }
    }
    Ok(())
}

/// Build a lease grant from a leased task.
///
/// Resolves the catalog definition, renders the prompt, and computes the
/// workspace spec. The lease is self-contained so the worker never needs
/// catalog or database access.
async fn build_lease_grant(
    state: &Arc<State>,
    leased: &db::LeasedTask,
) -> anyhow::Result<LeaseGrant> {
    let task = &leased.task;

    // Look up the catalog definition.
    let def = {
        let catalog = state.catalog.read();
        catalog.iter().find(|d| d.name == task.name).cloned()
    };

    let (prompt, agent_name, agent_config, permission_policy) = match &def {
        Some(def) => {
            // Render the prompt with the task's input variables.
            let prompt = crate::template::render(&def.prompt, &task.input);

            // Resolve the agent.
            let agent_name = task
                .agent
                .clone()
                .or_else(|| def.agent.clone())
                .or_else(|| state.config.agent.default.clone())
                .unwrap_or_default();

            // Resolve the agent launch config.
            let agent_config = state
                .config
                .agents
                .get(&agent_name)
                .map(|ac| WorkerAgentLaunch {
                    command: ac.command.clone(),
                    args: ac.args.clone(),
                    env_names: ac.env.keys().cloned().collect(),
                    env_overrides: std::collections::BTreeMap::new(),
                    cwd: ac.cwd.as_ref().map(|p| p.display().to_string()),
                })
                .unwrap_or_else(|| WorkerAgentLaunch {
                    command: agent_name.clone(),
                    args: vec![],
                    env_names: vec![],
                    env_overrides: std::collections::BTreeMap::new(),
                    cwd: None,
                });

            let permission_policy = def
                .permission
                .map(|p| format!("{p:?}").to_lowercase())
                .unwrap_or_else(|| "deny".to_string());

            (prompt, agent_name, agent_config, permission_policy)
        }
        None => (
            String::new(),
            task.agent.clone().unwrap_or_default(),
            WorkerAgentLaunch {
                command: String::new(),
                args: vec![],
                env_names: vec![],
                env_overrides: std::collections::BTreeMap::new(),
                cwd: None,
            },
            "deny".to_string(),
        ),
    };

    // Build the workspace spec. For v1, use a branch name scoped by task+attempt.
    // The full git remote resolution happens on the worker side.
    let branch = format!("favetto/{}-{}-{}", task.name, task.id, task.attempt);
    let workspace = WorkspaceSpec::Git {
        remote: String::new(),
        commit: "HEAD".to_string(),
        reference: None,
        submodules: false,
        branch,
    };

    Ok(LeaseGrant {
        lease_id: leased.lease_id,
        run_id: leased.run.id,
        task_id: task.id,
        attempt: task.attempt,
        task_name: task.name.clone(),
        agent: agent_name,
        agent_config,
        prompt,
        input: task.input.clone(),
        prev_output: None,
        permission_policy,
        timeout_at: None,
        workspace,
        env: std::collections::BTreeMap::new(),
        artifact_upload: None,
        event_seq_start: 0,
        lease_expires_at: leased.lease_expires_at.unix_timestamp_millis(),
    })
}

/// Handle one incoming worker frame.
async fn handle_worker_frame(
    state: &Arc<State>,
    worker_id: Uuid,
    frame: WorkerFrame,
    out_tx: &mpsc::Sender<WorkerFrame>,
) -> anyhow::Result<()> {
    match frame {
        WorkerFrame::Capacity(cap) => {
            db::update_worker_capacity(&state.db, worker_id, cap.free_slots).await?;
        }
        WorkerFrame::LeaseHeartbeat(hb) => {
            db::heartbeat_worker(&state.db, worker_id).await?;
            let ttl = time::Duration::milliseconds(state.config.distributed.lease_ttl_ms as i64);
            let renewed = db::renew_lease(&state.db, hb.lease_id, worker_id, ttl).await?;
            if !renewed {
                // Lease was lost; inform the worker.
                let _ = out_tx
                    .send(WorkerFrame::LeaseLost(favetto_core::worker::LeaseLost {
                        lease_id: hb.lease_id,
                    }))
                    .await;
            }
        }
        WorkerFrame::LeaseAccept(accept) => {
            debug!(lease_id = %accept.lease_id, "worker accepted lease");
        }
        WorkerFrame::LeaseReject(reject) => {
            warn!(
                lease_id = %reject.lease_id,
                reason = %reject.reason,
                "worker rejected lease"
            );
            // Return the slot and requeue the task.
            // The reaper will handle requeuing on expiry; for an explicit
            // reject we can requeue immediately.
        }
        WorkerFrame::RunEvents(batch) => {
            debug!(
                lease_id = %batch.lease_id,
                run_id = %batch.run_id,
                count = batch.events.len(),
                "received event batch"
            );
            // Persist each event through the durable event log. Events carry
            // monotonic per-run sequence numbers; duplicates are ignored by
            // the (session_id, seq) primary key on agent_events.
            for event in &batch.events {
                let persisted = favetto_core::model::Event {
                    id: 0,
                    kind: favetto_core::model::EventKind::from_name(&event.kind)
                        .unwrap_or(favetto_core::model::EventKind::Unknown),
                    payload: event.payload.clone(),
                    created_at: favetto_core::Timestamp::now(),
                };
                if let Err(e) = db::insert_event(&state.db, &persisted).await {
                    warn!(error = %e, seq = event.seq, "failed to persist worker event");
                }
            }
        }
        WorkerFrame::RunComplete(complete) => {
            info!(
                lease_id = %complete.lease_id,
                run_id = %complete.run_id,
                "run completed"
            );
            let settled = db::settle_lease(
                &state.db,
                complete.lease_id,
                worker_id,
                complete.run_id,
                &complete.output,
                complete.session_id.as_deref(),
                complete.session_title.as_deref(),
                complete.exit_code,
                complete.usage.as_ref(),
            )
            .await?;
            if !settled {
                warn!(lease_id = %complete.lease_id, "settlement rejected: lease lost");
                let _ = out_tx
                    .send(WorkerFrame::LeaseLost(favetto_core::worker::LeaseLost {
                        lease_id: complete.lease_id,
                    }))
                    .await;
            }
            // Record artifacts.
            for manifest in &complete.artifacts {
                if let Ok(run_row) = sqlx::query("SELECT task_id FROM task_runs WHERE id = ?")
                    .bind(complete.run_id.to_string())
                    .fetch_one(&state.db)
                    .await
                {
                    use sqlx::Row;
                    if let Ok(task_id_str) = run_row.try_get::<String, _>("task_id") {
                        if let Ok(task_id) = Uuid::parse_str(&task_id_str) {
                            let _ =
                                db::insert_artifact(&state.db, task_id, complete.run_id, manifest)
                                    .await;
                        }
                    }
                }
            }
        }
        WorkerFrame::RunFailed(failed) => {
            info!(
                lease_id = %failed.lease_id,
                run_id = %failed.run_id,
                "run failed"
            );
            let settled = db::fail_lease(
                &state.db,
                failed.lease_id,
                worker_id,
                failed.run_id,
                &failed.failure,
                failed.output.as_ref(),
                failed.session_id.as_deref(),
                failed.exit_code,
                failed.usage.as_ref(),
            )
            .await?;
            if !settled {
                warn!(lease_id = %failed.lease_id, "failure settlement rejected: lease lost");
            }
        }
        WorkerFrame::PermissionResponse(resp) => {
            debug!(
                lease_id = %resp.lease_id,
                request_id = %resp.request_id,
                "permission response"
            );
            // Relay to the client — phase 4 feature.
        }
        // Daemon → worker frames should not arrive here.
        _ => {
            warn!("unexpected daemon→worker frame from worker");
        }
    }
    Ok(())
}
