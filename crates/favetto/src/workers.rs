//! `favetto workers`: inspect and manage registered workers on a daemon.

use crate::cli::{WorkersArgs, WorkersCommand};

pub async fn run(args: WorkersArgs) -> anyhow::Result<()> {
    match args.command {
        WorkersCommand::List(_list) => {
            // TODO: Call workers.list RPC on the daemon.
            println!("workers list — not yet implemented (requires daemon RPC)");
            Ok(())
        }
        WorkersCommand::Drain(drain) => {
            // TODO: Call workers.drain RPC on the daemon.
            println!(
                "workers drain {} — not yet implemented (requires daemon RPC)",
                drain.worker
            );
            Ok(())
        }
    }
}
