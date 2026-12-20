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
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use favetto_core::worker::{
    WorkerFrame, WorkerHello, WorkerHelloAck, WORKER_PROTOCOL_VERSION,
};

use crate::db;
use crate::distributed::scheduler::DistributedScheduler;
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
                if let Err(e) = handle_worker_frame(&state, worker_id, frame, &mut sender).await {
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

/// Handle one incoming worker frame.
async fn handle_worker_frame(
    state: &Arc<State>,
    worker_id: Uuid,
    frame: WorkerFrame,
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) -> anyhow::Result<()> {
    match frame {
        WorkerFrame::Capacity(cap) => {
            db::update_worker_capacity(&state.db, worker_id, cap.free_slots).await?;
        }
        WorkerFrame::LeaseHeartbeat(hb) => {
            db::heartbeat_worker(&state.db, worker_id).await?;
            let ttl = time::Duration::milliseconds(
                state.config.distributed.lease_ttl_ms as i64,
            );
            let renewed =
                db::renew_lease(&state.db, hb.lease_id, worker_id, ttl).await?;
            if !renewed {
                // Lease was lost; inform the worker.
                let lost = WorkerFrame::LeaseLost(favetto_core::worker::LeaseLost {
                    lease_id: hb.lease_id,
                });
                let bytes = rmp_serde::to_vec_named(&lost)?;
                sender.send(Message::Binary(bytes.into())).await?;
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
            // Persist events for this run. Dedupe by (run_id, seq).
            debug!(
                lease_id = %batch.lease_id,
                run_id = %batch.run_id,
                count = batch.events.len(),
                "received event batch"
            );
            // Event persistence is handled through the existing agent-event
            // paths; for now we log and acknowledge.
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
                let lost = WorkerFrame::LeaseLost(favetto_core::worker::LeaseLost {
                    lease_id: complete.lease_id,
                });
                let bytes = rmp_serde::to_vec_named(&lost)?;
                sender.send(Message::Binary(bytes.into())).await?;
            }
            // Record artifacts.
            for manifest in &complete.artifacts {
                if let Ok(run_row) =
                    sqlx::query("SELECT task_id FROM task_runs WHERE id = ?")
                        .bind(complete.run_id.to_string())
                        .fetch_one(&state.db)
                        .await
                {
                    use sqlx::Row;
                    if let Ok(task_id_str) = run_row.try_get::<String, _>("task_id") {
                        if let Ok(task_id) = Uuid::parse_str(&task_id_str) {
                            let _ = db::insert_artifact(
                                &state.db,
                                task_id,
                                complete.run_id,
                                manifest,
                            )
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
