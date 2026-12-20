//! Worker connection: persistent WebSocket to the daemon with reconnect
//! backoff, heartbeat, and capacity advertising.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, Mutex};
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use favetto_core::worker::{
    LeaseHeartbeat, WorkerAgentInfo, WorkerCapacity, WorkerFrame, WorkerHello,
    WORKER_PROTOCOL_VERSION,
};

use crate::worker::ResolvedWorkerConfig;

/// Tracks active leases for heartbeat and capacity reporting.
struct LeaseTracker {
    active: Mutex<HashSet<Uuid>>,
    total_slots: u32,
    message_seq: Mutex<u64>,
    draining: Mutex<bool>,
}

impl LeaseTracker {
    fn new(total_slots: u32) -> Self {
        Self {
            active: Mutex::new(HashSet::new()),
            total_slots,
            message_seq: Mutex::new(0),
            draining: Mutex::new(false),
        }
    }

    async fn add(&self, lease_id: Uuid) -> u32 {
        let mut active = self.active.lock().await;
        active.insert(lease_id);
        self.total_slots.saturating_sub(active.len() as u32)
    }

    async fn remove(&self, lease_id: Uuid) -> u32 {
        let mut active = self.active.lock().await;
        active.remove(&lease_id);
        self.total_slots.saturating_sub(active.len() as u32)
    }

    async fn active_ids(&self) -> Vec<Uuid> {
        self.active.lock().await.iter().copied().collect()
    }

    async fn next_seq(&self) -> u64 {
        let mut seq = self.message_seq.lock().await;
        *seq += 1;
        *seq
    }

    async fn set_draining(&self, draining: bool) {
        *self.draining.lock().await = draining;
    }

    async fn is_draining(&self) -> bool {
        *self.draining.lock().await
    }

    async fn active_count(&self) -> usize {
        self.active.lock().await.len()
    }
}

