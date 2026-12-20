//! `favetto worker token`: enroll, revoke, and list worker credentials.

use crate::cli::{WorkerTokenArgs, WorkerTokenCommand};

pub async fn run(args: WorkerTokenArgs) -> anyhow::Result<()> {
    match args.command {
        WorkerTokenCommand::Enroll(enroll) => {
            let data_dir = crate::paths::expand_tilde(
                enroll
                    .data_dir
                    .unwrap_or_else(crate::cli::default_data_dir),
            );
            let db_path = data_dir.join("favetto.db");
            let pool = crate::db::open(&db_path).await?;
            crate::db::migrate(&pool).await?;

            let token = crate::db::enroll_worker_token(&pool, &enroll.name).await?;
            println!("Worker token for '{}':", enroll.name);
            println!("{}", token);
            println!();
            println!("Store this token in a mode-0600 file on the worker, e.g.:");
            println!("  mkdir -p ~/.local/share/favetto");
            println!("  echo '{}' > ~/.local/share/favetto/worker-token", token);
            println!("  chmod 600 ~/.local/share/favetto/worker-token");
            Ok(())
        }
        WorkerTokenCommand::Revoke(revoke) => {
            let data_dir = crate::paths::expand_tilde(
                revoke
                    .data_dir
                    .unwrap_or_else(crate::cli::default_data_dir),
            );
            let db_path = data_dir.join("favetto.db");
            let pool = crate::db::open(&db_path).await?;

            let revoked = crate::db::revoke_worker_token(&pool, &revoke.name).await?;
            if revoked {
                println!("Revoked worker token for '{}'.", revoke.name);
            } else {
                println!("No active token found for '{}'.", revoke.name);
            }
            Ok(())
        }
        WorkerTokenCommand::List(list) => {
            let data_dir = crate::paths::expand_tilde(
                list.data_dir
                    .unwrap_or_else(crate::cli::default_data_dir),
            );
            let db_path = data_dir.join("favetto.db");
            let pool = crate::db::open(&db_path).await?;

            let tokens = crate::db::list_worker_tokens(&pool).await?;
            if tokens.is_empty() {
                println!("No worker tokens enrolled.");
                return Ok(());
            }
            for (name, created_at, revoked_at) in tokens {
                let status = if revoked_at.is_some() {
                    "revoked"
                } else {
                    "active"
                };
                println!("{}\t{}\t{}", name, status, created_at);
            }
            Ok(())
        }
    }
}
