//! Command-line interface for the `favetto` binary.
//!
//! Single binary, many subcommands. Settings resolve from CLI flags first, then the
//! global config (`~/.config/favetto/config.toml`), then built-in defaults.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

pub use favetto_core::paths::{
    default_config_path, default_data_dir, default_tasks_dir, default_token_path,
};
pub use favetto_tui::TuiArgs;

/// favetto — LLM-driven agent orchestrator (daemon + remote TUI).
#[derive(Parser)]
#[command(name = "favetto", version, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the favetto daemon (event bus, API server, scheduler, executor).
    Daemon(DaemonArgs),
    /// Attach the TUI to a running daemon (local Unix socket or remote WebSocket).
    Tui(TuiArgs),
    /// Print a short-lived pairing code for remote TUI attachment.
    Pair(PairArgs),
    /// Manage username/password login accounts.
    User(UserArgs),
    /// Rotate the bearer token.
    TokenRotate(TokenRotateArgs),
    /// Validate a task-definition file without starting a daemon.
    Validate(ValidateArgs),
    /// Run a distributed worker that dials out to a favetto daemon.
    Worker(WorkerArgs),
    /// Manage worker enrollment tokens.
    WorkerToken(WorkerTokenArgs),
    /// Inspect registered workers on a running daemon.
    Workers(WorkersArgs),
    /// Internal: regenerate the generated documentation reference.
    #[command(name = "__doc", hide = true)]
    Doc(DocArgs),
    /// Internal: exec an agent process with a parent-death signal (spawned by the daemon).
    #[command(name = "__agent-exec", hide = true)]
    InternalAgentExec {
        /// The agent command and its arguments (after `--`).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
}

#[derive(Args)]
pub struct DaemonArgs {
    /// Path to the config file (default `~/.config/favetto/config.toml`).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Path to the Unix domain socket for local TUI attach.
    #[arg(long)]
    pub socket: Option<PathBuf>,
    /// TCP listen address for the WebSocket API (loopback by default).
    #[arg(long)]
    pub listen: Option<String>,
    /// Directory for SQLite + token (default `~/.local/share/favetto`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    /// Directory of task-definition `.md` files (the task catalog)
    /// (default `~/.config/favetto/tasks`).
    #[arg(long)]
    pub tasks_dir: Option<PathBuf>,
}

