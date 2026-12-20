//! The `daemon` subcommand: wire up persistence, the event bus, the scheduler,
//! the executor, and transports, then run until a shutdown signal arrives.

use std::path::PathBuf;
use std::sync::Arc;

use axum::routing::get;
use axum::Router;
use favetto_core::auth::Token;

use crate::cli::DaemonArgs;
use crate::config::FavettoConfig;
use crate::state::{State, StateInit};
use crate::{db, event_bus, transport};

pub async fn run(args: DaemonArgs) -> anyhow::Result<()> {
    // Load config (CLI --config, then ~/.config/favetto/config.toml).
    let config_path = args
        .config
        .clone()
        .unwrap_or_else(crate::cli::default_config_path);
    let config = match FavettoConfig::load_from(&config_path) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, path = %config_path.display(), "failed to load config; using defaults");
            FavettoConfig::default()
        }
    };
    let config = Arc::new(config);

    // Resolve settings: CLI flag > config > default. The config is loaded once up
    // front and shared immutably from here on.
    let data_dir = crate::paths::expand_tilde({
        args.data_dir
            .clone()
            .or_else(|| config.daemon.data_dir.clone())
            .unwrap_or_else(crate::cli::default_data_dir)
    });
    let socket = {
        args.socket
            .clone()
            .or_else(|| config.daemon.socket.clone())
            .unwrap_or_else(|| PathBuf::from("/tmp/favetto.sock"))
    };
    let listen = {
        args.listen
            .clone()
            .or_else(|| config.daemon.listen.clone())
            .unwrap_or_else(|| "127.0.0.1:7878".to_string())
    };
    let tasks_dir = crate::paths::expand_tilde({
        args.tasks_dir
            .clone()
            .or_else(|| config.daemon.tasks_dir.clone())
            .unwrap_or_else(crate::cli::default_tasks_dir)
    });
    tokio::fs::create_dir_all(&data_dir).await?;
    // Create the catalog root so the watcher targets it directly (otherwise it
    // would watch the nearest existing ancestor — e.g. all of `~/.config`).
    tokio::fs::create_dir_all(&tasks_dir).await?;

    let db_path = data_dir.join("favetto.db");
    let token_path = data_dir.join("token");

    let pool = db::open(&db_path).await?;
    db::migrate(&pool).await?;

    // Bounded growth: run one retention pass at startup. Never fatal.
    let retention = config.daemon.retention.clone();
    match db::prune(&pool, retention.days, retention.min_tasks, retention.vacuum).await {
        Ok(stats) if stats != db::PruneStats::default() => {
            tracing::info!(?stats, "pruned database")
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "database prune failed"),
    }

    let token = Token::load_or_create(&token_path)?;
    tracing::info!(
        data_dir = %data_dir.display(),
        "database at {}, token at {}",
        db_path.display(),
        token_path.display()
    );

    let bus = event_bus::EventBus::new(1024);
    // The catalog is assembled from the global tasks dir plus every known repo's
    // `.favetto/tasks/` once the registry is loaded below.
    let catalog = Arc::new(parking_lot::RwLock::new(Vec::new()));
    let mut agents = crate::agents::AgentManager::new();
    // Resolve every configured agent before wiring state: an unknown `type`
    // fails startup rather than the first launch.
    let registry = crate::agents::AgentRegistry::from_config(&config)?;
    // Resolve `[git]` (global + per-agent) and materialize any generated scripts
    // once, so a malformed section fails startup like an unknown agent type.
    agents.configure_git(&config, data_dir.clone())?;
    let scheduler = crate::scheduler::Scheduler::new().await?;

    let state = Arc::new(State::new(StateInit {
        db: pool,
        bus,
        token,
        agents,
        registry,
        config,
        config_path: config_path.clone(),
        data_dir: data_dir.clone(),
        tasks_dir,
        catalog,
        scheduler,
    }));

    // Seed the persisted known-repos registry from `[repos].known`, load it, and
    // resolve the active repo (config value only applies when the DB has none).
    crate::repos::seed_from_config(&state, &state.config).await;
    crate::repos::refresh(&state).await?;

    // Load the MCP registry seed and its `0600` literal secrets. Config seeds
    // are idempotent and never overwrite app-managed edits.
    state.mcp.write().load_secrets();
    crate::mcp::seed_from_config(&state, &state.config).await;
    crate::mcp::refresh(&state).await?;

    // Discover `[repos].base_dir` children before resolving the active repo, so a
    // vanished active repo is cleared and falls back to the global catalog.
    *state.active_repo.write() = db::get_active_repo(&state.db).await?;
    if let Err(e) = crate::repos::rediscover(&state).await {
        tracing::warn!(error = %e, "repo scan failed");
    }
    let mut active = state.active_repo.read().clone();
    if active.is_none() {
        if let Some(name) = &state.config.repos.active {
            if state.repos.read().iter().any(|repo| &repo.name == name) {
                db::set_active_repo(&state.db, Some(name)).await?;
                active = Some(name.clone());
            }
        }
    }
    *state.active_repo.write() = active;

    // Assemble the catalog (global + every repo).
    {
        let defs = crate::repos::load_all(&state, &[]);
        *state.catalog.write() = defs;
    }

    // Materialize the catalog graph once at startup so `<data_dir>/workflow.dot`
    // exists even before the first catalog change.
    if let Err(e) = crate::workflow::regenerate(&state.catalog.read(), &state.data_dir) {
        tracing::warn!(error = %e, "failed to write workflow.dot");
    }

    // Reconcile state left by a previous instance before anything consumes the
    // queue: interrupted runs become `interrupted`, stale tasks follow
    // `[executor].stale_run`, and pending tasks whose catalog definition vanished
    // are failed. Idempotent; never fatal.
    match crate::executor::reconcile(&state).await {
        Ok(report) if report != crate::executor::ReconcileReport::default() => {
            tracing::info!(?report, "reconciled interrupted runs")
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "startup reconcile failed"),
    }

    // Start the scheduler and executor, then register catalog schedules
    // (recurring tasks) with the scheduler.
    crate::scheduler::start(&state).await?;
    crate::executor::spawn(state.clone());
    crate::scheduler::reconcile_catalog_schedules(&state).await?;

    // Start distributed execution infrastructure when enabled.
    if state.config.distributed.enabled {
        // Reconcile orphaned leases from a previous daemon lifetime.
        match crate::distributed::lease::reconcile_on_startup(&state).await {
            Ok(n) if n > 0 => {
                tracing::info!(reconciled = n, "reconciled orphaned distributed leases");
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "distributed lease reconciliation failed"),
        }

        // Start the lease reaper.
        let lease_config = crate::distributed::lease::LeaseManagerConfig {
            lease_ttl: time::Duration::milliseconds(state.config.distributed.lease_ttl_ms as i64),
            sweep_interval: std::time::Duration::from_millis(
                state.config.distributed.sweep_interval_ms,
            ),
        };
        let lease_manager =
            crate::distributed::lease::LeaseManager::new(state.clone(), lease_config);
        lease_manager.start_reaper();
        tracing::info!("distributed execution enabled: lease reaper started");
    }

    // Re-estimate historical runs that stored a false zero from an adapter that
    // reports `cost.amount = 0` while sending real token totals. The catalog is
    // fetched once (cached process-wide) and a failure leaves the rows untouched.
    {
        let pool = state.db.clone();
        tokio::spawn(async move {
            if !crate::pricing::warm().await {
                return;
            }
            match db::backfill_run_costs(&pool, |model| model.and_then(crate::pricing::lookup))
                .await
            {
                Ok(report) if report.updated > 0 => {
                    tracing::info!(?report, "re-estimated historical run costs")
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(error = %error, "historical cost backfill failed"),
            }
        });
    }

    // Reclaim worktrees left by finished tasks once at startup. Never fatal.
    match crate::executor::prune_worktrees(&state).await {
        Ok(stats) if stats != crate::executor::WorktreePruneStats::default() => {
            tracing::info!(?stats, "pruned worktrees");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "worktree prune failed"),
    }

    // Re-run retention every six hours so a long-lived daemon stays bounded.
    if retention.days > 0 {
        let pool = state.db.clone();
        let retention = retention.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(6 * 60 * 60));
            tick.tick().await; // consume the immediate first tick
            loop {
                tick.tick().await;
                if let Err(e) =
                    db::prune(&pool, retention.days, retention.min_tasks, retention.vacuum).await
                {
                    tracing::warn!(error = %e, "periodic database prune failed");
                }
            }
        });
    }

    // Re-run the worktree sweep every six hours as well.
    if state.config.executor.worktree {
        let state = state.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(6 * 60 * 60));
            tick.tick().await; // consume the immediate first tick
            loop {
                tick.tick().await;
                if let Err(e) = crate::executor::prune_worktrees(&state).await {
                    tracing::warn!(error = %e, "periodic worktree prune failed");
                }
            }
        });
    }

    // Reload the catalog when task files change on disk. A missing tasks dir
    // degrades gracefully: the rest of the daemon still runs.
    if let Err(e) = crate::catalog_watch::spawn(state.clone()) {
        tracing::warn!(error = %e, dir = %state.tasks_dir.display(), "failed to watch task catalog");
    }

    // Watch the active repository's checkout and git metadata. A watcher setup
    // failure degrades gracefully to manual refresh / reconnect.
    if let Err(e) = crate::repo_watch::spawn(state.clone()) {
        tracing::warn!(error = %e, "failed to watch the active repository");
    }

    let unix_state = state.clone();
    let unix_task = tokio::spawn(async move { transport::serve_unix(&socket, unix_state).await });

    // Initialize OAuth client if enabled.
    let oauth_enabled = crate::oauth::initialize_oauth_client(&state).await;

    let app = http_app(&state, oauth_enabled);
    let http_task = tokio::spawn(async move { transport::serve_http(&listen, app).await });

    tracing::info!("daemon started (ctrl-c or SIGTERM to stop)");

    tokio::select! {
        signal = shutdown_signal() => {
            tracing::info!(signal, "shutdown signal received");
        }
        r = unix_task => {
            r??;
        }
        r = http_task => {
            r??;
        }
    }

    tracing::info!("daemon stopped");
    Ok(())
}

