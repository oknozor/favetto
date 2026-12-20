//! Local spool: bounded on-disk queue for events and outcomes across
//! brief disconnects.
//!
//! When the worker loses its connection to the daemon, completed run outcomes
//! and event batches are spooled to disk. On reconnect, the spool is replayed
//! in order. The spool is bounded by a configurable byte cap; when full, the
//! oldest entries are dropped (terminal outcomes are never dropped).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use uuid::Uuid;

use favetto_core::worker::WorkerFrame;

/// A spooled entry: either an event batch or a terminal outcome.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpoolEntry {
    pub lease_id: Uuid,
    pub run_id: Uuid,
    pub seq: u64,
    pub frame: WorkerFrame,
    /// Terminal outcomes (run.complete, run.failed) are never dropped.
    pub terminal: bool,
}

/// A bounded on-disk spool for worker frames during disconnection.
pub struct LocalSpool {
    dir: PathBuf,
    max_bytes: u64,
    next_seq: u64,
}

impl LocalSpool {
    /// Open (creating if necessary) a spool directory.
    pub fn open(dir: &Path, max_bytes: u64) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir)?;
        // Recover the next sequence number from existing entries.
        let next_seq = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
            .filter_map(|name| {
                name.strip_suffix(".json")
                    .and_then(|s| s.parse::<u64>().ok())
            })
            .max()
            .map(|max| max + 1)
            .unwrap_or(0);
        Ok(Self {
            dir: dir.to_path_buf(),
            max_bytes,
            next_seq,
        })
    }

    /// Append a frame to the spool. Returns false if the spool is full and
    /// the entry is non-terminal (terminal entries are always written).
    pub fn push(&mut self, entry: SpoolEntry) -> anyhow::Result<bool> {
        // Check size bound.
        if !entry.terminal && self.current_bytes()? >= self.max_bytes {
            warn!("spool full, dropping non-terminal entry");
            return Ok(false);
        }

        let path = self.dir.join(format!("{:020}.json", self.next_seq));
        let json = serde_json::to_string(&entry)?;
        std::fs::write(&path, json)?;
        self.next_seq += 1;
        debug!(seq = self.next_seq - 1, "spooled frame");
        Ok(true)
    }

    /// Drain all spooled entries in order, removing them from disk.
    pub fn drain(&mut self) -> anyhow::Result<Vec<SpoolEntry>> {
        let mut entries = Vec::new();
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&self.dir)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();

        for path in paths {
            match std::fs::read_to_string(&path) {
                Ok(json) => match serde_json::from_str::<SpoolEntry>(&json) {
                    Ok(entry) => entries.push(entry),
                    Err(e) => warn!(path = %path.display(), error = %e, "corrupt spool entry"),
                },
                Err(e) => warn!(path = %path.display(), error = %e, "unreadable spool entry"),
            }
            let _ = std::fs::remove_file(&path);
        }
        Ok(entries)
    }

    /// Current spool size in bytes.
    fn current_bytes(&self) -> anyhow::Result<u64> {
        let mut total = 0u64;
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            total += entry.metadata()?.len();
        }
        Ok(total)
    }
}
