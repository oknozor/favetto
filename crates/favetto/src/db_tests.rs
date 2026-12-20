use super::*;
use favetto_core::model::{Event, Failure, FailureKind, RunStatus, TaskRun};
use sqlx::Row;

#[tokio::test]
async fn event_replay_resumes_from_cursor() {
    let dir = std::env::temp_dir().join(format!("favetto-replay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();
    migrate(&pool).await.unwrap();

    for i in 0..5 {
        let ev = Event {
            id: 0,
            kind: EventKind::Unknown,
            payload: serde_json::json!({ "n": i }),
            created_at: Timestamp::now(),
        };
        let id = insert_event(&pool, &ev).await.unwrap();
        assert_eq!(id, i + 1);
    }

    // Replay after cursor 2 replays events 3, 4, 5 in ascending order.
    let replay = events_after(&pool, 2, 100).await.unwrap();
    assert_eq!(replay.len(), 3);
    assert_eq!(replay[0].id, 3);
    assert_eq!(replay[2].id, 5);

    // Tail returns the newest, in ascending order.
    let tail = tail_events(&pool, 3).await.unwrap();
    assert_eq!(tail.len(), 3);
    assert_eq!(tail[0].id, 3);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn row_to_event_falls_back_to_unknown() {
    let (dir, pool) = scratch_pool("unknown-kind").await;
    // A kind an older or newer build wrote that this build does not know.
    sqlx::query("INSERT INTO events (kind, payload, created_at) VALUES ('not_a_kind', '{}', ?)")
        .bind(ts_ms(Timestamp::now()))
        .execute(&pool)
        .await
        .unwrap();

    let events = events_after(&pool, 0, 10).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, EventKind::Unknown);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrate_drops_legacy_webhook_deliveries_table() {
    let dir = std::env::temp_dir().join(format!("favetto-migrate-hooks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();
    // Simulate a database created by an older daemon that still had receivers.
    sqlx::query(
        "CREATE TABLE webhook_deliveries (
            delivery_id TEXT PRIMARY KEY,
            provider    TEXT NOT NULL,
            received_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();

    migrate(&pool).await.unwrap();

    let exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'webhook_deliveries'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(exists, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn task_session_id_round_trips() {
    let dir = std::env::temp_dir().join(format!("favetto-tasks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();
    migrate(&pool).await.unwrap();

    let task = Task {
        id: Uuid::new_v4(),
        name: "t".to_string(),
        status: TaskStatus::Succeeded,
        attempt: 0,
        input: serde_json::json!({}),
        output: None,
        dedupe_key: None,
        created_at: Timestamp::now(),
        started_at: None,
        finished_at: None,
        error: None,
        failure: None,
        session_id: Some("ses_123".to_string()),
        session_title: Some("Fix the widget".to_string()),
        parent_id: None,
        root_id: None,
        interactive: false,
        agent: None,
        provider: None,
        model: None,
        latest_usage: None,
    };
    upsert_task(&pool, &task).await.unwrap();
    let got = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(got.session_id.as_deref(), Some("ses_123"));
    assert_eq!(got.session_title.as_deref(), Some("Fix the widget"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn task_launch_overrides_round_trip_through_the_database() {
    let (dir, pool) = scratch_pool("overrides-roundtrip").await;

    let mut task = task_at(Timestamp::now(), None, None);
    task.agent = Some("other-agent".to_string());
    task.provider = Some("other-provider".to_string());
    task.model = Some("other-model".to_string());
    upsert_task(&pool, &task).await.unwrap();

    let got = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(got.agent.as_deref(), Some("other-agent"));
    assert_eq!(got.provider.as_deref(), Some("other-provider"));
    assert_eq!(got.model.as_deref(), Some("other-model"));

    // Every list SELECT carries the columns too.
    let listed = list_tasks(&pool, 10).await.unwrap();
    assert_eq!(listed[0].agent.as_deref(), Some("other-agent"));
    assert_eq!(listed[0].provider.as_deref(), Some("other-provider"));
    assert_eq!(listed[0].model.as_deref(), Some("other-model"));

    // Re-enqueueing for a retry keeps them.
    assert!(requeue_terminal_task(&pool, task.id).await.unwrap());
    let retried = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(retried.agent.as_deref(), Some("other-agent"));
    assert_eq!(retried.provider.as_deref(), Some("other-provider"));
    assert_eq!(retried.model.as_deref(), Some("other-model"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn task_failure_round_trips_through_the_database() {
    let (dir, pool) = scratch_pool("failure-roundtrip").await;

    let mut task = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    task.status = TaskStatus::Failed;
    task.error = Some("exit 1".to_string());
    task.failure = Some(Failure::new(FailureKind::Agent, "exit 1"));
    upsert_task(&pool, &task).await.unwrap();

    let got = get_task(&pool, task.id).await.unwrap().unwrap();
    let failure = got.failure.expect("failure persisted");
    assert_eq!(failure.kind, FailureKind::Agent);
    assert_eq!(failure.message, "exit 1");
    assert!(!failure.retryable);
    assert_eq!(got.error.as_deref(), Some("exit 1"));

    // The list SELECT carries the column too, not just `tasks.get`.
    let listed = list_tasks(&pool, 10).await.unwrap();
    assert_eq!(
        listed[0].failure.as_ref().map(|f| f.kind),
        Some(FailureKind::Agent)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn task_interactive_round_trips_through_the_database() {
    let (dir, pool) = scratch_pool("interactive").await;

    let user = Task {
        interactive: true,
        ..task_at(Timestamp::now(), None, None)
    };
    let programmatic = task_at(Timestamp::now(), None, None);
    assert!(!programmatic.interactive);

    insert_task(&pool, &user).await.unwrap();
    upsert_task(&pool, &programmatic).await.unwrap();

    assert!(get_task(&pool, user.id).await.unwrap().unwrap().interactive);
    assert!(
        !get_task(&pool, programmatic.id)
            .await
            .unwrap()
            .unwrap()
            .interactive
    );

    // Both list and the pending-task scan carry the flag.
    let listed = list_tasks(&pool, 500).await.unwrap();
    assert!(listed.iter().any(|t| t.id == user.id && t.interactive));
    let pending = next_pending_tasks(&pool, 10).await.unwrap();
    // Both rows are `succeeded`, so the pending scan is empty; the flag still
    // travels through `list_tasks` above. Sanity-check the scan does not error.
    assert!(pending.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrate_adds_session_title_to_legacy_database() {
    let dir = std::env::temp_dir().join(format!("favetto-legacy-tasks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();

    // A pre-migration database: the tasks table predates `session_title`.
    sqlx::query(
        "CREATE TABLE tasks (
                id          TEXT PRIMARY KEY,
                name        TEXT NOT NULL,
                status      TEXT NOT NULL,
                input       TEXT NOT NULL,
                output      TEXT,
                dedupe_key  TEXT UNIQUE,
                created_at  INTEGER NOT NULL,
                started_at  INTEGER,
                finished_at INTEGER,
                error       TEXT,
                session_id  TEXT
            )",
    )
    .execute(&pool)
    .await
    .unwrap();

    // A row written before the newer columns existed. The migration must fill
    // `interactive` with the headless default rather than fail.
    let legacy_id = Uuid::new_v4();
    sqlx::query("INSERT INTO tasks (id, name, status, input, created_at) VALUES (?, 'legacy', 'succeeded', '{}', ?)")
        .bind(legacy_id.to_string())
        .bind(ts_ms(Timestamp::now()))
        .execute(&pool)
        .await
        .unwrap();

    // Running the migration twice is a no-op the second time.
    migrate(&pool).await.unwrap();
    migrate(&pool).await.unwrap();

    let legacy = get_task(&pool, legacy_id).await.unwrap().unwrap();
    assert!(!legacy.interactive, "legacy rows must default to headless");
    assert!(
        legacy.failure.is_none(),
        "legacy rows must decode with no typed failure"
    );

    let task = Task {
        id: Uuid::new_v4(),
        name: "t".to_string(),
        status: TaskStatus::Succeeded,
        attempt: 0,
        input: serde_json::json!({}),
        output: None,
        dedupe_key: None,
        created_at: Timestamp::now(),
        started_at: None,
        finished_at: None,
        error: None,
        failure: None,
        session_id: Some("ses_legacy".to_string()),
        session_title: Some("Legacy title".to_string()),
        parent_id: Some(Uuid::new_v4()),
        root_id: Some(Uuid::new_v4()),
        interactive: false,
        agent: None,
        provider: None,
        model: None,
        latest_usage: None,
    };
    upsert_task(&pool, &task).await.unwrap();
    let got = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(got.session_title.as_deref(), Some("Legacy title"));
    assert_eq!(got.parent_id, task.parent_id);
    assert_eq!(got.root_id, task.root_id);

    let _ = std::fs::remove_dir_all(&dir);
}

async fn scratch_pool(tag: &str) -> (std::path::PathBuf, SqlitePool) {
    let dir = std::env::temp_dir().join(format!(
        "favetto-{tag}-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();
    migrate(&pool).await.unwrap();
    (dir, pool)
}

fn task_at(
    created_at: Timestamp,
    finished_at: Option<Timestamp>,
    output: Option<serde_json::Value>,
) -> Task {
    Task {
        id: Uuid::new_v4(),
        name: "t".to_string(),
        status: TaskStatus::Succeeded,
        attempt: 0,
        input: serde_json::json!({}),
        output,
        dedupe_key: None,
        created_at,
        started_at: Some(created_at),
        finished_at,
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

fn run_at(task_id: Uuid, attempt: u32) -> TaskRun {
    TaskRun {
        id: Uuid::new_v4(),
        task_id,
        attempt,
        status: RunStatus::Running,
        agent: None,
        model: None,
        session_id: None,
        started_at: Some(Timestamp::now()),
        finished_at: None,
        exit_code: None,
        error: None,
        usage: None,
        failure: None,
    }
}

#[tokio::test]
async fn list_tasks_omits_output_but_get_task_keeps_it() {
    let (dir, pool) = scratch_pool("list-omits-output").await;

    let task = task_at(
        Timestamp::now(),
        Some(Timestamp::now()),
        Some(serde_json::json!({ "output": "x".repeat(50_000) })),
    );
    upsert_task(&pool, &task).await.unwrap();

    let listed = list_tasks(&pool, 500).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].output.is_none(), "list must not carry output");

    let fetched = get_task(&pool, task.id).await.unwrap().unwrap();
    assert!(
        fetched.output.is_some(),
        "tasks.get must keep the output blob"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn open_enables_wal() {
    let (dir, pool) = scratch_pool("wal").await;
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrate_creates_task_indexes() {
    let (dir, pool) = scratch_pool("indexes").await;
    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'index'")
            .fetch_all(&pool)
            .await
            .unwrap();
    for expected in [
        "idx_tasks_created_at",
        "idx_tasks_status_created_at",
        "idx_tasks_root_id",
        "idx_events_created_at",
        "idx_notifications_sent_at",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "missing index `{expected}` in {names:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn prune_keeps_newest_min_tasks_and_deletes_old_rows() {
    let (dir, pool) = scratch_pool("prune-tasks").await;
    let old = Timestamp::now() - time::Duration::days(60);
    // Four terminal tasks, oldest first. `min_tasks = 2` keeps the newest two.
    let mut ids = Vec::new();
    for i in 0..4 {
        let created = old + time::Duration::hours(i);
        let task = task_at(created, Some(created), None);
        ids.push(task.id);
        upsert_task(&pool, &task).await.unwrap();
    }
    // An old event and notification, plus one fresh of each.
    sqlx::query("INSERT INTO events (kind, payload, created_at) VALUES ('unknown', '{}', ?)")
        .bind(ts_ms(old))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO notifications (channel, subject, body, status, sent_at) VALUES ('c', 's', 'b', 'sent', ?)")
            .bind(ts_ms(old))
            .execute(&pool)
            .await
            .unwrap();

    let stats = prune(&pool, 30, 2, false).await.unwrap();
    assert_eq!(stats.tasks_deleted, 2);
    assert_eq!(stats.events_deleted, 1);
    assert_eq!(stats.notifications_deleted, 1);
    assert!(!stats.vacuumed);

    let remaining = list_tasks(&pool, 100).await.unwrap();
    assert_eq!(remaining.len(), 2);
    let remaining_ids: Vec<Uuid> = remaining.iter().map(|t| t.id).collect();
    assert!(remaining_ids.contains(&ids[2]));
    assert!(remaining_ids.contains(&ids[3]));

    // `days = 0` is a no-op.
    let noop = prune(&pool, 0, 0, true).await.unwrap();
    assert_eq!(noop, PruneStats::default());
    assert_eq!(list_tasks(&pool, 100).await.unwrap().len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn prune_clears_old_outputs() {
    let (dir, pool) = scratch_pool("prune-outputs").await;
    let old = Timestamp::now() - time::Duration::days(60);
    let task = task_at(
        old,
        Some(old),
        Some(serde_json::json!({ "big": "x".repeat(1000) })),
    );
    upsert_task(&pool, &task).await.unwrap();

    // A high `min_tasks` keeps the row, but its old output is still cleared.
    let stats = prune(&pool, 30, 1000, false).await.unwrap();
    assert_eq!(stats.tasks_deleted, 0);
    assert_eq!(stats.outputs_cleared, 1);

    let got = get_task(&pool, task.id).await.unwrap().unwrap();
    assert!(got.output.is_none());
    assert_eq!(list_tasks(&pool, 100).await.unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn task_awaiting_input_round_trips() {
    let (dir, pool) = scratch_pool("awaiting-roundtrip").await;
    let mut task = task_at(Timestamp::now(), None, None);
    task.status = TaskStatus::AwaitingInput;
    upsert_task(&pool, &task).await.unwrap();

    let got = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(got.status, TaskStatus::AwaitingInput);
    // The wire string is stable.
    assert_eq!(got.status.as_str(), "awaiting_input");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn task_lineage_round_trips() {
    let (dir, pool) = scratch_pool("lineage-roundtrip").await;
    let root = Uuid::new_v4();
    let parent = Uuid::new_v4();
    let mut task = task_at(Timestamp::now(), None, None);
    task.name = "target".to_string();
    task.parent_id = Some(parent);
    task.root_id = Some(root);
    upsert_task(&pool, &task).await.unwrap();

    let got = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(got.parent_id, Some(parent));
    assert_eq!(got.root_id, Some(root));

    // The root task itself has no `root_id` but is its own root.
    let mut root_task = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    root_task.name = "target".to_string();
    root_task.status = TaskStatus::Succeeded;
    upsert_task(&pool, &root_task).await.unwrap();
    assert_eq!(root_task.root_or_self(), root_task.id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn list_tasks_in_root_scopes_by_root_and_name() {
    let (dir, pool) = scratch_pool("root-queries").await;
    let root_a = Uuid::new_v4();
    let root_b = Uuid::new_v4();

    // Two `target` children of root A (one terminal, one active) plus one of
    // root B, and an unrelated name in root A.
    let mut done = task_at(
        Timestamp::now(),
        Some(Timestamp::now()),
        Some(serde_json::json!({ "ok": true })),
    );
    done.name = "target".to_string();
    done.root_id = Some(root_a);
    done.parent_id = Some(root_a);
    let mut running = task_at(Timestamp::now(), None, None);
    running.name = "target".to_string();
    running.status = TaskStatus::Running;
    running.root_id = Some(root_a);
    running.parent_id = Some(root_a);
    let mut other_root = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    other_root.name = "target".to_string();
    other_root.root_id = Some(root_b);
    other_root.parent_id = Some(root_b);
    let mut noise = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    noise.name = "unrelated".to_string();
    noise.root_id = Some(root_a);
    for task in [&done, &running, &other_root, &noise] {
        upsert_task(&pool, task).await.unwrap();
    }

    let all = list_tasks_in_root(&pool, root_a, "target").await.unwrap();
    assert_eq!(all.len(), 2);
    // Output blobs are included for the aggregate.
    assert!(all.iter().any(|t| t.id == done.id && t.output.is_some()));

    let active = list_active_tasks_in_root(&pool, root_a, "target")
        .await
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, running.id);

    // A terminal-only root has an empty barrier.
    let root_c = Uuid::new_v4();
    let mut only_done = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    only_done.name = "target".to_string();
    only_done.root_id = Some(root_c);
    upsert_task(&pool, &only_done).await.unwrap();
    assert!(list_active_tasks_in_root(&pool, root_c, "target")
        .await
        .unwrap()
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn list_root_tasks_includes_root_and_descendants_without_output() {
    let (dir, pool) = scratch_pool("root-tasks").await;
    let root = Uuid::new_v4();
    let other_root = Uuid::new_v4();

    // The root task carries no `root_id` of its own; it is included via `id = ?`.
    let mut root_task = task_at(
        Timestamp::now(),
        None,
        Some(serde_json::json!({ "big": "x" })),
    );
    root_task.id = root;
    root_task.name = "root".to_string();
    root_task.status = TaskStatus::Running;

    let mut child = task_at(
        Timestamp::now(),
        None,
        Some(serde_json::json!({ "child": true })),
    );
    child.name = "child".to_string();
    child.root_id = Some(root);
    child.parent_id = Some(root);

    let mut other = task_at(Timestamp::now(), None, None);
    other.name = "elsewhere".to_string();
    other.root_id = Some(other_root);

    for task in [&root_task, &child, &other] {
        upsert_task(&pool, task).await.unwrap();
    }

    let got = list_root_tasks(&pool, root).await.unwrap();
    assert_eq!(got.len(), 2, "root + child only");
    assert!(
        got.iter().any(|t| t.id == root),
        "the root row is included via `id = ?`"
    );
    assert!(got.iter().any(|t| t.id == child.id));
    assert!(
        got.iter().all(|t| t.id != other.id),
        "an unrelated root must not leak in"
    );
    // The SELECT drops the blob even though the column is populated.
    assert!(
        got.iter().all(|t| t.output.is_none()),
        "list_root_tasks must not carry output blobs"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn stale_task_helpers_are_conditional_and_idempotent() {
    let (dir, pool) = scratch_pool("stale-helpers").await;
    let interrupted = Failure::new(FailureKind::Infrastructure, "interrupted by daemon restart");

    let mut running = task_at(Timestamp::now(), None, None);
    running.status = TaskStatus::Running;
    let mut awaiting = task_at(Timestamp::now(), None, None);
    awaiting.status = TaskStatus::AwaitingInput;
    let mut pending = task_at(Timestamp::now(), None, None);
    pending.status = TaskStatus::Pending;
    let done = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    for task in [&running, &awaiting, &pending, &done] {
        upsert_task(&pool, task).await.unwrap();
    }

    // Active-task scans split pending from running/awaiting_input.
    let pending_tasks = list_pending_tasks(&pool).await.unwrap();
    assert_eq!(pending_tasks.len(), 1);
    assert_eq!(pending_tasks[0].id, pending.id);
    let active = list_active_tasks(&pool).await.unwrap();
    assert_eq!(active.len(), 2);

    // Fail an active task; a second call is a no-op and terminal rows are safe.
    assert!(fail_stale_task(
        &pool,
        running.id,
        "interrupted by daemon restart",
        &interrupted
    )
    .await
    .unwrap());
    assert!(!fail_stale_task(&pool, running.id, "again", &interrupted)
        .await
        .unwrap());
    assert!(!fail_stale_task(&pool, done.id, "terminal", &interrupted)
        .await
        .unwrap());
    let got = get_task(&pool, running.id).await.unwrap().unwrap();
    assert_eq!(got.status, TaskStatus::Failed);
    assert_eq!(got.error.as_deref(), Some("interrupted by daemon restart"));
    assert_eq!(
        got.failure.as_ref().map(|f| f.kind),
        Some(FailureKind::Infrastructure)
    );

    // Retry re-enqueues an active task and clears the previous attempt's outcome.
    assert!(retry_stale_task(&pool, awaiting.id).await.unwrap());
    assert!(!retry_stale_task(&pool, awaiting.id).await.unwrap());
    let got = get_task(&pool, awaiting.id).await.unwrap().unwrap();
    assert_eq!(got.status, TaskStatus::Pending);
    assert!(got.error.is_none() && got.failure.is_none() && got.finished_at.is_none());

    // A pending task can be invalidated once, not twice.
    let invalid = Failure::new(FailureKind::InvalidInput, "task 'gone' not found");
    assert!(
        fail_pending_task(&pool, pending.id, "task 'gone' not found", &invalid)
            .await
            .unwrap()
    );
    assert!(!fail_pending_task(&pool, pending.id, "again", &invalid)
        .await
        .unwrap());
    let got = get_task(&pool, pending.id).await.unwrap().unwrap();
    assert_eq!(got.status, TaskStatus::Failed);
    assert_eq!(
        got.failure.as_ref().map(|f| f.kind),
        Some(FailureKind::InvalidInput)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancel_active_task_cancels_only_non_terminal_tasks() {
    let (dir, pool) = scratch_pool("cancel-active").await;

    let mut pending = task_at(Timestamp::now(), None, None);
    pending.status = TaskStatus::Pending;
    pending.started_at = None;
    let mut running = task_at(Timestamp::now(), None, None);
    running.status = TaskStatus::Running;
    let mut awaiting = task_at(Timestamp::now(), None, None);
    awaiting.status = TaskStatus::AwaitingInput;
    let succeeded = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    let mut cancelled = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    cancelled.status = TaskStatus::Cancelled;
    for task in [&pending, &running, &awaiting, &succeeded, &cancelled] {
        upsert_task(&pool, task).await.unwrap();
    }

    // Every non-terminal status is cancelled exactly once.
    for task in [&pending, &running, &awaiting] {
        assert!(cancel_active_task(&pool, task.id).await.unwrap());
        assert!(
            !cancel_active_task(&pool, task.id).await.unwrap(),
            "a second cancel is a no-op"
        );
        let got = get_task(&pool, task.id).await.unwrap().unwrap();
        assert_eq!(got.status, TaskStatus::Cancelled);
        assert!(got.finished_at.is_some());
    }

    // Terminal rows (succeeded / already cancelled) are never touched.
    for task in [&succeeded, &cancelled] {
        assert!(!cancel_active_task(&pool, task.id).await.unwrap());
        let got = get_task(&pool, task.id).await.unwrap().unwrap();
        assert_eq!(got.status, task.status);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `finish_active_task` is a compare-and-set: it finalizes an active run but
/// never overwrites a row that a concurrent cancellation already made terminal.
#[tokio::test]
async fn finish_active_task_never_overwrites_a_cancelled_row() {
    let (dir, pool) = scratch_pool("finish-active").await;

    let mut running = task_at(Timestamp::now(), None, None);
    running.status = TaskStatus::Running;
    let mut awaiting = task_at(Timestamp::now(), None, None);
    awaiting.status = TaskStatus::AwaitingInput;
    let mut cancelled = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    cancelled.status = TaskStatus::Cancelled;
    for task in [&running, &awaiting, &cancelled] {
        upsert_task(&pool, task).await.unwrap();
    }

    // A running task is finalized with the run's outcome.
    let mut done = running.clone();
    done.status = TaskStatus::Succeeded;
    done.finished_at = Some(Timestamp::now());
    done.output = Some(serde_json::json!({ "ok": true }));
    assert!(finish_active_task(&pool, &done).await.unwrap());
    let got = get_task(&pool, done.id).await.unwrap().unwrap();
    assert_eq!(got.status, TaskStatus::Succeeded);
    assert!(got.finished_at.is_some());
    assert!(got.output.is_some());

    // `awaiting_input` is still active and can be finalized as a failure.
    let mut failed = awaiting.clone();
    failed.status = TaskStatus::Failed;
    failed.finished_at = Some(Timestamp::now());
    failed.error = Some("boom".to_string());
    assert!(finish_active_task(&pool, &failed).await.unwrap());
    assert_eq!(
        get_task(&pool, awaiting.id).await.unwrap().unwrap().status,
        TaskStatus::Failed
    );

    // A row cancelled while the run was in flight is never resurrected, even by
    // a "successful" outcome.
    let mut resurrection = cancelled.clone();
    resurrection.status = TaskStatus::Succeeded;
    resurrection.finished_at = Some(Timestamp::now());
    resurrection.output = Some(serde_json::json!({ "ok": true }));
    assert!(!finish_active_task(&pool, &resurrection).await.unwrap());
    let got = get_task(&pool, cancelled.id).await.unwrap().unwrap();
    assert_eq!(got.status, TaskStatus::Cancelled);
    assert!(
        got.output.is_none(),
        "the cancelled row keeps its own outcome"
    );

    // Finishing an already-terminal row is a no-op.
    assert!(!finish_active_task(&pool, &done).await.unwrap());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn interrupt_run_marks_active_runs_and_is_idempotent() {
    let (dir, pool) = scratch_pool("interrupt-run").await;
    let task = task_at(Timestamp::now(), None, None);
    upsert_task(&pool, &task).await.unwrap();
    let run = run_at(task.id, 1);
    insert_task_run(&pool, &run).await.unwrap();
    let terminal = run_at(task.id, 2);
    let mut terminal = terminal;
    terminal.status = RunStatus::Succeeded;
    insert_task_run(&pool, &terminal).await.unwrap();

    let failure = Failure::new(FailureKind::Infrastructure, "interrupted by daemon restart");
    assert!(
        interrupt_run(&pool, run.id, "interrupted by daemon restart", &failure)
            .await
            .unwrap()
    );
    assert!(!interrupt_run(&pool, run.id, "again", &failure)
        .await
        .unwrap());
    // A terminal run is never touched.
    assert!(!interrupt_run(&pool, terminal.id, "again", &failure)
        .await
        .unwrap());

    let got = get_task_run(&pool, run.id).await.unwrap().unwrap();
    assert_eq!(got.status, RunStatus::Interrupted);
    assert_eq!(got.error.as_deref(), Some("interrupted by daemon restart"));
    assert_eq!(
        got.failure.as_ref().map(|f| f.kind),
        Some(FailureKind::Infrastructure)
    );
    assert!(got.finished_at.is_some());
    assert!(list_active_task_runs(&pool).await.unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn worktree_record_round_trips() {
    let (dir, pool) = scratch_pool("worktree-roundtrip").await;
    let now = Timestamp::now();
    let first = WorktreeRecord {
        task_id: Uuid::new_v4(),
        repo: PathBuf::from("/repo/one"),
        path: PathBuf::from("/data/worktrees/one"),
        branch: "favetto/one-1234".to_string(),
        created_at: now - time::Duration::hours(1),
    };
    let second = WorktreeRecord {
        task_id: Uuid::new_v4(),
        repo: PathBuf::from("/repo/two"),
        path: PathBuf::from("/data/worktrees/two"),
        branch: "favetto/two-5678".to_string(),
        created_at: now,
    };
    record_worktree(&pool, &second).await.unwrap();
    record_worktree(&pool, &first).await.unwrap();

    let listed = list_worktrees(&pool).await.unwrap();
    assert_eq!(listed.len(), 2);
    // Oldest first; timestamps round-trip at millisecond precision.
    assert_eq!(listed[0].task_id, first.task_id);
    assert_eq!(listed[0].repo, first.repo);
    assert_eq!(listed[0].path, first.path);
    assert_eq!(listed[0].branch, first.branch);
    assert_eq!(
        listed[0].created_at.unix_timestamp_millis(),
        first.created_at.unix_timestamp_millis()
    );
    assert_eq!(listed[1].task_id, second.task_id);

    // Re-recording the same task id replaces, not appends.
    let mut replacement = first.clone();
    replacement.branch = "favetto/one-9999".to_string();
    record_worktree(&pool, &replacement).await.unwrap();
    let listed = list_worktrees(&pool).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].branch, "favetto/one-9999");

    // Forgetting removes exactly one row.
    forget_worktree(&pool, first.task_id).await.unwrap();
    let listed = list_worktrees(&pool).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].task_id, second.task_id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrate_creates_worktrees_table() {
    let (dir, pool) = scratch_pool("worktrees-table").await;
    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        names.iter().any(|n| n == "worktrees"),
        "missing worktrees table in {names:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrate_creates_task_runs_table_and_index() {
    let (dir, pool) = scratch_pool("task-runs-table").await;
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        tables.iter().any(|n| n == "task_runs"),
        "missing task_runs table in {tables:?}"
    );
    let indexes: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'index'")
            .fetch_all(&pool)
            .await
            .unwrap();
    for expected in ["idx_task_runs_task_attempt", "idx_task_runs_status"] {
        assert!(
            indexes.iter().any(|n| n == expected),
            "missing index `{expected}` in {indexes:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn task_run_round_trips() {
    let (dir, pool) = scratch_pool("task-run-roundtrip").await;
    let task = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    upsert_task(&pool, &task).await.unwrap();

    let started = Timestamp::now();
    let finished = started + time::Duration::seconds(3);
    let mut first = run_at(task.id, 1);
    first.status = RunStatus::Succeeded;
    first.agent = Some("opencode".to_string());
    first.session_id = Some("ses_1".to_string());
    first.started_at = Some(started);
    first.finished_at = Some(finished);
    first.exit_code = Some(0);
    let mut second = run_at(task.id, 2);
    second.status = RunStatus::Failed;
    second.exit_code = Some(1);
    second.error = Some("boom".to_string());
    second.failure = Some(Failure::new(FailureKind::Infrastructure, "boom"));
    let mut third = run_at(task.id, 3);
    third.status = RunStatus::TimedOut;
    third.failure = Some(Failure::new(FailureKind::Timeout, "deadline"));

    // Insert out of order to prove the list sort is by attempt, not insert order.
    for run in [&second, &first, &third] {
        insert_task_run(&pool, run).await.unwrap();
    }

    let got = get_task_run(&pool, first.id).await.unwrap().unwrap();
    assert_eq!(got.task_id, task.id);
    assert_eq!(got.attempt, 1);
    assert_eq!(got.status, RunStatus::Succeeded);
    assert_eq!(got.agent.as_deref(), Some("opencode"));
    assert_eq!(got.session_id.as_deref(), Some("ses_1"));
    assert_eq!(got.exit_code, Some(0));
    assert_eq!(
        got.started_at.map(|t| t.unix_timestamp_millis()),
        Some(started.unix_timestamp_millis())
    );
    assert_eq!(
        got.finished_at.map(|t| t.unix_timestamp_millis()),
        Some(finished.unix_timestamp_millis())
    );

    let listed = list_task_runs(&pool, task.id).await.unwrap();
    assert_eq!(listed.len(), 3);
    assert_eq!(
        listed.iter().map(|r| r.attempt).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "runs must come back oldest-first"
    );
    assert_eq!(
        listed[1].failure.as_ref().unwrap().kind,
        FailureKind::Infrastructure
    );
    assert_eq!(
        listed[2].failure.as_ref().unwrap().kind,
        FailureKind::Timeout
    );
    // A different task has no runs.
    assert!(list_task_runs(&pool, Uuid::new_v4())
        .await
        .unwrap()
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn active_run_is_latest_non_terminal() {
    let (dir, pool) = scratch_pool("active-run").await;
    let task = task_at(Timestamp::now(), None, None);
    upsert_task(&pool, &task).await.unwrap();

    let mut failed = run_at(task.id, 1);
    failed.status = RunStatus::Failed;
    failed.finished_at = Some(Timestamp::now());
    let mut running = run_at(task.id, 2);
    running.status = RunStatus::Running;
    insert_task_run(&pool, &failed).await.unwrap();
    insert_task_run(&pool, &running).await.unwrap();

    let active = get_active_task_run(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(active.id, running.id);
    assert_eq!(active.attempt, 2);

    let all_active = list_active_task_runs(&pool).await.unwrap();
    assert_eq!(all_active.len(), 1);
    assert_eq!(all_active[0].id, running.id);

    // Finalizing the running attempt leaves no active run.
    let mut done = running.clone();
    done.status = RunStatus::Succeeded;
    done.finished_at = Some(Timestamp::now());
    done.exit_code = Some(0);
    assert!(finalize_task_run(&pool, &done).await.unwrap());
    assert!(get_active_task_run(&pool, task.id).await.unwrap().is_none());
    assert!(list_active_task_runs(&pool).await.unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finalize_task_run_writes_outcome_and_keeps_started() {
    let (dir, pool) = scratch_pool("finalize-run").await;
    let task = task_at(Timestamp::now(), None, None);
    upsert_task(&pool, &task).await.unwrap();

    let started = Timestamp::now();
    let mut run = run_at(task.id, 1);
    run.started_at = Some(started);
    run.agent = Some("opencode".to_string());
    run.session_id = Some("ses_keep".to_string());
    insert_task_run(&pool, &run).await.unwrap();

    let finished = started + time::Duration::seconds(7);
    let mut outcome = run.clone();
    outcome.status = RunStatus::Succeeded;
    outcome.finished_at = Some(finished);
    outcome.exit_code = Some(0);
    // Passing `None` must not clobber the session id written at insert time.
    outcome.session_id = None;
    assert!(finalize_task_run(&pool, &outcome).await.unwrap());

    let got = get_task_run(&pool, run.id).await.unwrap().unwrap();
    assert_eq!(got.status, RunStatus::Succeeded);
    assert_eq!(got.exit_code, Some(0));
    assert_eq!(got.session_id.as_deref(), Some("ses_keep"));
    assert_eq!(got.agent.as_deref(), Some("opencode"));
    assert_eq!(
        got.started_at.map(|t| t.unix_timestamp_millis()),
        Some(started.unix_timestamp_millis()),
        "finalize must not touch started_at"
    );
    assert_eq!(
        got.finished_at.map(|t| t.unix_timestamp_millis()),
        Some(finished.unix_timestamp_millis())
    );

    // A second finalization to a failure round-trips the typed failure.
    let mut timeout = run.clone();
    timeout.status = RunStatus::TimedOut;
    timeout.finished_at = Some(Timestamp::now());
    timeout.error = Some("deadline".to_string());
    timeout.failure = Some(Failure::new(FailureKind::Timeout, "deadline"));
    assert!(finalize_task_run(&pool, &timeout).await.unwrap());
    let got = get_task_run(&pool, run.id).await.unwrap().unwrap();
    assert_eq!(got.status, RunStatus::TimedOut);
    assert_eq!(got.failure.as_ref().unwrap().kind, FailureKind::Timeout);
    assert_eq!(got.failure.as_ref().unwrap().message, "deadline");
    assert_eq!(got.error.as_deref(), Some("deadline"));

    // Unknown id: no row matched.
    let mut missing = run.clone();
    missing.id = Uuid::new_v4();
    assert!(!finalize_task_run(&pool, &missing).await.unwrap());

    let _ = std::fs::remove_dir_all(&dir);
}

/// `claim_task` flips the task to running, advances `attempt`, and records
/// exactly one run under the new attempt. Claiming the same task twice is a
/// no-op, so a run is never created twice for one dispatch.
#[tokio::test]
async fn claim_task_creates_one_run_and_increments_attempt() {
    let (dir, pool) = scratch_pool("claim-run").await;
    let mut task = task_at(Timestamp::now(), None, None);
    task.status = TaskStatus::Pending;
    task.attempt = 0;
    insert_task(&pool, &task).await.unwrap();

    let run = claim_task(&pool, &task)
        .await
        .unwrap()
        .expect("a pending task is claimable");
    assert_eq!(run.task_id, task.id);
    assert_eq!(run.attempt, 1);
    assert_eq!(run.status, RunStatus::Running);
    assert!(run.started_at.is_some());

    let stored = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::Running);
    assert_eq!(stored.attempt, 1);

    // The task is no longer pending: claim again and expect no new run.
    assert!(claim_task(&pool, &stored).await.unwrap().is_none());
    let runs = list_task_runs(&pool, task.id).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, run.id);

    let _ = std::fs::remove_dir_all(&dir);
}

/// A retried task (already carrying an attempt) claims at `attempt + 1`.
#[tokio::test]
async fn claim_task_advances_the_attempt_for_a_retry() {
    let (dir, pool) = scratch_pool("claim-retry").await;
    let mut task = task_at(Timestamp::now(), None, None);
    task.status = TaskStatus::Pending;
    task.attempt = 2;
    insert_task(&pool, &task).await.unwrap();

    let run = claim_task(&pool, &task).await.unwrap().unwrap();
    assert_eq!(run.attempt, 3);
    assert_eq!(get_task(&pool, task.id).await.unwrap().unwrap().attempt, 3);
    assert_eq!(list_task_runs(&pool, task.id).await.unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

/// An automatic retry re-enqueues a failed task but keeps it out of the dispatch
/// set until `retry_at`; claiming it then records the next attempt as a new run.
#[tokio::test]
async fn schedule_task_retry_defers_dispatch_until_the_deadline() {
    let (dir, pool) = scratch_pool("schedule-retry").await;

    let mut future = task_at(Timestamp::now(), Some(Timestamp::now()), None);
    future.status = TaskStatus::Failed;
    future.attempt = 1;
    future.error = Some("PTY died".to_string());
    future.failure = Some(Failure::new(FailureKind::Infrastructure, "PTY died"));
    upsert_task(&pool, &future).await.unwrap();
    // A failed run from the first attempt.
    let mut first_run = run_at(future.id, 1);
    first_run.status = RunStatus::Failed;
    insert_task_run(&pool, &first_run).await.unwrap();

    let mut ready = future.clone();
    ready.id = Uuid::new_v4();
    upsert_task(&pool, &ready).await.unwrap();

    assert!(schedule_task_retry(
        &pool,
        future.id,
        Timestamp::now() + time::Duration::seconds(60)
    )
    .await
    .unwrap());
    assert!(schedule_task_retry(
        &pool,
        ready.id,
        Timestamp::now() - time::Duration::seconds(1)
    )
    .await
    .unwrap());

    // The outcome is cleared but the attempt is untouched until the claim.
    let stored = get_task(&pool, future.id).await.unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::Pending);
    assert!(stored.error.is_none() && stored.failure.is_none());
    assert_eq!(stored.attempt, 1);

    // Only the task whose deadline has passed is dispatchable.
    let pending = next_pending_tasks(&pool, 10).await.unwrap();
    let ids: Vec<Uuid> = pending.iter().map(|t| t.id).collect();
    assert_eq!(ids, vec![ready.id]);

    // Claiming the deferred task records attempt 2 as a second run.
    let run = claim_task(&pool, &pending[0]).await.unwrap().unwrap();
    assert_eq!(run.attempt, 2);
    let runs = list_task_runs(&pool, ready.id).await.unwrap();
    assert_eq!(runs.len(), 1, "claim records exactly one run");
    let stored = get_task(&pool, future.id).await.unwrap().unwrap();
    assert_eq!(
        stored.status,
        TaskStatus::Pending,
        "still waiting out its backoff"
    );

    // Only a failed row can be scheduled: a second attempt is a no-op.
    assert!(!schedule_task_retry(&pool, future.id, Timestamp::now())
        .await
        .unwrap());

    let _ = std::fs::remove_dir_all(&dir);
}

/// A manual retry re-enqueues a terminal task, keeps its run history, and is
/// rejected while the task is still active.
#[tokio::test]
async fn requeue_terminal_task_is_conditional_on_a_terminal_status() {
    let (dir, pool) = scratch_pool("requeue-terminal").await;

    let mut failed = task_at(
        Timestamp::now(),
        Some(Timestamp::now()),
        Some(serde_json::json!({ "old": true })),
    );
    failed.status = TaskStatus::Failed;
    failed.attempt = 2;
    failed.error = Some("boom".to_string());
    failed.failure = Some(Failure::new(FailureKind::Agent, "boom"));
    upsert_task(&pool, &failed).await.unwrap();
    insert_task_run(&pool, &run_at(failed.id, 1)).await.unwrap();
    let mut second = run_at(failed.id, 2);
    second.status = RunStatus::Failed;
    insert_task_run(&pool, &second).await.unwrap();

    assert!(requeue_terminal_task(&pool, failed.id).await.unwrap());
    let stored = get_task(&pool, failed.id).await.unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::Pending);
    assert_eq!(
        stored.attempt, 2,
        "a manual retry does not reset the attempt"
    );
    assert!(stored.output.is_none() && stored.error.is_none() && stored.failure.is_none());
    assert_eq!(
        list_task_runs(&pool, failed.id).await.unwrap().len(),
        2,
        "run history is preserved"
    );
    // Not terminal any more: a second call is a no-op.
    assert!(!requeue_terminal_task(&pool, failed.id).await.unwrap());

    let mut running = task_at(Timestamp::now(), None, None);
    running.status = TaskStatus::Running;
    upsert_task(&pool, &running).await.unwrap();
    assert!(!requeue_terminal_task(&pool, running.id).await.unwrap());

    let mut pending = task_at(Timestamp::now(), None, None);
    pending.status = TaskStatus::Pending;
    upsert_task(&pool, &pending).await.unwrap();
    assert!(!requeue_terminal_task(&pool, pending.id).await.unwrap());

    // A succeeded or cancelled task can also be retried.
    for status in [TaskStatus::Succeeded, TaskStatus::Cancelled] {
        let mut task = task_at(Timestamp::now(), Some(Timestamp::now()), None);
        task.status = status;
        upsert_task(&pool, &task).await.unwrap();
        assert!(requeue_terminal_task(&pool, task.id).await.unwrap());
        assert_eq!(
            get_task(&pool, task.id).await.unwrap().unwrap().status,
            TaskStatus::Pending
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn prune_cascades_task_runs() {
    let (dir, pool) = scratch_pool("prune-runs").await;
    let old = Timestamp::now() - time::Duration::days(60);
    // Four old terminal tasks, each with one run. `min_tasks = 2` keeps two.
    let mut kept_ids = Vec::new();
    for i in 0..4 {
        let created = old + time::Duration::hours(i);
        let task = task_at(created, Some(created), None);
        upsert_task(&pool, &task).await.unwrap();
        insert_task_run(&pool, &run_at(task.id, 1)).await.unwrap();
        if i >= 2 {
            kept_ids.push(task.id);
        }
    }
    // An orphan run whose owning task row does not exist is dead history too.
    let orphan = run_at(Uuid::new_v4(), 1);
    insert_task_run(&pool, &orphan).await.unwrap();

    let stats = prune(&pool, 30, 2, false).await.unwrap();
    // Two deleted tasks' runs plus the orphan.
    assert_eq!(stats.tasks_deleted, 2);
    assert_eq!(stats.runs_deleted, 3);
    assert_eq!(
        list_task_runs(&pool, orphan.task_id).await.unwrap().len(),
        0
    );
    for id in &kept_ids {
        assert_eq!(list_task_runs(&pool, *id).await.unwrap().len(), 1);
    }
    assert_eq!(list_active_task_runs(&pool).await.unwrap().len(), 2);

    // `days = 0` is still a no-op and leaves runs untouched.
    let noop = prune(&pool, 0, 0, true).await.unwrap();
    assert_eq!(noop, PruneStats::default());
    assert_eq!(stats.runs_deleted, 3);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrate_adds_task_runs_to_legacy_database() {
    let dir = std::env::temp_dir().join(format!("favetto-legacy-runs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();

    // A pre-migration database: the tasks table predates `session_title` and
    // there is no `task_runs` table at all.
    sqlx::query(
        "CREATE TABLE tasks (
                id          TEXT PRIMARY KEY,
                name        TEXT NOT NULL,
                status      TEXT NOT NULL,
                input       TEXT NOT NULL,
                output      TEXT,
                dedupe_key  TEXT UNIQUE,
                created_at  INTEGER NOT NULL,
                started_at  INTEGER,
                finished_at INTEGER,
                error       TEXT,
                session_id  TEXT
            )",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Running the migration twice is a no-op the second time; both must succeed
    // and add the new table.
    migrate(&pool).await.unwrap();
    migrate(&pool).await.unwrap();

    let task = task_at(Timestamp::now(), None, None);
    upsert_task(&pool, &task).await.unwrap();
    let run = run_at(task.id, 1);
    insert_task_run(&pool, &run).await.unwrap();
    let got = list_task_runs(&pool, task.id).await.unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, run.id);
    assert_eq!(got[0].status, RunStatus::Running);

    let _ = std::fs::remove_dir_all(&dir);
}

/// A minimal pending task, optionally in a workflow root.
fn pending_task(name: &str, root: Option<Uuid>) -> Task {
    let mut task = task_at(Timestamp::now(), None, None);
    task.name = name.to_string();
    task.status = TaskStatus::Pending;
    task.started_at = None;
    task.root_id = root;
    task
}

#[tokio::test]
async fn migrate_creates_task_dependencies_table_and_indexes() {
    let (dir, pool) = scratch_pool("deps-table").await;
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        tables.iter().any(|n| n == "task_dependencies"),
        "missing task_dependencies table in {tables:?}"
    );
    let indexes: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'index'")
            .fetch_all(&pool)
            .await
            .unwrap();
    for expected in [
        "idx_task_dependencies_task_id",
        "idx_task_dependencies_depends_on",
        "idx_tasks_dedupe_key",
    ] {
        assert!(
            indexes.iter().any(|n| n == expected),
            "missing index `{expected}` in {indexes:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn next_pending_tasks_skips_tasks_with_unmet_dependencies() {
    let (dir, pool) = scratch_pool("readiness-gate").await;
    let a = pending_task("a", None);
    let b = pending_task("b", None);
    let c = pending_task("c", None);
    // Delay `b` so ordering is deterministic (oldest first).
    for task in [&a, &b, &c] {
        upsert_task(&pool, task).await.unwrap();
    }
    insert_dependency(&pool, b.id, a.id, Timestamp::now())
        .await
        .unwrap();

    let names: Vec<String> = next_pending_tasks(&pool, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(names.contains(&"a".to_string()), "{names:?}");
    assert!(names.contains(&"c".to_string()), "{names:?}");
    assert!(
        !names.contains(&"b".to_string()),
        "b must wait for a: {names:?}"
    );

    // Once `a` is terminal, `b` becomes dispatchable.
    let mut done = a.clone();
    done.status = TaskStatus::Succeeded;
    done.finished_at = Some(Timestamp::now());
    upsert_task(&pool, &done).await.unwrap();
    let names: Vec<String> = next_pending_tasks(&pool, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(names.contains(&"b".to_string()), "{names:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn next_pending_tasks_ignores_missing_predecessor() {
    let (dir, pool) = scratch_pool("readiness-missing").await;
    let b = pending_task("b", None);
    upsert_task(&pool, &b).await.unwrap();
    // A pruned predecessor must not wedge the dependent forever.
    insert_dependency(&pool, b.id, Uuid::new_v4(), Timestamp::now())
        .await
        .unwrap();

    let pending = next_pending_tasks(&pool, 50).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, b.id);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn next_pending_tasks_cancelled_predecessor_unblocks() {
    let (dir, pool) = scratch_pool("readiness-cancelled").await;
    let mut a = pending_task("a", None);
    let b = pending_task("b", None);
    a.status = TaskStatus::Cancelled;
    a.finished_at = Some(Timestamp::now());
    upsert_task(&pool, &a).await.unwrap();
    upsert_task(&pool, &b).await.unwrap();
    insert_dependency(&pool, b.id, a.id, Timestamp::now())
        .await
        .unwrap();

    let names: Vec<String> = next_pending_tasks(&pool, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert!(
        names.contains(&"b".to_string()),
        "a cancelled predecessor is terminal: {names:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn insert_dependency_is_idempotent_and_listable() {
    let (dir, pool) = scratch_pool("deps-crud").await;
    let root = Uuid::new_v4();
    let a = pending_task("a", Some(root));
    let b = pending_task("b", Some(root));
    for task in [&a, &b] {
        upsert_task(&pool, task).await.unwrap();
    }

    insert_dependency(&pool, b.id, a.id, Timestamp::now())
        .await
        .unwrap();
    insert_dependency(&pool, b.id, a.id, Timestamp::now())
        .await
        .unwrap();

    assert_eq!(list_dependencies(&pool, b.id).await.unwrap(), vec![a.id]);

    // Root-scoped listing returns the edge and scopes it by the dependent's root.
    let edges = list_root_dependencies(&pool, root).await.unwrap();
    assert_eq!(edges, vec![(b.id, a.id)]);
    assert!(list_root_dependencies(&pool, Uuid::new_v4())
        .await
        .unwrap()
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn get_task_by_dedupe_key_returns_the_stored_row() {
    let (dir, pool) = scratch_pool("dedupe-lookup").await;
    let mut task = pending_task("a", None);
    task.dedupe_key = Some("workflow:op:key-a".to_string());
    upsert_task(&pool, &task).await.unwrap();

    let found = get_task_by_dedupe_key(&pool, "workflow:op:key-a")
        .await
        .unwrap()
        .expect("stored row");
    assert_eq!(found.id, task.id);
    assert!(get_task_by_dedupe_key(&pool, "workflow:op:missing")
        .await
        .unwrap()
        .is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn prune_deletes_orphan_dependencies() {
    let (dir, pool) = scratch_pool("prune-deps").await;
    let old = Timestamp::now() - time::Duration::days(60);
    let a = task_at(old, Some(old), None);
    let b = task_at(old, Some(old), None);
    upsert_task(&pool, &a).await.unwrap();
    upsert_task(&pool, &b).await.unwrap();
    insert_dependency(&pool, b.id, a.id, old).await.unwrap();

    let stats = prune(&pool, 30, 0, false).await.unwrap();
    assert_eq!(stats.dependencies_deleted, 1);
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_dependencies")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

/// Insert a finished run carrying the given usage, so the aggregation query can
/// be exercised without the executor.
async fn insert_finished_run(
    pool: &SqlitePool,
    task_id: Uuid,
    finished_at: Timestamp,
    usage: Option<AgentUsage>,
) {
    let run = TaskRun {
        status: RunStatus::Succeeded,
        finished_at: Some(finished_at),
        usage,
        ..run_at(task_id, 1)
    };
    insert_task_run(pool, &run).await.unwrap();
}

fn tokens(input: u64, output: u64, cost: Option<f64>) -> AgentUsage {
    AgentUsage {
        input_tokens: input,
        output_tokens: output,
        cost_usd: cost,
        ..Default::default()
    }
}

#[tokio::test]
async fn usage_stats_buckets_by_hour_and_sums_cost_and_runs() {
    let (dir, pool) = scratch_pool("usage-day").await;
    let now = Timestamp::from_unix_timestamp_millis(1_700_000_000_000).unwrap(); // 2023-11-14T22:13:20Z
    let task = Uuid::new_v4();
    // Same current hour as `now`, and three hours earlier.
    insert_finished_run(
        &pool,
        task,
        now - time::Duration::minutes(30),
        Some(tokens(10, 2, Some(0.5))),
    )
    .await;
    insert_finished_run(
        &pool,
        task,
        now - time::Duration::hours(3),
        Some(tokens(5, 0, None)),
    )
    .await;
    // An unfinished run must not contribute.
    let running = TaskRun {
        finished_at: None,
        usage: Some(tokens(99, 99, Some(9.9))),
        ..run_at(task, 1)
    };
    insert_task_run(&pool, &running).await.unwrap();

    let stats = usage_stats(&pool, UsagePeriod::Day, now).await.unwrap();
    assert_eq!(stats.period, UsagePeriod::Day);
    assert_eq!(stats.buckets.len(), 24);
    assert_eq!(stats.totals.usage.input_tokens, 15);
    assert_eq!(stats.totals.usage.output_tokens, 2);
    assert_eq!(stats.totals.usage.cost_usd, Some(0.5));
    assert_eq!(stats.totals.runs, 2);

    // The newest bucket is the hour containing `now`; the run at `now - 30m`
    // (a little before the hour) lands in the previous bucket.
    assert_eq!(stats.buckets[23].start, floor_to(now, HOUR_MS));
    assert_eq!(
        stats.buckets[0].end - stats.buckets[0].start,
        time::Duration::hours(1)
    );
    assert_eq!(stats.buckets[23].runs, 0, "the current hour has no runs");

    let recent = &stats.buckets[22];
    assert_eq!(recent.usage.input_tokens, 10);
    assert_eq!(recent.usage.cost_usd, Some(0.5));
    assert_eq!(recent.runs, 1);
    let earlier = &stats.buckets[20];
    assert_eq!(earlier.usage.input_tokens, 5);
    assert!(earlier.usage.cost_usd.is_none());
    assert_eq!(earlier.runs, 1);
    // A gap hour is present, zeroed.
    assert_eq!(stats.buckets[21].runs, 0);
    assert_eq!(stats.buckets[21].total_tokens(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn context_only_usage_persists_context_and_nulls_token_columns() {
    let (dir, pool) = scratch_pool("usage-context-only").await;
    let now = Timestamp::from_unix_timestamp_millis(1_700_000_000_000).unwrap();
    let mut task = task_at(now, Some(now), None);
    upsert_task(&pool, &task).await.unwrap();

    let run = TaskRun {
        status: RunStatus::Succeeded,
        finished_at: Some(now),
        usage: Some(AgentUsage {
            context_used: Some(53_000),
            context_size: Some(200_000),
            ..Default::default()
        }),
        ..run_at(task.id, 1)
    };
    task.attempt = 1;
    upsert_task(&pool, &task).await.unwrap();
    insert_task_run(&pool, &run).await.unwrap();

    let row = sqlx::query(
        "SELECT input_tokens, output_tokens, reasoning_tokens, cache_read_tokens, \
                cache_write_tokens, context_used, context_size \
         FROM task_runs WHERE id = ?",
    )
    .bind(run.id.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    for column in [
        "input_tokens",
        "output_tokens",
        "reasoning_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
    ] {
        assert!(
            row.try_get::<Option<i64>, _>(column).unwrap().is_none(),
            "{column} must stay NULL for context-only usage"
        );
    }
    assert_eq!(row.get::<Option<i64>, _>("context_used"), Some(53_000));
    assert_eq!(row.get::<Option<i64>, _>("context_size"), Some(200_000));

    let listed = list_task_runs(&pool, task.id).await.unwrap();
    let usage = listed[0].usage.as_ref().expect("context usage persisted");
    assert_eq!(usage.context_used, Some(53_000));
    assert_eq!(usage.context_size, Some(200_000));
    assert!(!usage.has_token_counts());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn task_rows_expose_the_current_attempt_usage() {
    let (dir, pool) = scratch_pool("task-latest-usage").await;
    let now = Timestamp::from_unix_timestamp_millis(1_700_000_000_000).unwrap();
    let mut task = task_at(now, Some(now), None);
    task.attempt = 2;
    upsert_task(&pool, &task).await.unwrap();

    // An older attempt must not win over the current one.
    insert_finished_run(&pool, task.id, now, Some(tokens(1, 0, Some(0.01)))).await;
    let current = TaskRun {
        status: RunStatus::Succeeded,
        attempt: 2,
        finished_at: Some(now),
        usage: Some(tokens(7, 3, Some(0.02))),
        ..run_at(task.id, 2)
    };
    insert_task_run(&pool, &current).await.unwrap();

    let got = get_task(&pool, task.id).await.unwrap().unwrap();
    let usage = got.latest_usage.expect("current attempt usage");
    assert_eq!(usage.input_tokens, 7);
    assert_eq!(usage.output_tokens, 3);
    assert_eq!(usage.reported_cost(), Some(AgentCost::usd(0.02)));

    let listed = list_tasks(&pool, 10).await.unwrap();
    assert_eq!(
        listed[0].latest_usage.as_ref().map(|u| u.input_tokens),
        Some(7)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn usage_stats_keep_unknown_cost_distinct_from_a_reported_zero() {
    let (dir, pool) = scratch_pool("usage-cost-zero").await;
    let now = Timestamp::from_unix_timestamp_millis(1_700_000_000_000).unwrap();
    let task = Uuid::new_v4();

    // No cost reported anywhere in the window: the total is unknown.
    insert_finished_run(&pool, task, now, Some(tokens(3, 1, None))).await;
    let stats = usage_stats(&pool, UsagePeriod::Day, now).await.unwrap();
    assert_eq!(stats.totals.usage.cost_usd, None);
    assert_eq!(stats.totals.usage.reported_cost(), None);

    // A genuine reported zero is preserved as `Some(0.0)`.
    insert_finished_run(&pool, task, now, Some(tokens(1, 0, Some(0.0)))).await;
    let stats = usage_stats(&pool, UsagePeriod::Day, now).await.unwrap();
    assert_eq!(stats.totals.usage.cost_usd, Some(0.0));
    assert_eq!(
        stats.totals.usage.reported_cost(),
        Some(AgentCost::usd(0.0))
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn estimated_costs_persist_and_backfill_historical_runs() {
    let (dir, pool) = scratch_pool("usage-backfill").await;
    let now = Timestamp::from_unix_timestamp_millis(1_700_000_000_000).unwrap();
    let task = Uuid::new_v4();

    // A fresh run carries its estimate through the cost columns and reads back
    // marked as estimated.
    let mut current = run_at(task, 1);
    current.status = RunStatus::Succeeded;
    current.finished_at = Some(now);
    current.model = Some("opencode-go/deepseek-v4.1-flash".to_string());
    current.usage = Some(AgentUsage {
        input_tokens: 1_000_000,
        output_tokens: 1_000_000,
        cost: Some(AgentCost::estimated(0.75, AgentCost::USD)),
        ..Default::default()
    });
    insert_task_run(&pool, &current).await.unwrap();
    let stored = get_task_run(&pool, current.id).await.unwrap().unwrap();
    let stored_cost = stored.usage.unwrap().reported_cost().unwrap();
    assert!(stored_cost.estimated);
    assert_eq!(stored_cost.amount, 0.75);

    // Historical false zeros from the ACP adapter.
    let mut false_zero = run_at(task, 2);
    false_zero.status = RunStatus::Succeeded;
    false_zero.finished_at = Some(now);
    false_zero.model = Some("opencode-go/deepseek-v4.1-flash".to_string());
    false_zero.usage = Some(tokens(1_000_000, 1_000_000, Some(0.0)));
    insert_task_run(&pool, &false_zero).await.unwrap();

    // A positive agent report must never be overwritten.
    let mut reported = run_at(task, 3);
    reported.status = RunStatus::Succeeded;
    reported.finished_at = Some(now);
    reported.model = Some("opencode-go/deepseek-v4.1-flash".to_string());
    reported.usage = Some(tokens(10, 2, Some(5.0)));
    insert_task_run(&pool, &reported).await.unwrap();

    // No pricing for the stored model: the false zero stays untouched.
    let mut unknown_model = run_at(task, 4);
    unknown_model.status = RunStatus::Succeeded;
    unknown_model.finished_at = Some(now);
    unknown_model.model = Some("unknown/model".to_string());
    unknown_model.usage = Some(tokens(1_000_000, 1_000_000, Some(0.0)));
    insert_task_run(&pool, &unknown_model).await.unwrap();

    let pricing = favetto_providers::ModelCost {
        input: Some(0.15),
        output: Some(0.60),
        ..Default::default()
    };
    let report = backfill_run_costs(&pool, |model| {
        (model == Some("opencode-go/deepseek-v4.1-flash")).then_some(pricing)
    })
    .await
    .unwrap();
    assert_eq!(report.scanned, 2);
    assert_eq!(report.updated, 1);

    let runs = list_task_runs(&pool, task).await.unwrap();
    let backfilled = runs
        .iter()
        .find(|run| run.id == false_zero.id)
        .and_then(|run| run.usage.as_ref())
        .and_then(|usage| usage.reported_cost())
        .unwrap();
    assert!(backfilled.estimated);
    assert!((backfilled.amount - 0.75).abs() < 1e-9);

    let untouched = runs
        .iter()
        .find(|run| run.id == reported.id)
        .and_then(|run| run.usage.as_ref())
        .and_then(|usage| usage.reported_cost())
        .unwrap();
    assert!(!untouched.estimated);
    assert_eq!(untouched.amount, 5.0);

    let still_zero = runs
        .iter()
        .find(|run| run.id == unknown_model.id)
        .and_then(|run| run.usage.as_ref())
        .and_then(|usage| usage.reported_cost())
        .unwrap();
    assert_eq!(still_zero.amount, 0.0);

    let stats = usage_stats(&pool, UsagePeriod::Day, now).await.unwrap();
    assert!(stats.totals.usage.cost_usd.unwrap() > 0.0);
    assert!(stats.totals.usage.reported_cost().unwrap().estimated);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn usage_stats_buckets_by_day_and_month() {
    let (dir, pool) = scratch_pool("usage-coarse").await;
    let now = Timestamp::from_unix_timestamp_millis(1_700_000_000_000).unwrap();
    let task = Uuid::new_v4();
    insert_finished_run(&pool, task, now, Some(tokens(1, 0, None))).await;
    insert_finished_run(
        &pool,
        task,
        now - time::Duration::days(2),
        Some(tokens(2, 0, None)),
    )
    .await;
    // The 40-day-old run falls in an earlier calendar month of the year series.
    insert_finished_run(
        &pool,
        task,
        now - time::Duration::days(40),
        Some(tokens(4, 0, None)),
    )
    .await;

    let week = usage_stats(&pool, UsagePeriod::Week, now).await.unwrap();
    assert_eq!(week.buckets.len(), 7);
    assert_eq!(week.totals.usage.input_tokens, 3); // now + 2 days ago
    assert_eq!(week.totals.runs, 2);

    let month = usage_stats(&pool, UsagePeriod::Month, now).await.unwrap();
    assert_eq!(month.buckets.len(), 30);
    assert_eq!(month.totals.usage.input_tokens, 3); // the 40-day-old run is out of window

    let year = usage_stats(&pool, UsagePeriod::Year, now).await.unwrap();
    assert_eq!(year.buckets.len(), 12);
    assert_eq!(year.totals.usage.input_tokens, 7);
    // Every bucket is a calendar month, oldest first, ending with the current one.
    assert_eq!(month_floor(now), year.buckets[11].start);
    assert_eq!(add_months(month_floor(now), 1), year.buckets[11].end);
    assert_eq!(
        year.buckets[1].end, year.buckets[2].start,
        "month buckets are contiguous"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn usage_stats_empty_history_is_all_zero_with_fixed_buckets() {
    let (dir, pool) = scratch_pool("usage-empty").await;
    let now = Timestamp::now();
    for (period, expected) in [
        (UsagePeriod::Day, 24),
        (UsagePeriod::Week, 7),
        (UsagePeriod::Month, 30),
        (UsagePeriod::Year, 12),
    ] {
        let stats = usage_stats(&pool, period, now).await.unwrap();
        assert_eq!(stats.buckets.len(), expected, "{period:?}");
        assert_eq!(stats.totals.runs, 0);
        assert_eq!(stats.totals.usage, AgentUsage::default());
        assert!(stats.totals.usage.cost_usd.is_none());
        assert!(stats
            .buckets
            .iter()
            .all(|b| b.runs == 0 && b.total_tokens() == 0));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn usage_survives_the_retention_pass_that_clears_outputs() {
    let (dir, pool) = scratch_pool("usage-retention").await;
    let old = Timestamp::now() - time::Duration::days(60);
    let task = task_at(
        old,
        Some(old),
        Some(serde_json::json!({ "big": "x".repeat(500) })),
    );
    upsert_task(&pool, &task).await.unwrap();
    insert_finished_run(&pool, task.id, old, Some(tokens(11, 7, Some(0.125)))).await;

    // `min_tasks` keeps the row; its output blob is cleared.
    let stats = prune(&pool, 30, 1000, false).await.unwrap();
    assert_eq!(stats.outputs_cleared, 1);
    assert!(get_task(&pool, task.id)
        .await
        .unwrap()
        .unwrap()
        .output
        .is_none());

    // The run (and therefore its usage) is still there and still aggregates.
    let runs = list_task_runs(&pool, task.id).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].usage.as_ref().map(|u| u.input_tokens), Some(11));

    let agg = usage_stats(&pool, UsagePeriod::Month, old).await.unwrap();
    assert_eq!(agg.totals.usage.input_tokens, 11);
    assert_eq!(agg.totals.usage.cost_usd, Some(0.125));
    assert_eq!(agg.totals.runs, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn non_usd_run_cost_round_trips_without_becoming_usd() {
    let (dir, pool) = scratch_pool("usage-currency").await;
    let task = task_at(Timestamp::now(), None, None);
    upsert_task(&pool, &task).await.unwrap();
    let mut run = run_at(task.id, 1);
    run.status = RunStatus::Succeeded;
    run.finished_at = Some(Timestamp::now());
    run.usage = Some(AgentUsage {
        input_tokens: 7,
        cost: Some(AgentCost::new(1.5, "credits")),
        ..Default::default()
    });
    insert_task_run(&pool, &run).await.unwrap();

    let got = get_task_run(&pool, run.id).await.unwrap().unwrap();
    let usage = got.usage.expect("usage");
    assert_eq!(usage.input_tokens, 7);
    assert_eq!(usage.cost_usd, None, "a credits amount is not dollars");
    assert_eq!(usage.reported_cost(), Some(AgentCost::new(1.5, "credits")));

    // USD-only aggregation excludes the credits run instead of summing it.
    let stats = usage_stats(&pool, UsagePeriod::Day, Timestamp::now())
        .await
        .unwrap();
    assert_eq!(stats.totals.usage.input_tokens, 7);
    assert_eq!(stats.totals.usage.cost_usd, None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finalized_run_round_trips_usage_model_and_agent() {
    let (dir, pool) = scratch_pool("usage-roundtrip").await;
    let task = task_at(Timestamp::now(), None, None);
    upsert_task(&pool, &task).await.unwrap();
    let run = run_at(task.id, 1);
    insert_task_run(&pool, &run).await.unwrap();

    let mut done = run.clone();
    done.status = RunStatus::Succeeded;
    done.finished_at = Some(Timestamp::now());
    done.agent = Some("opencode".to_string());
    done.model = Some("deepseek-v4-flash".to_string());
    done.usage = Some(tokens(100, 20, Some(0.03)));
    assert!(finalize_task_run(&pool, &done).await.unwrap());

    let got = get_task_run(&pool, run.id).await.unwrap().unwrap();
    assert_eq!(got.agent.as_deref(), Some("opencode"));
    assert_eq!(got.model.as_deref(), Some("deepseek-v4-flash"));
    let usage = got.usage.expect("usage");
    assert_eq!(usage.input_tokens, 100);
    assert_eq!(usage.output_tokens, 20);
    assert_eq!(usage.cost_usd, Some(0.03));
    assert_eq!(usage.reported_cost(), Some(AgentCost::usd(0.03)));

    // A legacy row only has the USD column; it still decodes as a USD cost.
    sqlx::query("UPDATE task_runs SET cost_amount = NULL, cost_currency = NULL WHERE id = ?")
        .bind(run.id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let legacy = get_task_run(&pool, run.id)
        .await
        .unwrap()
        .unwrap()
        .usage
        .expect("usage");
    assert_eq!(legacy.cost, Some(AgentCost::usd(0.03)));
    assert_eq!(legacy.cost_usd, Some(0.03));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrate_adds_usage_columns_to_a_legacy_task_runs_table() {
    let dir = std::env::temp_dir().join(format!("favetto-legacy-usage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();
    // A `task_runs` table from before the usage columns existed.
    sqlx::query(
        "CREATE TABLE task_runs (
                id          TEXT PRIMARY KEY,
                task_id     TEXT NOT NULL,
                attempt     INTEGER NOT NULL,
                status      TEXT NOT NULL,
                agent       TEXT,
                session_id  TEXT,
                started_at  INTEGER,
                finished_at INTEGER,
                exit_code   INTEGER,
                error       TEXT,
                failure     TEXT
            )",
    )
    .execute(&pool)
    .await
    .unwrap();

    migrate(&pool).await.unwrap();
    migrate(&pool).await.unwrap();

    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('task_runs')")
            .fetch_all(&pool)
            .await
            .unwrap();
    for expected in [
        "model",
        "input_tokens",
        "output_tokens",
        "reasoning_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "cost_usd",
        "cost_amount",
        "cost_currency",
    ] {
        assert!(
            columns.iter().any(|c| c == expected),
            "missing column `{expected}` in {columns:?}"
        );
    }

    // A run inserted against the migrated table carries its usage.
    let task_id = Uuid::new_v4();
    insert_finished_run(
        &pool,
        task_id,
        Timestamp::now(),
        Some(tokens(3, 1, Some(0.01))),
    )
    .await;
    let runs = list_task_runs(&pool, task_id).await.unwrap();
    assert_eq!(runs[0].usage.as_ref().map(|u| u.input_tokens), Some(3));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn known_repos_and_daemon_state_migrate_and_round_trip() {
    let (dir, pool) = scratch_pool("repos").await;

    // The migration creates both tables.
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(tables.iter().any(|t| t == "known_repos"), "{tables:?}");
    assert!(tables.iter().any(|t| t == "daemon_state"), "{tables:?}");

    // Empty by default.
    assert!(list_repos(&pool).await.unwrap().is_empty());
    assert!(get_active_repo(&pool).await.unwrap().is_none());

    insert_repo(&pool, "favetto", "/code/favetto", RepoSource::Manual)
        .await
        .unwrap();
    insert_repo(&pool, "web", "/code/web", RepoSource::Scanned)
        .await
        .unwrap();
    let repos = list_repos(&pool).await.unwrap();
    assert_eq!(
        repos,
        vec![
            RepoRow {
                name: "favetto".to_string(),
                path: "/code/favetto".to_string(),
                source: RepoSource::Manual,
            },
            RepoRow {
                name: "web".to_string(),
                path: "/code/web".to_string(),
                source: RepoSource::Scanned,
            },
        ]
    );
    assert_eq!(
        repo_name_for_path(&pool, "/code/favetto").await.unwrap(),
        Some("favetto".to_string())
    );

    // Promotion flips the origin in place.
    set_repo_source(&pool, "web", RepoSource::Manual)
        .await
        .unwrap();
    assert_eq!(
        list_repos(&pool)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.name == "web")
            .unwrap()
            .source,
        RepoSource::Manual
    );

    // A duplicate name or path is rejected.
    assert!(insert_repo(&pool, "favetto", "/other", RepoSource::Manual)
        .await
        .is_err());
    assert!(
        insert_repo(&pool, "other", "/code/favetto", RepoSource::Manual)
            .await
            .is_err()
    );

    // Active repo persists and can be cleared.
    set_active_repo(&pool, Some("web")).await.unwrap();
    assert_eq!(
        get_active_repo(&pool).await.unwrap(),
        Some("web".to_string())
    );
    set_active_repo(&pool, Some("favetto")).await.unwrap();
    assert_eq!(
        get_active_repo(&pool).await.unwrap(),
        Some("favetto".to_string())
    );
    set_active_repo(&pool, None).await.unwrap();
    assert!(get_active_repo(&pool).await.unwrap().is_none());

    // A row written without an explicit `source` (a legacy database, or a
    // migration that added the column) defaults to `manual` and is never
    // reclaimed by the base-directory scan.
    sqlx::query("INSERT INTO known_repos (name, path, added_at) VALUES (?, ?, ?)")
        .bind("legacy")
        .bind("/code/legacy")
        .bind(0_i64)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        list_repos(&pool)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.name == "legacy")
            .unwrap()
            .source,
        RepoSource::Manual
    );
    delete_repo(&pool, "legacy").await.unwrap();

    // Deleting a repo reports whether a row was removed.
    assert!(delete_repo(&pool, "web").await.unwrap());
    assert!(!delete_repo(&pool, "web").await.unwrap());
    assert_eq!(list_repos(&pool).await.unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn users_crud_round_trips() {
    let (dir, pool) = scratch_pool("users").await;

    // The migration creates the table; it starts empty.
    assert_eq!(count_users(&pool).await.unwrap(), 0);
    assert!(get_user_hash(&pool, "alice").await.unwrap().is_none());
    assert!(list_users(&pool).await.unwrap().is_empty());

    // Insert then read back the hash.
    upsert_user(&pool, "alice", "hash-a").await.unwrap();
    assert_eq!(count_users(&pool).await.unwrap(), 1);
    assert_eq!(
        get_user_hash(&pool, "alice").await.unwrap().as_deref(),
        Some("hash-a")
    );

    // Upsert overwrites the hash and preserves `created_at`, advancing `updated_at`.
    let created_at = list_users(&pool).await.unwrap()[0].created_at;
    upsert_user(&pool, "alice", "hash-b").await.unwrap();
    let alice = list_users(&pool).await.unwrap().remove(0);
    assert_eq!(
        get_user_hash(&pool, "alice").await.unwrap().as_deref(),
        Some("hash-b")
    );
    assert_eq!(alice.created_at, created_at);
    assert!(alice.updated_at >= alice.created_at);

    // Listing is ordered by username.
    upsert_user(&pool, "bob", "hash-c").await.unwrap();
    upsert_user(&pool, "carol", "hash-d").await.unwrap();
    let names: Vec<String> = list_users(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.username)
        .collect();
    assert_eq!(names, vec!["alice", "bob", "carol"]);
    assert_eq!(count_users(&pool).await.unwrap(), 3);

    // Removing reports whether a row was removed.
    assert!(remove_user(&pool, "bob").await.unwrap());
    assert!(!remove_user(&pool, "bob").await.unwrap());
    assert_eq!(count_users(&pool).await.unwrap(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn agent_session_metadata_survives_reopen() {
    let (dir, pool) = scratch_pool("agent-session-reopen").await;
    let created_at = from_ms(1_700_000_000_000);
    let mut session =
        AgentSessionRecord::loading("local-1", "opencode", "/code/favetto", created_at);
    session.task_id = Some("task-1".to_string());
    session.run_id = Some("run-1".to_string());
    session.title = Some("Fix the widget".to_string());
    insert_agent_session(&pool, &session).await.unwrap();

    // Closing the in-memory session is represented by a status update, not a
    // delete: the row must remain for history.
    let ended_at = created_at + time::Duration::seconds(30);
    assert!(
        set_agent_session_status(&pool, "local-1", AgentSessionStatus::Ended, None, ended_at)
            .await
            .unwrap()
    );

    pool.close().await;
    let pool = open(&dir.join("test.db")).await.unwrap();
    migrate(&pool).await.unwrap();

    let got = get_agent_session(&pool, "local-1").await.unwrap().unwrap();
    assert_eq!(got.id, "local-1");
    assert_eq!(got.agent, "opencode");
    assert!(got.external_session_id.is_none());
    assert_eq!(got.cwd, PathBuf::from("/code/favetto"));
    assert_eq!(got.task_id.as_deref(), Some("task-1"));
    assert_eq!(got.run_id.as_deref(), Some("run-1"));
    assert_eq!(got.title.as_deref(), Some("Fix the widget"));
    assert_eq!(got.status, AgentSessionStatus::Ended);
    assert_eq!(got.created_at, created_at);
    assert_eq!(got.updated_at, ended_at);
    assert_eq!(list_agent_sessions(&pool, 10).await.unwrap(), vec![got]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn agent_events_are_durable_backfillable_and_prunable() {
    use favetto_core::model::MessageRole;

    let (dir, pool) = scratch_pool("agent-events").await;
    let text = AgentStateEvent::TextDelta {
        role: MessageRole::Assistant,
        text: "hello".to_string(),
    };
    insert_agent_event(&pool, "local-1", Some("task-1"), 1, &text)
        .await
        .unwrap();
    insert_agent_event(
        &pool,
        "local-1",
        Some("task-1"),
        2,
        &AgentStateEvent::TurnStarted,
    )
    .await
    .unwrap();
    // A replayed session overwrites its own seq in place.
    insert_agent_event(&pool, "local-1", Some("task-1"), 2, &text)
        .await
        .unwrap();
    // Another session's rows are isolated.
    insert_agent_event(&pool, "local-2", None, 1, &text)
        .await
        .unwrap();

    let all = agent_events_after(&pool, "local-1", 0, 100).await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].seq, 1);
    assert!(matches!(all[0].event, AgentStateEvent::TextDelta { .. }));
    assert_eq!(all[1].seq, 2);
    assert!(matches!(all[1].event, AgentStateEvent::TextDelta { .. }));
    assert_eq!(all[1].task_id.as_deref(), Some("task-1"));

    let after_one = agent_events_after(&pool, "local-1", 1, 100).await.unwrap();
    assert_eq!(after_one.len(), 1);
    assert_eq!(after_one[0].seq, 2);
    let page = agent_events_after(&pool, "local-1", 0, 1).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].seq, 1);

    // The durable record resolves the task's session without a live one.
    let mut session =
        AgentSessionRecord::loading("local-1", "opencode", "/code/favetto", Timestamp::now());
    session.task_id = Some("task-1".to_string());
    insert_agent_session(&pool, &session).await.unwrap();
    assert_eq!(
        latest_agent_session_for_task(&pool, "task-1")
            .await
            .unwrap(),
        Some("local-1".to_string())
    );
    assert_eq!(
        latest_agent_session_for_task(&pool, "nope").await.unwrap(),
        None
    );

    // The log survives a reopen (daemon restart).
    pool.close().await;
    let pool = open(&dir.join("test.db")).await.unwrap();
    migrate(&pool).await.unwrap();
    let all = agent_events_after(&pool, "local-1", 0, 100).await.unwrap();
    assert_eq!(all.len(), 2);

    // A restore clears the old rows, then the replay re-populates them.
    assert_eq!(delete_agent_events(&pool, "local-1").await.unwrap(), 2);
    assert!(agent_events_after(&pool, "local-1", 0, 100)
        .await
        .unwrap()
        .is_empty());
    insert_agent_event(&pool, "local-1", Some("task-1"), 1, &text)
        .await
        .unwrap();
    assert_eq!(
        agent_events_after(&pool, "local-1", 0, 100)
            .await
            .unwrap()
            .len(),
        1
    );

    // Prune reclaims old rows by age like the other logs.
    let stats = prune(&pool, 30, 0, false).await.unwrap();
    assert_eq!(stats.agent_events_deleted, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn agent_session_workspace_provenance_round_trips() {
    let (dir, pool) = scratch_pool("agent-session-workspace").await;
    let now = Timestamp::now();
    let workspace = SessionWorkspace {
        kind: "git_worktree".to_string(),
        repo: PathBuf::from("/repo"),
        path: PathBuf::from("/worktrees/task-1"),
        branch: Some("favetto/task-1".to_string()),
        head: Some("deadbeef".to_string()),
        git_ref: Some("refs/favetto/session-workspaces/task-1".to_string()),
        base_cwd: Some(PathBuf::from("/repo")),
        rehydrated_at: None,
    };
    let mut session = AgentSessionRecord::loading("local-1", "opencode", "/worktrees/task-1", now);
    session.workspace = Some(workspace.clone());
    insert_agent_session(&pool, &session).await.unwrap();

    let got = get_agent_session(&pool, "local-1").await.unwrap().unwrap();
    assert_eq!(got.workspace, Some(workspace.clone()));

    // Rehydration marks the descriptor session-owned; the marker survives a
    // reopen together with the rest of the provenance.
    let rehydrated_at = now + time::Duration::minutes(5);
    let mut rehydrated = workspace;
    rehydrated.rehydrated_at = Some(rehydrated_at);
    assert!(
        set_agent_session_workspace(&pool, "local-1", Some(&rehydrated), rehydrated_at)
            .await
            .unwrap()
    );
    let listed = list_agent_sessions_with_workspace(&pool).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].workspace, Some(rehydrated.clone()));

    // Clearing the descriptor is explicit, not an accidental update to NULL.
    assert!(
        set_agent_session_workspace(&pool, "local-1", None, rehydrated_at)
            .await
            .unwrap()
    );
    assert!(list_agent_sessions_with_workspace(&pool)
        .await
        .unwrap()
        .is_empty());
    assert!(get_agent_session(&pool, "local-1")
        .await
        .unwrap()
        .unwrap()
        .workspace
        .is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrate_adds_agent_session_workspace_to_legacy_database() {
    let dir = std::env::temp_dir().join(format!(
        "favetto-legacy-agent-sessions-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();

    // A pre-workspace `agent_sessions` table; the additive migration must add
    // the column without losing the existing rows.
    sqlx::query(
        "CREATE TABLE agent_sessions (
            id TEXT PRIMARY KEY,
            agent TEXT NOT NULL,
            external_session_id TEXT,
            cwd TEXT NOT NULL,
            task_id TEXT,
            run_id TEXT,
            title TEXT,
            status TEXT NOT NULL,
            error TEXT,
            mcp_servers TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .unwrap();
    let now = ts_ms(Timestamp::now());
    sqlx::query(
        "INSERT INTO agent_sessions
            (id, agent, cwd, status, created_at, updated_at)
         VALUES ('legacy', 'opencode', '/work', 'ended', ?, ?)",
    )
    .bind(now)
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();

    migrate(&pool).await.unwrap();
    let got = get_agent_session(&pool, "legacy").await.unwrap().unwrap();
    assert_eq!(got.status, AgentSessionStatus::Ended);
    assert!(got.workspace.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn agent_session_updates_preserve_local_identity_and_created_at() {
    let (dir, pool) = scratch_pool("agent-session-update").await;
    let created_at = from_ms(1_700_000_000_000);
    let session = AgentSessionRecord::loading("local-1", "opencode", "/work", created_at);
    insert_agent_session(&pool, &session).await.unwrap();

    // Targeted setters cover the lifecycle transitions step 2 needs.
    let ready_at = created_at + time::Duration::seconds(1);
    assert!(
        set_agent_session_external_id(&pool, "local-1", "ses_acp_1", ready_at)
            .await
            .unwrap()
    );
    assert!(
        set_agent_session_title(&pool, "local-1", Some("New title"), ready_at)
            .await
            .unwrap()
    );
    assert!(
        set_agent_session_status(&pool, "local-1", AgentSessionStatus::Ready, None, ready_at)
            .await
            .unwrap()
    );

    let mut expected = session.clone();
    expected.external_session_id = Some("ses_acp_1".to_string());
    expected.title = Some("New title".to_string());
    expected.status = AgentSessionStatus::Ready;
    expected.updated_at = ready_at;
    assert_eq!(
        get_agent_session(&pool, "local-1").await.unwrap().unwrap(),
        expected
    );

    // A full update replaces mutable fields but never the local id or creation
    // time.
    let failed_at = created_at + time::Duration::seconds(2);
    expected.agent = "claude".to_string();
    expected.cwd = PathBuf::from("/work/other");
    expected.task_id = Some("task-9".to_string());
    expected.run_id = Some("run-9".to_string());
    expected.status = AgentSessionStatus::Failed;
    expected.error = Some("launch failed".to_string());
    expected.updated_at = failed_at;
    assert!(update_agent_session(&pool, &expected).await.unwrap());

    let got = get_agent_session(&pool, "local-1").await.unwrap().unwrap();
    assert_eq!(got, expected);
    assert_eq!(got.created_at, created_at, "created_at must be preserved");

    // Updating an unknown local id reports no match rather than inserting.
    let missing = AgentSessionRecord::loading("local-missing", "opencode", "/work", created_at);
    assert!(!update_agent_session(&pool, &missing).await.unwrap());
    assert!(get_agent_session(&pool, "local-missing")
        .await
        .unwrap()
        .is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn agent_external_ids_are_scoped_by_agent_and_may_be_absent() {
    let (dir, pool) = scratch_pool("agent-session-scoped").await;
    let now = from_ms(1_700_000_000_000);

    let mut opencode = AgentSessionRecord::loading("local-open", "opencode", "/work", now);
    opencode.external_session_id = Some("ses_shared".to_string());
    let mut claude = AgentSessionRecord::loading("local-claude", "claude", "/work", now);
    claude.external_session_id = Some("ses_shared".to_string());
    insert_agent_session(&pool, &opencode).await.unwrap();
    insert_agent_session(&pool, &claude).await.unwrap();

    // The same external id resolves to the record belonging to the requested
    // agent, not to whichever row happened to be inserted first.
    assert_eq!(
        get_agent_session_by_external(&pool, "opencode", "ses_shared")
            .await
            .unwrap()
            .unwrap()
            .id,
        "local-open"
    );
    assert_eq!(
        get_agent_session_by_external(&pool, "claude", "ses_shared")
            .await
            .unwrap()
            .unwrap()
            .id,
        "local-claude"
    );
    assert!(get_agent_session_by_external(&pool, "vibe", "ses_shared")
        .await
        .unwrap()
        .is_none());

    // Within one agent an external id still identifies one session.
    let mut duplicate = AgentSessionRecord::loading("local-dup", "opencode", "/work", now);
    duplicate.external_session_id = Some("ses_shared".to_string());
    assert!(
        insert_agent_session(&pool, &duplicate).await.is_err(),
        "external ids are unique per agent"
    );

    // A session without an external id yet is still durable, and any number of
    // such records can coexist.
    let a = AgentSessionRecord::loading("local-pending-a", "opencode", "/work", now);
    let b = AgentSessionRecord::loading("local-pending-b", "opencode", "/work", now);
    insert_agent_session(&pool, &a).await.unwrap();
    insert_agent_session(&pool, &b).await.unwrap();
    assert!(get_agent_session(&pool, "local-pending-a")
        .await
        .unwrap()
        .unwrap()
        .external_session_id
        .is_none());
    assert!(get_agent_session(&pool, "local-pending-b")
        .await
        .unwrap()
        .unwrap()
        .external_session_id
        .is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn list_agent_sessions_orders_by_most_recent_update() {
    let (dir, pool) = scratch_pool("agent-session-order").await;
    let base = from_ms(1_700_000_000_000);
    for (n, name) in ["first", "second", "third"].into_iter().enumerate() {
        let at = base + time::Duration::seconds(n as i64);
        let session = AgentSessionRecord::loading(format!("local-{name}"), "opencode", "/work", at);
        insert_agent_session(&pool, &session).await.unwrap();
    }

    // Newest update first, regardless of creation order.
    let ids: Vec<String> = list_agent_sessions(&pool, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(ids, vec!["local-third", "local-second", "local-first"]);

    // Touching the oldest record moves it to the front.
    let touched_at = base + time::Duration::seconds(10);
    assert!(set_agent_session_status(
        &pool,
        "local-first",
        AgentSessionStatus::Ready,
        None,
        touched_at
    )
    .await
    .unwrap());
    let ids: Vec<String> = list_agent_sessions(&pool, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(ids, vec!["local-first", "local-third", "local-second"]);

    // The limit keeps the same ordering.
    let limited = list_agent_sessions(&pool, 2).await.unwrap();
    assert_eq!(
        limited.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec!["local-first", "local-third"]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn list_agent_sessions_for_task_is_scoped_to_the_task() {
    let (dir, pool) = scratch_pool("agent-session-task-scope").await;
    let base = from_ms(1_700_000_000_000);
    let task_a = "task-a";
    let task_b = "task-b";

    let mut first = AgentSessionRecord::loading("local-first", "opencode", "/work", base);
    first.task_id = Some(task_a.to_string());
    insert_agent_session(&pool, &first).await.unwrap();

    let mut second = AgentSessionRecord::loading(
        "local-second",
        "opencode",
        "/work",
        base + time::Duration::seconds(1),
    );
    second.task_id = Some(task_a.to_string());
    insert_agent_session(&pool, &second).await.unwrap();

    let mut other = AgentSessionRecord::loading(
        "local-other",
        "opencode",
        "/work",
        base + time::Duration::seconds(2),
    );
    other.task_id = Some(task_b.to_string());
    insert_agent_session(&pool, &other).await.unwrap();

    let ids: Vec<String> = list_agent_sessions_for_task(&pool, task_a, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|session| session.id)
        .collect();
    assert_eq!(ids, vec!["local-second", "local-first"]);

    assert!(list_agent_sessions_for_task(&pool, "task-none", 10)
        .await
        .unwrap()
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn migrate_creates_agent_sessions_without_touching_existing_data() {
    let dir = std::env::temp_dir().join(format!(
        "favetto-agent-session-migrate-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();

    // A database from before durable agent sessions existed.
    sqlx::query(
        "CREATE TABLE tasks (
                id          TEXT PRIMARY KEY,
                name        TEXT NOT NULL,
                status      TEXT NOT NULL,
                input       TEXT NOT NULL,
                output      TEXT,
                dedupe_key  TEXT UNIQUE,
                created_at  INTEGER NOT NULL,
                started_at  INTEGER,
                finished_at INTEGER,
                error       TEXT,
                session_id  TEXT
            )",
    )
    .execute(&pool)
    .await
    .unwrap();
    let legacy_id = Uuid::new_v4();
    sqlx::query("INSERT INTO tasks (id, name, status, input, created_at) VALUES (?, 'legacy', 'succeeded', '{}', ?)")
        .bind(legacy_id.to_string())
        .bind(ts_ms(Timestamp::now()))
        .execute(&pool)
        .await
        .unwrap();

    // The additive migration runs twice without error and leaves task data
    // intact.
    migrate(&pool).await.unwrap();
    migrate(&pool).await.unwrap();

    assert!(get_task(&pool, legacy_id).await.unwrap().is_some());
    assert!(list_agent_sessions(&pool, 10).await.unwrap().is_empty());

    let created_at = from_ms(1_700_000_000_000);
    let session = AgentSessionRecord::loading("local-legacy", "opencode", "/work", created_at);
    insert_agent_session(&pool, &session).await.unwrap();
    assert_eq!(
        get_agent_session(&pool, "local-legacy")
            .await
            .unwrap()
            .unwrap(),
        session
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn mcp_servers_round_trip_without_secret_values() {
    let dir = std::env::temp_dir().join(format!(
        "favetto-mcp-db-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();
    migrate(&pool).await.unwrap();

    let now = from_ms(ts_ms(Timestamp::now()));
    let row = McpServerRow {
        name: "files".to_string(),
        transport: McpTransport::Stdio,
        command: Some("/bin/sh".to_string()),
        args: vec!["-c".to_string(), "true".to_string()],
        url: None,
        env: vec![McpSecret::new("TOKEN")],
        headers: Vec::new(),
        enabled: true,
        approved: true,
        fingerprint: "fingerprint".to_string(),
        source: McpSource::Manual,
        created_at: now,
        updated_at: now,
    };
    upsert_mcp_server(&pool, &row).await.unwrap();
    assert_eq!(get_mcp_server(&pool, "files").await.unwrap().unwrap(), row);

    // Upsert replaces the definition and keeps the original creation time.
    let later = now + time::Duration::seconds(30);
    let updated = McpServerRow {
        enabled: false,
        approved: false,
        updated_at: later,
        ..row.clone()
    };
    upsert_mcp_server(&pool, &updated).await.unwrap();
    let stored = list_mcp_servers(&pool).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert!(!stored[0].enabled);
    assert!(!stored[0].approved);
    assert_eq!(stored[0].created_at, now);

    assert!(delete_mcp_server(&pool, "files").await.unwrap());
    assert!(!delete_mcp_server(&pool, "files").await.unwrap());
    assert!(list_mcp_servers(&pool).await.unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn agent_session_mcp_selection_round_trips_and_defaults_none() {
    let dir = std::env::temp_dir().join(format!(
        "favetto-mcp-session-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pool = open(&dir.join("test.db")).await.unwrap();
    migrate(&pool).await.unwrap();

    let now = from_ms(ts_ms(Timestamp::now()));
    let mut record = AgentSessionRecord::loading("local-mcp", "opencode", "/work", now);
    record.mcp_servers = Some(vec!["files".to_string()]);
    insert_agent_session(&pool, &record).await.unwrap();
    assert_eq!(
        get_agent_session(&pool, "local-mcp")
            .await
            .unwrap()
            .unwrap(),
        record
    );

    // An explicit empty selection is distinct from a legacy NULL row.
    let mut empty = AgentSessionRecord::loading("local-empty", "opencode", "/work", now);
    empty.mcp_servers = Some(Vec::new());
    insert_agent_session(&pool, &empty).await.unwrap();
    let loaded = get_agent_session(&pool, "local-empty")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.mcp_servers, Some(Vec::new()));

    let legacy = AgentSessionRecord::loading("local-none", "opencode", "/work", now);
    insert_agent_session(&pool, &legacy).await.unwrap();
    let loaded = get_agent_session(&pool, "local-none")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.mcp_servers, None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn delete_task_cascades_runs_dependencies_worktrees_and_local_sessions() {
    let (dir, pool) = scratch_pool("delete-cascade").await;
    let now = Timestamp::now();

    let doomed = task_at(now, Some(now), None);
    let predecessor = task_at(now, Some(now), None);
    let dependent = task_at(now, Some(now), None);
    for task in [&doomed, &predecessor, &dependent] {
        upsert_task(&pool, task).await.unwrap();
    }

    let run = run_at(doomed.id, 1);
    insert_task_run(&pool, &run).await.unwrap();
    // The doomed task depends on `predecessor`, and `dependent` depends on it.
    insert_dependency(&pool, doomed.id, predecessor.id, now)
        .await
        .unwrap();
    insert_dependency(&pool, dependent.id, doomed.id, now)
        .await
        .unwrap();

    record_worktree(
        &pool,
        &WorktreeRecord {
            task_id: doomed.id,
            repo: dir.join("repo"),
            path: dir.join("worktree"),
            branch: "favetto/doomed-00000000".to_string(),
            created_at: now,
        },
    )
    .await
    .unwrap();

    let mut task_session = AgentSessionRecord::loading("local-task", "opencode", "/work", now);
    task_session.task_id = Some(doomed.id.to_string());
    insert_agent_session(&pool, &task_session).await.unwrap();
    let mut run_session = AgentSessionRecord::loading("local-run", "opencode", "/work", now);
    run_session.run_id = Some(run.id.to_string());
    insert_agent_session(&pool, &run_session).await.unwrap();
    let unrelated = AgentSessionRecord::loading("local-other", "opencode", "/work", now);
    insert_agent_session(&pool, &unrelated).await.unwrap();

    let outcome = delete_task(&pool, doomed.id).await.unwrap();
    assert!(outcome.deleted);
    assert_eq!(
        outcome.worktree.as_ref().map(|wt| wt.task_id),
        Some(doomed.id)
    );

    assert!(get_task(&pool, doomed.id).await.unwrap().is_none());
    assert!(list_task_runs(&pool, doomed.id).await.unwrap().is_empty());
    assert!(list_dependencies(&pool, doomed.id)
        .await
        .unwrap()
        .is_empty());
    assert!(
        list_dependencies(&pool, dependent.id)
            .await
            .unwrap()
            .is_empty(),
        "an edge where the deleted task is the predecessor is removed"
    );
    assert!(list_worktrees(&pool).await.unwrap().is_empty());
    assert!(get_agent_session(&pool, "local-task")
        .await
        .unwrap()
        .is_none());
    assert!(
        get_agent_session(&pool, "local-run")
            .await
            .unwrap()
            .is_none(),
        "a session linked only by run id is removed too"
    );
    assert!(
        get_agent_session(&pool, "local-other")
            .await
            .unwrap()
            .is_some(),
        "unrelated sessions survive"
    );
    // The neighbouring tasks and the predecessor edge are untouched.
    assert!(get_task(&pool, predecessor.id).await.unwrap().is_some());
    assert!(get_task(&pool, dependent.id).await.unwrap().is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn delete_task_refuses_non_terminal_rows_and_is_idempotent_for_missing_ids() {
    let (dir, pool) = scratch_pool("delete-guard").await;
    let now = Timestamp::now();

    for status in [
        TaskStatus::Pending,
        TaskStatus::Running,
        TaskStatus::AwaitingInput,
    ] {
        let mut task = task_at(now, None, None);
        task.status = status;
        upsert_task(&pool, &task).await.unwrap();
        let run = run_at(task.id, 1);
        insert_task_run(&pool, &run).await.unwrap();

        let outcome = delete_task(&pool, task.id).await.unwrap();
        assert!(!outcome.deleted, "{status:?} must not be deleted");
        assert!(outcome.worktree.is_none());
        assert!(get_task(&pool, task.id).await.unwrap().is_some());
        assert_eq!(list_task_runs(&pool, task.id).await.unwrap().len(), 1);
    }

    let missing = Uuid::new_v4();
    let outcome = delete_task(&pool, missing).await.unwrap();
    assert!(!outcome.deleted);
    assert!(outcome.worktree.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Distributed execution tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn worker_registration_and_capacity() {
    let (dir, pool) = scratch_pool("worker-reg").await;

    let labels = std::collections::BTreeMap::from([("region".to_string(), "us-east".to_string())]);
    let agents = std::collections::BTreeMap::from([(
        "opencode".to_string(),
        favetto_core::worker::WorkerAgentInfo {
            command: "opencode".to_string(),
            args: vec!["acp".to_string()],
            version: Some("1.0.0".to_string()),
            catalog_fingerprint: None,
        },
    )]);

    let worker_id = register_worker(&pool, "worker-01", 1, 10, &labels, &agents)
        .await
        .unwrap();

    let worker = get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.name, "worker-01");
    assert_eq!(worker.slots, 10);
    assert_eq!(worker.free_slots, 10);
    assert_eq!(worker.status, "connected");
    assert_eq!(
        worker.labels.get("region").map(|s| s.as_str()),
        Some("us-east")
    );
    assert!(worker.agents.contains_key("opencode"));

    // Update capacity.
    update_worker_capacity(&pool, worker_id, 5).await.unwrap();
    let worker = get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.free_slots, 5);

    // Re-registering the same name returns the same id.
    let worker_id2 = register_worker(&pool, "worker-01", 1, 10, &labels, &agents)
        .await
        .unwrap();
    assert_eq!(worker_id, worker_id2);

    // Mark lost.
    mark_worker_lost(&pool, worker_id).await.unwrap();
    let worker = get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.status, "lost");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn worker_token_enroll_verify_revoke() {
    let (dir, pool) = scratch_pool("worker-token").await;

    let token = enroll_worker_token(&pool, "worker-01").await.unwrap();
    assert!(!token.is_empty());

    // Verify the token.
    let name = verify_worker_token(&pool, &token).await.unwrap();
    assert_eq!(name.as_deref(), Some("worker-01"));

    // Wrong token fails.
    let name = verify_worker_token(&pool, "wrong-token").await.unwrap();
    assert!(name.is_none());

    // Revoke.
    let revoked = revoke_worker_token(&pool, "worker-01").await.unwrap();
    assert!(revoked);

    // Revoked token no longer verifies.
    let name = verify_worker_token(&pool, &token).await.unwrap();
    assert!(name.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn lease_next_task_claims_and_fences() {
    let (dir, pool) = scratch_pool("lease-claim").await;

    // Register a worker.
    let labels = std::collections::BTreeMap::new();
    let agents = std::collections::BTreeMap::new();
    let worker_id = register_worker(&pool, "worker-01", 1, 10, &labels, &agents)
        .await
        .unwrap();

    // Insert a pending task.
    let mut task = task_at(Timestamp::now(), None, None);
    task.status = TaskStatus::Pending;
    task.started_at = None;
    insert_task(&pool, &task).await.unwrap();

    // Lease it.
    let ttl = time::Duration::seconds(30);
    let leased = lease_next_task(&pool, worker_id, ttl, None)
        .await
        .unwrap()
        .expect("should lease the pending task");

    assert_eq!(leased.task.id, task.id);
    assert_eq!(leased.worker_id, worker_id);
    assert_eq!(leased.task.status, TaskStatus::Running);

    // The worker's free slots decremented.
    let worker = get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.free_slots, 9);

    // No more pending tasks.
    let leased2 = lease_next_task(&pool, worker_id, ttl, None).await.unwrap();
    assert!(leased2.is_none());

    // Settle the lease.
    let output = serde_json::json!({"result": "ok"});
    let settled = settle_lease(
        &pool,
        leased.lease_id,
        worker_id,
        leased.run.id,
        &output,
        Some("session-1"),
        Some("Test Session"),
        Some(0),
        None,
    )
    .await
    .unwrap();
    assert!(settled);

    // Task is now succeeded.
    let task = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Succeeded);

    // Worker's slot returned.
    let worker = get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.free_slots, 10);

    // Late settlement from a stale worker is rejected.
    let settled_stale = settle_lease(
        &pool,
        leased.lease_id,
        worker_id,
        leased.run.id,
        &output,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(!settled_stale, "stale settlement must be rejected");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn lease_expiry_and_reap() {
    let (dir, pool) = scratch_pool("lease-reap").await;

    let labels = std::collections::BTreeMap::new();
    let agents = std::collections::BTreeMap::new();
    let worker_id = register_worker(&pool, "worker-01", 1, 10, &labels, &agents)
        .await
        .unwrap();

    let mut task = task_at(Timestamp::now(), None, None);
    task.status = TaskStatus::Pending;
    task.started_at = None;
    insert_task(&pool, &task).await.unwrap();

    // Lease with a very short TTL.
    let ttl = time::Duration::milliseconds(1);
    let leased = lease_next_task(&pool, worker_id, ttl, None)
        .await
        .unwrap()
        .expect("should lease");

    // Wait for expiry.
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    // Find expired leases.
    let expired = find_expired_leases(&pool).await.unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].0, leased.lease_id);

    // Reap it.
    let reaped = reap_lease(&pool, leased.lease_id, worker_id, leased.run.id, task.id)
        .await
        .unwrap();
    assert!(reaped);

    // Task is back to pending.
    let task = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Pending);

    // Worker's slot returned.
    let worker = get_worker(&pool, worker_id).await.unwrap().unwrap();
    assert_eq!(worker.free_slots, 10);

    // Reaping again is a no-op (idempotent).
    let reaped2 = reap_lease(&pool, leased.lease_id, worker_id, leased.run.id, task.id)
        .await
        .unwrap();
    assert!(!reaped2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn lease_renewal_extends_expiry() {
    let (dir, pool) = scratch_pool("lease-renew").await;

    let labels = std::collections::BTreeMap::new();
    let agents = std::collections::BTreeMap::new();
    let worker_id = register_worker(&pool, "worker-01", 1, 10, &labels, &agents)
        .await
        .unwrap();

    let mut task = task_at(Timestamp::now(), None, None);
    task.status = TaskStatus::Pending;
    task.started_at = None;
    insert_task(&pool, &task).await.unwrap();

    let ttl = time::Duration::milliseconds(50);
    let leased = lease_next_task(&pool, worker_id, ttl, None)
        .await
        .unwrap()
        .expect("should lease");

    // Renew the lease.
    let renewed = renew_lease(
        &pool,
        leased.lease_id,
        worker_id,
        time::Duration::seconds(30),
    )
    .await
    .unwrap();
    assert!(renewed);

    // The lease should not be expired anymore.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let expired = find_expired_leases(&pool).await.unwrap();
    assert!(expired.is_empty(), "renewed lease should not be expired");

    // Renewing with the wrong worker id fails.
    let wrong_worker = Uuid::new_v4();
    let renewed_wrong = renew_lease(
        &pool,
        leased.lease_id,
        wrong_worker,
        time::Duration::seconds(30),
    )
    .await
    .unwrap();
    assert!(!renewed_wrong);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn fail_lease_marks_task_failed() {
    let (dir, pool) = scratch_pool("lease-fail").await;

    let labels = std::collections::BTreeMap::new();
    let agents = std::collections::BTreeMap::new();
    let worker_id = register_worker(&pool, "worker-01", 1, 10, &labels, &agents)
        .await
        .unwrap();

    let mut task = task_at(Timestamp::now(), None, None);
    task.status = TaskStatus::Pending;
    task.started_at = None;
    insert_task(&pool, &task).await.unwrap();

    let ttl = time::Duration::seconds(30);
    let leased = lease_next_task(&pool, worker_id, ttl, None)
        .await
        .unwrap()
        .expect("should lease");

    let failure = Failure::new(FailureKind::Agent, "agent crashed");
    let settled = fail_lease(
        &pool,
        leased.lease_id,
        worker_id,
        leased.run.id,
        &failure,
        Some(&serde_json::json!({"partial": true})),
        Some("session-1"),
        Some(1),
        None,
    )
    .await
    .unwrap();
    assert!(settled);

    let task = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Failed);
    assert_eq!(task.error.as_deref(), Some("agent crashed"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancel_lease_returns_worker_id() {
    let (dir, pool) = scratch_pool("lease-cancel").await;

    let labels = std::collections::BTreeMap::new();
    let agents = std::collections::BTreeMap::new();
    let worker_id = register_worker(&pool, "worker-01", 1, 10, &labels, &agents)
        .await
        .unwrap();

    let mut task = task_at(Timestamp::now(), None, None);
    task.status = TaskStatus::Pending;
    task.started_at = None;
    insert_task(&pool, &task).await.unwrap();

    let ttl = time::Duration::seconds(30);
    let leased = lease_next_task(&pool, worker_id, ttl, None)
        .await
        .unwrap()
        .expect("should lease");

    let cancelled_worker = cancel_lease(&pool, leased.lease_id, leased.run.id)
        .await
        .unwrap();
    assert_eq!(cancelled_worker, Some(worker_id));

    let task = get_task(&pool, task.id).await.unwrap().unwrap();
    assert_eq!(task.status, TaskStatus::Cancelled);

    // Cancelling again returns None.
    let cancelled2 = cancel_lease(&pool, leased.lease_id, leased.run.id)
        .await
        .unwrap();
    assert!(cancelled2.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn artifact_insert_and_list() {
    let (dir, pool) = scratch_pool("artifacts").await;

    let task_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();

    let manifest = favetto_core::worker::ArtifactManifest {
        kind: "bundle".to_string(),
        path_or_ref: "artifacts/bundle.git".to_string(),
        sha256: Some("abc123".to_string()),
        size_bytes: Some(1024),
    };

    let info = insert_artifact(&pool, task_id, run_id, &manifest)
        .await
        .unwrap();
    assert_eq!(info.task_id, task_id);
    assert_eq!(info.run_id, run_id);
    assert_eq!(info.kind, "bundle");

    let artifacts = list_artifacts_for_task(&pool, task_id).await.unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].kind, "bundle");
    assert_eq!(artifacts[0].sha256.as_deref(), Some("abc123"));

    let _ = std::fs::remove_dir_all(&dir);
}
