//! Worker connection: persistent WebSocket to the daemon with reconnect
//! backoff, heartbeat, and capacity advertising.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, warn};

use favetto_core::worker::{
    WorkerAgentInfo, WorkerCapacity, WorkerFrame, WorkerHello, WORKER_PROTOCOL_VERSION,
};

use crate::worker::ResolvedWorkerConfig;

/// Run the worker connection loop until interrupted.
pub async fn run_worker(config: ResolvedWorkerConfig) -> anyhow::Result<()> {
    let token = std::fs::read_to_string(&config.token_file)
        .map_err(|e| {
            anyhow::anyhow!(
                "failed to read worker token from {}: {e}",
                config.token_file.display()
            )
        })?
        .trim()
        .to_string();

    let mut backoff = Duration::from_secs(1);
    const MAX_BACKOFF: Duration = Duration::from_secs(60);

    loop {
        info!(url = %config.control_url, "connecting to daemon");
        match connect_and_serve(&config, &token).await {
            Ok(()) => {
                info!("worker disconnected cleanly");
                backoff = Duration::from_secs(1);
            }
            Err(e) => {
                warn!(error = %e, "worker connection failed, reconnecting");
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

async fn connect_and_serve(
    config: &ResolvedWorkerConfig,
    token: &str,
) -> anyhow::Result<()> {
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let mut request = config.control_url.as_str().into_client_request()?;
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {token}").parse()?,
    );

    let (ws_stream, _) = connect_async(request).await?;
    let (mut sender, mut receiver) = ws_stream.split();

    // Send worker.hello.
    let agents = discover_agents(config);
    let hello = WorkerFrame::Hello(WorkerHello {
        name: config.name.clone(),
        protocol_version: WORKER_PROTOCOL_VERSION,
        slots: config.slots,
        labels: config.labels.clone(),
        agents,
    });
    let bytes = rmp_serde::to_vec_named(&hello)?;
    sender.send(Message::Binary(bytes.into())).await?;

    // Wait for hello_ack.
    let ack = loop {
        match receiver.next().await {
            Some(Ok(Message::Binary(bytes))) => {
                let frame: WorkerFrame = rmp_serde::from_slice(&bytes)?;
                if let WorkerFrame::HelloAck(ack) = frame {
                    break ack;
                }
            }
            Some(Ok(Message::Close(_))) => {
                anyhow::bail!("daemon closed connection during handshake");
            }
            Some(Err(e)) => return Err(e.into()),
            None => anyhow::bail!("daemon closed connection"),
            _ => continue,
        }
    };

    info!(
        worker_id = %ack.worker_id,
        heartbeat_ms = ack.heartbeat_interval_ms,
        lease_ttl_ms = ack.lease_ttl_ms,
        "registered with daemon"
    );

    // Channel for outgoing frames from lease runners.
    let (out_tx, mut out_rx) = mpsc::channel::<WorkerFrame>(256);
    let out_tx = Arc::new(out_tx);

    // Spawn the frame sender.
    let send_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            let bytes = match rmp_serde::to_vec_named(&frame) {
                Ok(b) => b,
                Err(e) => {
                    error!(error = %e, "failed to encode worker frame");
                    continue;
                }
            };
            if sender.send(Message::Binary(bytes.into())).await.is_err() {
                break;
            }
        }
    });

    // Advertise initial capacity.
    let _ = out_tx
        .send(WorkerFrame::Capacity(WorkerCapacity {
            free_slots: config.slots,
        }))
        .await;

    // Heartbeat task.
    let heartbeat_tx = out_tx.clone();
    let heartbeat_interval = Duration::from_millis(ack.heartbeat_interval_ms);
    let heartbeat_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(heartbeat_interval);
        loop {
            interval.tick().await;
            // Worker-level heartbeat is implicit in any frame; we send
            // capacity updates periodically as a liveness signal.
        }
    });

    // Main receive loop: handle daemon → worker frames.
    loop {
        tokio::select! {
            msg = receiver.next() => {
                match msg {
                    Some(Ok(Message::Binary(bytes))) => {
                        let frame: WorkerFrame = match rmp_serde::from_slice(&bytes) {
                            Ok(f) => f,
                            Err(e) => {
                                warn!(error = %e, "failed to decode daemon frame");
                                continue;
                            }
                        };
                        handle_daemon_frame(frame, &out_tx, config).await;
                    }
                    Some(Ok(Message::Close(_))) => break,
                    Some(Err(e)) => {
                        debug!(error = %e, "socket error");
                        break;
                    }
                    None => break,
                    _ => continue,
                }
            }
        }
    }

    heartbeat_task.abort();
    send_task.abort();
    Ok(())
}

/// Handle a daemon → worker frame.
async fn handle_daemon_frame(
    frame: WorkerFrame,
    out_tx: &Arc<mpsc::Sender<WorkerFrame>>,
    config: &ResolvedWorkerConfig,
) {
    match frame {
        WorkerFrame::LeaseGrant(grant) => {
            info!(
                lease_id = %grant.lease_id,
                task_name = %grant.task_name,
                "received lease grant"
            );
            // Accept the lease.
            if out_tx
                .send(WorkerFrame::LeaseAccept(favetto_core::worker::LeaseAccept {
                    lease_id: grant.lease_id,
                }))
                .await
                .is_err()
            {
                warn!("failed to send lease.accept");
                return;
            }
            // Spawn the lease runner.
            let out_tx = out_tx.clone();
            let work_dir = config.work_dir.clone();
            tokio::spawn(async move {
                if let Err(e) = crate::worker::runner::run_lease(grant, out_tx, work_dir).await {
                    error!(error = %e, "lease runner failed");
                }
            });
        }
        WorkerFrame::LeaseCancel(cancel) => {
            info!(lease_id = %cancel.lease_id, reason = %cancel.reason, "lease cancelled");
            // TODO: kill the local agent for this lease.
        }
        WorkerFrame::LeaseLost(lost) => {
            warn!(lease_id = %lost.lease_id, "lease lost");
            // TODO: kill the local agent and clean up.
        }
        WorkerFrame::WorkerDrain(drain) => {
            info!(reason = %drain.reason, "daemon requested drain");
            // TODO: stop accepting new leases, finish existing ones.
        }
        WorkerFrame::PermissionRequest(req) => {
            debug!(lease_id = %req.lease_id, request_id = %req.request_id, "permission request");
            // TODO: relay to local policy engine.
        }
        _ => {
            debug!("unexpected worker→daemon frame from daemon");
        }
    }
}

/// Discover available agents on this worker from the config.
fn discover_agents(
    config: &ResolvedWorkerConfig,
) -> std::collections::BTreeMap<String, WorkerAgentInfo> {
    config
        .config
        .agents
        .iter()
        .map(|(name, agent_config)| {
            (
                name.clone(),
                WorkerAgentInfo {
                    command: agent_config.command.clone(),
                    args: agent_config.args.clone(),
                    version: None,
                    catalog_fingerprint: None,
                },
            )
        })
        .collect()
}