/// Wait for a process stop request: SIGINT (Ctrl+C) or, on Unix, SIGTERM
/// (`systemctl stop`). Returns the name of the signal that fired.
///
/// A missing or failed signal handler must not panic (the crate denies
/// `unwrap_used`/`expect_used` in its non-test build): fall back to Ctrl+C, or
/// wait forever when even that cannot be installed.
async fn shutdown_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    sig = ctrl_c() => sig,
                    _ = sigterm.recv() => "SIGTERM",
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to install SIGTERM handler; waiting for Ctrl+C");
                ctrl_c().await
            }
        }
    }
    #[cfg(not(unix))]
    {
        ctrl_c().await
    }
}

/// Await Ctrl+C, tolerating a failed handler install by waiting forever.
async fn ctrl_c() -> &'static str {
    match tokio::signal::ctrl_c().await {
        Ok(()) => "SIGINT",
        Err(e) => {
            tracing::warn!(error = %e, "failed to listen for Ctrl+C");
            std::future::pending::<&'static str>().await
        }
    }
}

/// Assemble the daemon's HTTP/WebSocket router.
pub(crate) fn http_app(state: &Arc<State>, oauth_enabled: bool) -> Router {
    let mut app = Router::new()
        .merge(transport::routes())
        .route("/events", get(crate::server::events_handler))
        .route("/metrics", get(crate::metrics::metrics_handler))
        .merge(crate::auth::routes())
        .merge(crate::pair::routes());

    // Mount OAuth routes when enabled.
    if oauth_enabled {
        app = app.merge(crate::oauth::routes());
    }

    // Mount the /worker endpoint only when distributed mode is enabled.
    if state.config.distributed.enabled {
        app.route(
            "/worker",
            get(crate::distributed::worker_server::handle_worker_ws),
        )
        .route(
            "/artifacts/{task_id}/{run_id}/{kind}",
            axum::routing::post(crate::distributed::artifacts::upload_artifact),
        )
        .route(
            "/artifacts/{task_id}/{run_id}/{artifact_id}",
            get(crate::distributed::artifacts::download_artifact),
        )
        .with_state(state.clone())
    } else {
        app.with_state(state.clone())
    }
}