/// Hidden generator: regenerate `docs/reference/{config,cli,events,remote-api}.md`
/// and `docs/public/favetto-schema.json` from the source of truth.
#[derive(Args)]
pub struct DocArgs {
    /// Output docs directory (defaults to `<repo>/docs`).
    #[arg(long)]
    pub docs_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct PairArgs {
    /// Daemon HTTP base URL (e.g. http://127.0.0.1:7878).
    #[arg(long, default_value = "http://127.0.0.1:7878")]
    pub url: String,
    /// Bearer token file to authenticate `POST /pair/generate`
    /// (defaults to `<data_dir>/token`).
    #[arg(long)]
    pub token_file: Option<PathBuf>,
}

/// `favetto user`: manage the daemon's username/password accounts.
#[derive(Args)]
pub struct UserArgs {
    #[command(subcommand)]
    pub command: UserCommand,
}

#[derive(Subcommand)]
pub enum UserCommand {
    /// Create a user (or reset an existing user's password).
    Add(UserAddArgs),
    /// Change a user's password.
    Passwd(UserAddArgs),
    /// List configured users.
    List(UserListArgs),
    /// Remove a user.
    Remove(UserRemoveArgs),
}

#[derive(Args)]
pub struct UserAddArgs {
    /// Username.
    pub name: String,
    /// Directory for the SQLite database (default `~/.local/share/favetto`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct UserListArgs {
    /// Directory for the SQLite database (default `~/.local/share/favetto`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct UserRemoveArgs {
    /// Username.
    pub name: String,
    /// Directory for the SQLite database (default `~/.local/share/favetto`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct TokenRotateArgs {
    /// Directory for the token file.
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct ValidateArgs {
    /// Path to a task `.md` file. Reads the definition from stdin when omitted.
    pub file: Option<PathBuf>,
    /// Task identity to validate under; defaults to the file stem.
    #[arg(long)]
    pub name: Option<String>,
}

/// `favetto worker`: run a distributed worker that dials out to a daemon.
#[derive(Args)]
pub struct WorkerArgs {
    /// Path to the config file (default `~/.config/favetto/config.toml`).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Daemon worker endpoint URL (e.g. `wss://favetto.example.com/worker`).
    #[arg(long)]
    pub control: Option<String>,
    /// Stable worker name (default: hostname).
    #[arg(long)]
    pub name: Option<String>,
    /// Maximum concurrent ACP processes.
    #[arg(long)]
    pub slots: Option<u32>,
    /// Scheduling labels as `key=value` pairs.
    #[arg(long = "label", value_parser = parse_key_value)]
    pub labels: Vec<(String, String)>,
    /// Directory for per-run worktrees/checkouts.
    #[arg(long)]
    pub work_dir: Option<PathBuf>,
    /// Directory for bare repo mirrors.
    #[arg(long)]
    pub cache_dir: Option<PathBuf>,
    /// Directory for the local event/outcome spool.
    #[arg(long)]
    pub spool_dir: Option<PathBuf>,
    /// Path to the worker credential file (mode 0600).
    #[arg(long)]
    pub token_file: Option<PathBuf>,
}

/// `favetto worker token`: enroll, issue, or revoke worker credentials.
#[derive(Args)]
pub struct WorkerTokenArgs {
    #[command(subcommand)]
    pub command: WorkerTokenCommand,
}

#[derive(Subcommand)]
pub enum WorkerTokenCommand {
    /// Enroll a new worker and issue its credential.
    Enroll(WorkerTokenEnrollArgs),
    /// Revoke a worker's credential.
    Revoke(WorkerTokenRevokeArgs),
    /// List issued worker credentials.
    List(WorkerTokenListArgs),
}

#[derive(Args)]
pub struct WorkerTokenEnrollArgs {
    /// Worker name to enroll.
    pub name: String,
    /// Directory for the SQLite database (default `~/.local/share/favetto`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct WorkerTokenRevokeArgs {
    /// Worker name whose credential to revoke.
    pub name: String,
    /// Directory for the SQLite database (default `~/.local/share/favetto`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct WorkerTokenListArgs {
    /// Directory for the SQLite database (default `~/.local/share/favetto`).
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

/// `favetto workers`: inspect registered workers on a running daemon.
#[derive(Args)]
pub struct WorkersArgs {
    #[command(subcommand)]
    pub command: WorkersCommand,
}

#[derive(Subcommand)]
pub enum WorkersCommand {
    /// List registered workers.
    List(WorkersListArgs),
    /// Request a worker to drain (stop accepting new leases).
    Drain(WorkersDrainArgs),
}

#[derive(Args)]
pub struct WorkersListArgs {
    /// Daemon HTTP base URL (e.g. http://127.0.0.1:7878).
    #[arg(long, default_value = "http://127.0.0.1:7878")]
    pub url: String,
    /// Bearer token file (defaults to `<data_dir>/token`).
    #[arg(long)]
    pub token_file: Option<PathBuf>,
}

#[derive(Args)]
pub struct WorkersDrainArgs {
    /// Worker name or id to drain.
    pub worker: String,
    /// Daemon HTTP base URL (e.g. http://127.0.0.1:7878).
    #[arg(long, default_value = "http://127.0.0.1:7878")]
    pub url: String,
    /// Bearer token file (defaults to `<data_dir>/token`).
    #[arg(long)]
    pub token_file: Option<PathBuf>,
}

fn parse_key_value(s: &str) -> Result<(String, String), String> {
    let (key, value) = s
        .split_once('=')
        .ok_or_else(|| format!("expected key=value, got `{s}`"))?;
    Ok((key.to_string(), value.to_string()))
}
