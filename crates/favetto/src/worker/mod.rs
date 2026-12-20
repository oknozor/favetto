//! Worker runtime: the `favetto worker` subcommand.
//!
//! A worker dials out to the daemon over an authenticated WebSocket, registers
//! its identity and capacity, accepts leases, prepares isolated git
//! workspaces, runs ACP agents, streams events, and settles runs.
//!
//! See `DISTRIBUTED_EXECUTION_PLAN.md` §3 for the architecture.

pub mod connection;
pub mod runner;
pub mod spool;
pub mod workspace;

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Context;
use tracing::info;

use favetto_core::config::FavettoConfig;

use crate::cli::WorkerArgs;

/// Resolved worker configuration (CLI flags > config file > defaults).
#[derive(Debug, Clone)]
pub struct ResolvedWorkerConfig {
    pub name: String,
    pub control_url: String,
    pub token_file: PathBuf,
    pub slots: u32,
    pub work_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub spool_dir: PathBuf,
    pub labels: BTreeMap<String, String>,
    pub config: FavettoConfig,
}

/// Resolve worker settings from CLI args + config file.
pub fn resolve_config(args: &WorkerArgs) -> anyhow::Result<ResolvedWorkerConfig> {
    let config_path = args
        .config
        .clone()
        .unwrap_or_else(crate::cli::default_config_path);
    let config = FavettoConfig::load_from(&config_path).context("failed to load config")?;

    let ws = &config.worker;

    let name = args
        .name
        .clone()
        .or_else(|| ws.name.clone())
        .unwrap_or_else(|| {
            hostname::get()
                .ok()
                .and_then(|h| h.into_string().ok())
                .unwrap_or_else(|| "worker".to_string())
        });

    let control_url = args
        .control
        .clone()
        .or_else(|| ws.control_url.clone())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "worker control URL is required: pass --control or set [worker].control_url"
            )
        })?;

    let token_file = args
        .token_file
        .clone()
        .or_else(|| ws.token_file.clone())
        .unwrap_or_else(|| crate::cli::default_data_dir().join("worker-token"));

    let mut labels = ws.labels.clone();
    for (k, v) in &args.labels {
        labels.insert(k.clone(), v.clone());
    }

    Ok(ResolvedWorkerConfig {
        name,
        control_url,
        token_file: crate::paths::expand_tilde(token_file),
        slots: args.slots.unwrap_or(ws.slots),
        work_dir: crate::paths::expand_tilde(
            args.work_dir.clone().unwrap_or_else(|| ws.work_dir.clone()),
        ),
        cache_dir: crate::paths::expand_tilde(
            args.cache_dir
                .clone()
                .unwrap_or_else(|| ws.cache_dir.clone()),
        ),
        spool_dir: crate::paths::expand_tilde(
            args.spool_dir
                .clone()
                .unwrap_or_else(|| ws.spool_dir.clone()),
        ),
        labels,
        config,
    })
}

/// Entry point for `favetto worker`.
pub async fn run(args: WorkerArgs) -> anyhow::Result<()> {
    let config = resolve_config(&args)?;

    // Check that distributed mode is enabled on the daemon side. The worker
    // itself can always run; the daemon decides whether to accept it.
    info!(
        name = %config.name,
        control = %config.control_url,
        slots = config.slots,
        "starting favetto worker"
    );

    connection::run_worker(config).await
}