/// Run the worker connection loop until interrupted.
pub async fn run_worker(config: ResolvedWorkerConfig) -> anyhow::Result<()> {
    let token = std::fs::read_to_string(&config.token_file).map_err(|e| {
        anyhow::anyhow!(
            "failed to read worker token from {}: {e}",
            config.token_file.display()
        )
    })?;
    let token = token.trim().to_string();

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

async fn connect_and_serve(config: &ResolvedWorkerConfig, token: &str) -> anyhow::Result<()> {
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let mut request = config.control_url.as_str().into_client_request()?;
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse()?);

    let (ws_stream, _) = connect_async(request).await?;
    let (mut sender, mut receiver) = ws_stream.split();

    // Send worker.hello.
    let agents = discover_agents(config);
    let hello = WorkerFrame::Hello(Box::new(WorkerHello {
        name: config.name.clone(),
        protocol_version: WORKER_PROTOCOL_VERSION,
        slots: config.slots,
        labels: config.labels.clone(),
        agents,
    }));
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

    let tracker = Arc::new(LeaseTracker::new(config.slots));
    let registry: crate::worker::runner::ProcessRegistry =
        Arc::new(Mutex::new(std::collections::HashMap::new()));

    // Channel for outgoing frames from lease runners.
    let (out_tx, mut out_rx) = mpsc::channel::<WorkerFrame>(256);
    let out_tx = Arc::new(out_tx);

    // Spawn the frame sender.
    let send_task = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            // Track lease lifecycle for capacity reporting.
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

    // Heartbeat task: send lease.heartbeat for each active lease.
    let heartbeat_tx = out_tx.clone();
    let heartbeat_tracker = tracker.clone();
    let heartbeat_interval = Duration::from_millis(ack.heartbeat_interval_ms);
    let heartbeat_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(heartbeat_interval);
        loop {
            interval.tick().await;
            for lease_id in heartbeat_tracker.active_ids().await {
                let seq = heartbeat_tracker.next_seq().await;
                let _ = heartbeat_tx
                    .send(WorkerFrame::LeaseHeartbeat(LeaseHeartbeat {
                        lease_id,
                        message_seq: seq,
                    }))
                    .await;
            }
        }
    });

    // Main receive loop: handle daemon → worker frames.
    loop {
        match receiver.next().await {
            Some(Ok(Message::Binary(bytes))) => {
                let frame: WorkerFrame = match rmp_serde::from_slice(&bytes) {
                    Ok(f) => f,
                    Err(e) => {
                        warn!(error = %e, "failed to decode daemon frame");
                        continue;
                    }
                };
                handle_daemon_frame(frame, &out_tx, config, &tracker, &registry).await;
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

    heartbeat_task.abort();
    send_task.abort();
    Ok(())
}

/// Handle a daemon → worker frame.
async fn handle_daemon_frame(
    frame: WorkerFrame,
    out_tx: &Arc<mpsc::Sender<WorkerFrame>>,
    config: &ResolvedWorkerConfig,
    tracker: &Arc<LeaseTracker>,
    registry: &crate::worker::runner::ProcessRegistry,
) {
    match frame {
        WorkerFrame::LeaseGrant(grant) => {
            // Reject new leases when draining.
            if tracker.is_draining().await {
                info!(lease_id = %grant.lease_id, "rejecting lease: worker is draining");
                let _ = out_tx
                    .send(WorkerFrame::LeaseReject(
                        favetto_core::worker::LeaseReject {
                            lease_id: grant.lease_id,
                            reason: "worker is draining".to_string(),
                        },
                    ))
                    .await;
                return;
            }

            info!(
                lease_id = %grant.lease_id,
                task_name = %grant.task_name,
                "received lease grant"
            );

            let lease_id = grant.lease_id;

            // Accept the lease.
            if out_tx
                .send(WorkerFrame::LeaseAccept(
                    favetto_core::worker::LeaseAccept { lease_id },
                ))
                .await
                .is_err()
            {
                warn!("failed to send lease.accept");
                return;
            }

            // Track the active lease and advertise updated capacity.
            let free = tracker.add(lease_id).await;
            let _ = out_tx
                .send(WorkerFrame::Capacity(WorkerCapacity { free_slots: free }))
                .await;

            // Spawn the lease runner.
            let out_tx = out_tx.clone();
            let tracker = tracker.clone();
            let registry = registry.clone();
            let work_dir = config.work_dir.clone();
            let cache_dir = config.cache_dir.clone();
            tokio::spawn(async move {
                let result = crate::worker::runner::run_lease(
                    *grant,
                    out_tx.clone(),
                    work_dir,
                    cache_dir,
                    registry,
                )
                .await;
                // Lease finished — remove from tracker and advertise capacity.
                let free = tracker.remove(lease_id).await;
                let _ = out_tx
                    .send(WorkerFrame::Capacity(WorkerCapacity { free_slots: free }))
                    .await;
                if let Err(e) = result {
                    error!(error = %e, "lease runner failed");
                }
            });
        }
        WorkerFrame::LeaseCancel(cancel) => {
            info!(lease_id = %cancel.lease_id, reason = %cancel.reason, "lease cancelled");
            crate::worker::runner::cancel_lease(registry, cancel.lease_id).await;
            let free = tracker.remove(cancel.lease_id).await;
            let _ = out_tx
                .send(WorkerFrame::Capacity(WorkerCapacity { free_slots: free }))
                .await;
        }
        WorkerFrame::LeaseLost(lost) => {
            warn!(lease_id = %lost.lease_id, "lease lost");
            crate::worker::runner::cancel_lease(registry, lost.lease_id).await;
            let free = tracker.remove(lost.lease_id).await;
            let _ = out_tx
                .send(WorkerFrame::Capacity(WorkerCapacity { free_slots: free }))
                .await;
        }
        WorkerFrame::WorkerDrain(drain) => {
            info!(
                reason = %drain.reason,
                deadline_at = drain.deadline_at,
                active = tracker.active_count().await,
                "daemon requested drain"
            );
            tracker.set_draining(true).await;
            // Advertise zero free slots so the daemon stops sending grants.
            let _ = out_tx
                .send(WorkerFrame::Capacity(WorkerCapacity { free_slots: 0 }))
                .await;
            // Existing leases continue; when they finish the tracker empties.
            // The daemon will mark us lost when we disconnect after drain.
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
