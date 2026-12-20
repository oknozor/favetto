//! Distributed execution integration tests.
//!
//! These tests exercise the lease lifecycle end-to-end at the database and
//! protocol level: worker registration, task leasing, heartbeat renewal,
//! settlement fencing, expiry/reap, and artifact recording.

use std::collections::BTreeMap;
use std::time::Duration as StdDuration;

use favetto_core::model::{Failure, FailureKind, TaskStatus};
use favetto_core::worker::{
    ArtifactManifest, WorkerAgentInfo, WorkerFrame, WORKER_PROTOCOL_VERSION,
};
use favetto_core::Timestamp;
use sqlx::SqlitePool;
use time::Duration as TimeDuration;
use uuid::Uuid;

// Import the daemon's db module through the library.
use favetto::db;

async fn scratch_pool(tag: &str) -> (std::path::PathBuf, SqlitePool) {
    let dir = std::env::temp_dir().join(format!(
        "favetto-dist-{tag}-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = db::open(&dir.join("test.db")).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (dir, pool)
}

fn make_pending_task(name: &str) -> favetto_core::model::Task {
    favetto_core::model::Task {
        id: Uuid::new_v4(),
        name: name.to_string(),
        status: TaskStatus::Pending,
        attempt: 0,
        input: serde_json::json!({}),
        output: None,
        dedupe_key: None,
        created_at: Timestamp::now(),
        started_at: None,
        finished_at: None,
        error: None,
        failure: None,
        session_id: None,
        session_title: None,
        parent_id: None,
        root_id: None,
        interactive: false,
        agent: None,
        provider: None,
        model: None,
        latest_usage: None,
    }
}

#[tokio::test]
async fn full_lease_lifecycle() {
    let (dir, pool) = scratch_pool("lifecycle").await;

    // 1. Enroll a worker token.
    let token = db::enroll_worker_token(&pool, "worker-01").await.unwrap();
    let name = db::verify_worker_token(&pool, &token).await.unwrap();
    assert_eq!(name.as_deref(), Some("worker-01"));

    // 2. Register the worker.
    let labels = BTreeMap::from([("region".to_string(), "us-east".to_string())]);
    let agents = BTreeMap::from([(
        "opencode".to_string(),
        WorkerAgentInfo {
            command: "opencode".to_string(),
            args: vec!["acp".to_string()],
            version: Some("1.0.0".to_string()),
            catalog_fingerprint: None,
        },
    )]);
    let worker_id = db::register_worker(
        &pool,
        "worker-01",
        WORKER_PROTOCOL_VERSION,
        10,
        &labels,
        &agents,
    )
    .await
    .unwrap();

    let worker = db::get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.status, "connected");
    assert_eq!(worker.free_slots, 10);

    // 3. Insert two pending tasks.
    let task1 = make_pending_task("build");
    let task2 = make_pending_task("test");
    db::insert_task(&pool, &task1).await.unwrap();
    db::insert_task(&pool, &task2).await.unwrap();

    // 4. Lease the first task.
    let ttl = TimeDuration::seconds(30);
    let leased1 = db::lease_next_task(&pool, worker_id, ttl, None)
        .await
        .unwrap()
        .expect("should lease task1");
    assert_eq!(leased1.task.id, task1.id);
    assert_eq!(leased1.task.status, TaskStatus::Running);

    // Worker free slots decremented.
    let worker = db::get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.free_slots, 9);

    // 5. Lease the second task.
    let leased2 = db::lease_next_task(&pool, worker_id, ttl, None)
        .await
        .unwrap()
        .expect("should lease task2");
    assert_eq!(leased2.task.id, task2.id);

    // No more pending tasks.
    assert!(db::lease_next_task(&pool, worker_id, ttl, None)
        .await
        .unwrap()
        .is_none());

    // 6. Renew lease 1.
    let renewed = db::renew_lease(&pool, leased1.lease_id, worker_id, ttl)
        .await
        .unwrap();
    assert!(renewed);

    // 7. Settle lease 1 successfully.
    let output = serde_json::json!({"result": "build ok"});
    let settled = db::settle_lease(
        &pool,
        leased1.lease_id,
        worker_id,
        leased1.run.id,
        &output,
        Some("session-1"),
        Some("Build Session"),
        Some(0),
        None,
    )
    .await
    .unwrap();
    assert!(settled);

    let task1_after = db::get_task(&pool, task1.id).await.unwrap().unwrap();
    assert_eq!(task1_after.status, TaskStatus::Succeeded);

    // 8. Fail lease 2.
    let failure = Failure::new(FailureKind::Agent, "tests failed");
    let settled = db::fail_lease(
        &pool,
        leased2.lease_id,
        worker_id,
        leased2.run.id,
        &failure,
        None,
        None,
        Some(1),
        None,
    )
    .await
    .unwrap();
    assert!(settled);

    let task2_after = db::get_task(&pool, task2.id).await.unwrap().unwrap();
    assert_eq!(task2_after.status, TaskStatus::Failed);

    // 9. Worker slots fully returned.
    let worker = db::get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.free_slots, 10);

    // 10. Late settlement is rejected (fencing).
    let stale = db::settle_lease(
        &pool,
        leased1.lease_id,
        worker_id,
        leased1.run.id,
        &output,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(!stale, "stale settlement must be rejected");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn lease_expiry_requeues_task() {
    let (dir, pool) = scratch_pool("expiry").await;

    let labels = BTreeMap::new();
    let agents = BTreeMap::new();
    let worker_id = db::register_worker(&pool, "worker-01", 1, 10, &labels, &agents)
        .await
        .unwrap();

    let task = make_pending_task("build");
    db::insert_task(&pool, &task).await.unwrap();

    // Lease with a 1ms TTL.
    let ttl = TimeDuration::milliseconds(1);
    let leased = db::lease_next_task(&pool, worker_id, ttl, None)
        .await
        .unwrap()
        .expect("should lease");

    // Wait for expiry.
    tokio::time::sleep(StdDuration::from_millis(20)).await;

    // Find and reap expired leases.
    let expired = db::find_expired_leases(&pool).await.unwrap();
    assert_eq!(expired.len(), 1);

    let reaped = db::reap_lease(&pool, leased.lease_id, worker_id, leased.run.id, task.id)
        .await
        .unwrap();
    assert!(reaped);

    // Task is back to pending.
    let task_after = db::get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(task_after.status, TaskStatus::Pending);

    // The task can be leased again.
    let leased2 = db::lease_next_task(&pool, worker_id, TimeDuration::seconds(30), None)
        .await
        .unwrap();
    assert!(leased2.is_some());
    assert_eq!(leased2.unwrap().task.id, task.id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_leases_are_fenced() {
    let (dir, pool) = scratch_pool("fencing").await;

    let labels = BTreeMap::new();
    let agents = BTreeMap::new();
    let worker_a = db::register_worker(&pool, "worker-a", 1, 10, &labels, &agents)
        .await
        .unwrap();
    let worker_b = db::register_worker(&pool, "worker-b", 1, 10, &labels, &agents)
        .await
        .unwrap();

    let task = make_pending_task("build");
    db::insert_task(&pool, &task).await.unwrap();

    let ttl = TimeDuration::seconds(30);

    // Worker A leases the task.
    let leased = db::lease_next_task(&pool, worker_a, ttl, None)
        .await
        .unwrap()
        .expect("worker A should lease");

    // Worker B cannot lease the same task (it's already running).
    assert!(db::lease_next_task(&pool, worker_b, ttl, None)
        .await
        .unwrap()
        .is_none());

    // Worker B cannot settle worker A's lease.
    let settled = db::settle_lease(
        &pool,
        leased.lease_id,
        worker_b,
        leased.run.id,
        &serde_json::json!({}),
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(!settled, "wrong worker cannot settle");

    // Worker B cannot renew worker A's lease.
    let renewed = db::renew_lease(&pool, leased.lease_id, worker_b, ttl)
        .await
        .unwrap();
    assert!(!renewed, "wrong worker cannot renew");

    // Worker A can settle.
    let settled = db::settle_lease(
        &pool,
        leased.lease_id,
        worker_a,
        leased.run.id,
        &serde_json::json!({"ok": true}),
        None,
        None,
        Some(0),
        None,
    )
    .await
    .unwrap();
    assert!(settled);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn worker_frame_protocol_round_trips() {
    // Test that all worker frame types round-trip through MessagePack.
    let frames = vec![
        WorkerFrame::Capacity(favetto_core::worker::WorkerCapacity { free_slots: 5 }),
        WorkerFrame::LeaseAccept(favetto_core::worker::LeaseAccept {
            lease_id: Uuid::new_v4(),
        }),
        WorkerFrame::LeaseReject(favetto_core::worker::LeaseReject {
            lease_id: Uuid::new_v4(),
            reason: "no capacity".to_string(),
        }),
        WorkerFrame::LeaseHeartbeat(favetto_core::worker::LeaseHeartbeat {
            lease_id: Uuid::new_v4(),
            message_seq: 42,
        }),
        WorkerFrame::LeaseLost(favetto_core::worker::LeaseLost {
            lease_id: Uuid::new_v4(),
        }),
        WorkerFrame::LeaseCancel(favetto_core::worker::LeaseCancel {
            lease_id: Uuid::new_v4(),
            reason: "user cancelled".to_string(),
        }),
        WorkerFrame::WorkerDrain(favetto_core::worker::WorkerDrain {
            deadline_at: 1_700_000_000_000,
            reason: "shutdown".to_string(),
        }),
    ];

    for frame in frames {
        let bytes = rmp_serde::to_vec_named(&frame).expect("encode");
        let decoded: WorkerFrame = rmp_serde::from_slice(&bytes).expect("decode");
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            serde_json::to_value(&decoded).unwrap()
        );
    }
}

#[tokio::test]
async fn artifact_recording() {
    let (dir, pool) = scratch_pool("artifacts").await;

    let task_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();

    let manifests = vec![
        ArtifactManifest {
            kind: "bundle".to_string(),
            path_or_ref: "artifacts/run.bundle".to_string(),
            sha256: Some("abc123".to_string()),
            size_bytes: Some(2048),
        },
        ArtifactManifest {
            kind: "patch".to_string(),
            path_or_ref: "artifacts/change.patch".to_string(),
            sha256: Some("def456".to_string()),
            size_bytes: Some(512),
        },
    ];

    for m in &manifests {
        db::insert_artifact(&pool, task_id, run_id, m)
            .await
            .unwrap();
    }

    let artifacts = db::list_artifacts_for_task(&pool, task_id).await.unwrap();
    assert_eq!(artifacts.len(), 2);
    assert!(artifacts.iter().any(|a| a.kind == "bundle"));
    assert!(artifacts.iter().any(|a| a.kind == "patch"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn worker_drain_and_list() {
    let (dir, pool) = scratch_pool("drain").await;

    let labels = BTreeMap::new();
    let agents = BTreeMap::new();
    let worker_id = db::register_worker(&pool, "worker-01", 1, 10, &labels, &agents)
        .await
        .unwrap();

    // List workers.
    let workers = db::list_workers(&pool).await.unwrap();
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0].name, "worker-01");

    // Set draining.
    db::set_worker_draining(&pool, worker_id, true)
        .await
        .unwrap();
    let worker = db::get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert!(worker.draining);
    assert_eq!(worker.status, "draining");

    // Clear draining.
    db::set_worker_draining(&pool, worker_id, false)
        .await
        .unwrap();
    let worker = db::get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert!(!worker.draining);
    assert_eq!(worker.status, "connected");

    // Mark lost.
    db::mark_worker_lost(&pool, worker_id).await.unwrap();
    let worker = db::get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.status, "lost");

    let _ = std::fs::remove_dir_all(&dir);
}
