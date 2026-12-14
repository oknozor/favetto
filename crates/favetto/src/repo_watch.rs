//! Live notification for the active repository's checkout.
//!
//! The daemon watches the active registered repository's worktree plus the git
//! metadata that affects `repos.files`, `repos.diff_targets`, `repos.diff` and
//! `repos.read_file` (HEAD, refs, packed-refs and linked-worktree metadata).
//! Bursts from an editor save or a checkout are debounced into one non-durable
//! [`ServerPush::RepoChanged`] naming the registered repo; no paths or file
//! contents cross the wire.
//!
//! The watcher is deliberately conservative about noise:
//! - `.git/objects`, `.git/index`, logs and lock/temp files are ignored, so
//!   the diff reader's throwaway index and unreachable object writes cannot
//!   trigger a refresh loop;
//! - `target/` and `node_modules/` are ignored like the file discovery walk;
//! - pure `Access` events (reads) are ignored.
//!
//! Retargeting is driven by [`resync`] on repo add/remove/activate and also
//! after a filesystem burst, so a checkout or `.git` directory created later
//! (or a refs/worktrees directory that appears) is picked up. A missing
//! checkout falls back to its nearest existing ancestor.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use notify::{RecommendedWatcher, RecursiveMode, Watcher};

use crate::event_bus::ServerPush;
use crate::state::State;

/// Coalesce bursts of filesystem events (editors often write several) into a
/// single repo change push.
pub const DEBOUNCE: Duration = Duration::from_millis(200);

/// Watch the active repository and publish `repo.changed` on debounced changes.
///
/// The OS watcher is set up synchronously before this returns; the debounce
/// loop runs on a background task for the lifetime of the process. Watcher
/// setup failures return an error so the daemon can log and keep running with
/// manual/reconnect refresh as the fallback.
pub fn spawn(state: Arc<State>) -> anyhow::Result<()> {
    let ctrl_rx = state
        .repo_watch_rx
        .lock()
        .take()
        .ok_or_else(|| anyhow::anyhow!("repo watcher already spawned"))?;
    let (fs_tx, fs_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut watcher =
        notify::recommended_watcher(move |res: notify::Result<notify::Event>| match res {
            Ok(ev) => {
                if event_relevant(&ev) {
                    let _ = fs_tx.send(());
                }
            }
            Err(e) => tracing::warn!(error = %e, "repo watch error"),
        })?;

    let mut watching = Vec::new();
    retarget_all(&mut watcher, &mut watching, &state);
    tracing::info!(
        targets = watching.len(),
        active = state.active_repo.read().as_deref().unwrap_or("global"),
        "watching active repository for changes"
    );

    tokio::spawn(debounce_loop(watcher, watching, fs_rx, ctrl_rx, state));
    Ok(())
}

/// Signal the repo watcher to re-target (the active repo or registry changed).
/// Non-blocking; the watcher coalesces the work.
pub fn resync(state: &State) {
    let _ = state.repo_watch_tx.send(());
}

/// A watched path plus how the watcher should treat it.
#[derive(Clone, PartialEq, Eq)]
struct WatchTarget {
    path: PathBuf,
    recursive: bool,
}

/// The path to watch for a root: the directory when it exists, otherwise its
/// nearest existing ancestor so creating it later is observed. A missing root
/// only watches the ancestor non-recursively to avoid subscribing to a wide
/// unrelated tree; the burst retargets once the root appears.
fn watch_path_target(root: &Path, recursive: bool) -> WatchTarget {
    if root.exists() {
        return WatchTarget {
            path: root.to_path_buf(),
            recursive,
        };
    }
    let mut candidate = root;
    while let Some(parent) = candidate.parent() {
        if parent.exists() {
            return WatchTarget {
                path: parent.to_path_buf(),
                recursive: false,
            };
        }
        if parent.as_os_str().is_empty() {
            break;
        }
        candidate = parent;
    }
    WatchTarget {
        path: PathBuf::from("."),
        recursive: false,
    }
}

/// Insert a target, de-duplicating by path and preferring recursive mode.
fn push_target(targets: &mut Vec<WatchTarget>, target: WatchTarget) {
    if let Some(existing) = targets.iter_mut().find(|t| t.path == target.path) {
        existing.recursive |= target.recursive;
    } else {
        targets.push(target);
    }
}

/// Find the `.git` entry for `checkout`, walking up if the registered path is a
/// subdirectory of a working tree.
fn find_git_entry(checkout: &Path) -> Option<PathBuf> {
    let mut current = Some(checkout);
    while let Some(dir) = current {
        let candidate = dir.join(".git");
        if candidate.exists() {
            return Some(candidate);
        }
        current = dir.parent();
    }
    None
}

/// Resolve the git dir from a `.git` directory or a linked worktree's `.git`
/// file (`gitdir: …`).
fn resolve_git_dir(entry: &Path) -> Option<PathBuf> {
    if entry.is_dir() {
        return Some(std::fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf()));
    }
    let content = std::fs::read_to_string(entry).ok()?;
    let raw = content
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))?
        .trim();
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    let path = if path.is_absolute() {
        path
    } else {
        entry.parent()?.join(path)
    };
    Some(std::fs::canonicalize(&path).unwrap_or(path))
}

/// The common git dir shared by a linked worktree (`commondir`), or the git dir
/// itself for a normal checkout.
fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    let common = git_dir.join("commondir");
    if let Ok(text) = std::fs::read_to_string(common) {
        let raw = text.trim();
        if !raw.is_empty() {
            let path = Path::new(raw);
            let joined = if path.is_absolute() {
                path.to_path_buf()
            } else {
                git_dir.join(path)
            };
            return std::fs::canonicalize(&joined).unwrap_or(joined);
        }
    }
    git_dir.to_path_buf()
}

/// The git metadata paths that affect targets, diffs and worktree discovery.
///
/// Directory watches are used instead of individual files so an atomic
/// `HEAD`/`packed-refs` rename or a newly created ref is observed. `objects`
/// and `index` are deliberately excluded by [`event_relevant`].
fn git_metadata_targets(checkout: &Path) -> Vec<WatchTarget> {
    let Some(entry) = find_git_entry(checkout) else {
        return Vec::new();
    };
    let Some(git_dir) = resolve_git_dir(&entry) else {
        return Vec::new();
    };
    let common_dir = resolve_common_dir(&git_dir);

    let mut dirs = vec![git_dir];
    if common_dir != dirs[0] {
        dirs.push(common_dir);
    }
    let mut targets = Vec::new();
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        push_target(
            &mut targets,
            WatchTarget {
                path: dir.clone(),
                recursive: false,
            },
        );
        for sub in ["refs", "worktrees"] {
            let path = dir.join(sub);
            if path.is_dir() {
                push_target(
                    &mut targets,
                    WatchTarget {
                        path,
                        recursive: true,
                    },
                );
            }
        }
    }
    targets
}

/// The set of targets the watcher should currently watch for the active repo.
fn desired_targets(state: &State) -> Vec<WatchTarget> {
    let active = state.active_repo.read().clone();
    let Some(name) = active else {
        return Vec::new();
    };
    let repo = state
        .repos
        .read()
        .iter()
        .find(|repo| repo.name == name)
        .cloned();
    let Some(repo) = repo else {
        return Vec::new();
    };

    let mut targets = Vec::new();
    if repo.path.is_dir() {
        push_target(
            &mut targets,
            WatchTarget {
                path: repo.path.clone(),
                recursive: true,
            },
        );
        for target in git_metadata_targets(&repo.path) {
            push_target(&mut targets, target);
        }
    } else {
        push_target(&mut targets, watch_path_target(&repo.path, false));
    }
    targets.sort_by(|a, b| a.path.cmp(&b.path));
    targets
}

/// Re-point the watcher at the current active repo's targets, adding new roots,
/// dropping removed ones and switching recursion mode when it changed.
fn retarget_all(watcher: &mut RecommendedWatcher, watching: &mut Vec<WatchTarget>, state: &State) {
    let desired = desired_targets(state);
    for target in watching.iter() {
        if !desired.iter().any(|d| d.path == target.path) {
            let _ = watcher.unwatch(&target.path);
        }
    }

    let mut next: Vec<WatchTarget> = Vec::new();
    for target in &desired {
        match watching.iter().find(|w| w.path == target.path) {
            Some(w) if w.recursive == target.recursive => next.push(w.clone()),
            current => {
                if let Some(w) = current {
                    let _ = watcher.unwatch(&w.path);
                }
                let mode = if target.recursive {
                    RecursiveMode::Recursive
                } else {
                    RecursiveMode::NonRecursive
                };
                match watcher.watch(&target.path, mode) {
                    Ok(()) => {
                        tracing::info!(path = %target.path.display(), "repo watch added a target");
                        next.push(target.clone());
                    }
                    Err(e) => tracing::warn!(
                        path = %target.path.display(),
                        error = %e,
                        "failed to watch repository path"
                    ),
                }
            }
        }
    }
    *watching = next;
}

/// Debounce filesystem and control events, then publish one repo-scoped push
/// once the stream is quiet. A control signal retargets without publishing.
async fn debounce_loop(
    mut watcher: RecommendedWatcher,
    mut watching: Vec<WatchTarget>,
    mut fs_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
    mut ctrl_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
    state: Arc<State>,
) {
    'outer: loop {
        tokio::select! {
            event = fs_rx.recv() => {
                if event.is_none() {
                    return;
                }
            }
            signal = ctrl_rx.recv() => {
                if signal.is_none() {
                    return;
                }
                retarget_all(&mut watcher, &mut watching, &state);
                continue 'outer;
            }
        }
        // Wait until the burst is quiet; another signal during the wait
        // retargets immediately and discards the pending old-repo burst.
        loop {
            tokio::select! {
                _ = tokio::time::sleep(DEBOUNCE) => break,
                event = fs_rx.recv() => {
                    if event.is_none() {
                        return;
                    }
                }
                signal = ctrl_rx.recv() => {
                    if signal.is_none() {
                        return;
                    }
                    retarget_all(&mut watcher, &mut watching, &state);
                    continue 'outer;
                }
            }
        }
        // A checkout or metadata directory may have appeared/vanished; reconcile
        // the watch set before announcing the change.
        retarget_all(&mut watcher, &mut watching, &state);
        let repo = state.active_repo.read().clone();
        if let Some(repo) = repo {
            state.bus.publish(ServerPush::RepoChanged { repo });
        }
    }
}

/// Whether a filename is a lock/temp/editor-scratch artifact rather than a
/// meaningful checkout change.
fn noise_name(name: &str) -> bool {
    if name.ends_with(".lock")
        || name.ends_with(".tmp")
        || name.ends_with('~')
        || name.starts_with(".#")
    {
        return true;
    }
    matches!(
        Path::new(name).extension().and_then(|e| e.to_str()),
        Some("swp" | "swo" | "swx")
    )
}

/// Whether a filesystem event plausibly concerns the checkout or git metadata.
fn event_relevant(ev: &notify::Event) -> bool {
    if matches!(ev.kind, notify::EventKind::Access(_)) {
        return false;
    }
    if ev.paths.is_empty() {
        return false;
    }
    ev.paths.iter().any(|path| path_relevant(path))
}

fn path_relevant(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
        if noise_name(name) {
            return false;
        }
    }
    let components: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();

    if let Some(index) = components.iter().position(|name| name == ".git") {
        let rest = &components[index + 1..];
        let Some(first) = rest.first() else {
            // Creation/removal of the `.git` entry itself (e.g. `git init`).
            return true;
        };
        if matches!(first.as_str(), "objects" | "index" | "logs" | "lfs") {
            return false;
        }
        return matches!(
            first.as_str(),
            "HEAD"
                | "packed-refs"
                | "refs"
                | "worktrees"
                | "commondir"
                | "gitdir"
                | "MERGE_HEAD"
                | "CHERRY_PICK_HEAD"
                | "REBASE_HEAD"
        );
    }

    // Match the file discovery walk: build output and dependencies are not
    // part of the checkout snapshot.
    if components
        .iter()
        .any(|name| matches!(name.as_str(), "target" | "node_modules"))
    {
        return false;
    }
    true
}

/// Reconstruct the repo name from a state helper for tests.
#[cfg(test)]
fn test_repo(name: &str, path: &Path) -> crate::repos::KnownRepo {
    crate::repos::KnownRepo {
        name: name.to_string(),
        path: path.to_path_buf(),
        source: favetto_core::model::RepoSource::Manual,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::event_bus::EventBus;
    use crate::state::StateInit;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "favetto-repo-watch-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn test_state(dir: &Path, tasks_dir: &Path) -> Arc<State> {
        let pool = crate::db::open(&dir.join("test.db")).await.unwrap();
        crate::db::migrate(&pool).await.unwrap();
        let catalog = Arc::new(parking_lot::RwLock::new(
            crate::tasks::load_catalog(tasks_dir).unwrap(),
        ));
        let scheduler = crate::scheduler::Scheduler::new().await.unwrap();
        let config = Arc::new(crate::config::FavettoConfig::default());
        Arc::new(State::new(StateInit {
            config_path: PathBuf::new(),
            db: pool,
            bus: EventBus::new(128),
            token: favetto_core::auth::Token::generate(),
            agents: crate::agents::AgentManager::new(),
            registry: crate::agents::AgentRegistry::default(),
            config,
            data_dir: dir.to_path_buf(),
            tasks_dir: tasks_dir.to_path_buf(),
            catalog,
            scheduler,
        }))
    }

    async fn next_repo_changed(
        rx: &mut tokio::sync::broadcast::Receiver<ServerPush>,
        timeout: Duration,
    ) -> Option<String> {
        tokio::time::timeout(timeout, async {
            loop {
                match rx.recv().await {
                    Ok(ServerPush::RepoChanged { repo }) => return Some(repo),
                    Ok(_) => continue,
                    Err(_) => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
    }

    fn make_fake_git_repo(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
        std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        dir.to_path_buf()
    }

    #[tokio::test]
    async fn worktree_edit_publishes_one_debounced_repo_scoped_push() {
        let dir = temp_dir("edit");
        let tasks_dir = dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();
        let repo = make_fake_git_repo(&dir.join("repo"));

        let state = test_state(&dir, &tasks_dir).await;
        state.repos.write().push(test_repo("repo", &repo));
        *state.active_repo.write() = Some("repo".to_string());
        let mut rx = state.bus.subscribe();
        spawn(state.clone()).unwrap();

        // A burst of writes collapses into one push naming the registered repo.
        for n in 0..4 {
            std::fs::write(repo.join("README.md"), format!("edit {n}\n")).unwrap();
        }
        let pushed = next_repo_changed(&mut rx, Duration::from_secs(5))
            .await
            .expect("expected repo.changed");
        assert_eq!(pushed, "repo");
        assert!(
            next_repo_changed(&mut rx, Duration::from_millis(350))
                .await
                .is_none(),
            "the debounced burst should not emit a second push"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn git_metadata_changes_push_and_noisy_paths_are_ignored() {
        let dir = temp_dir("metadata");
        let tasks_dir = dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();
        let repo = make_fake_git_repo(&dir.join("repo"));

        let state = test_state(&dir, &tasks_dir).await;
        state.repos.write().push(test_repo("repo", &repo));
        *state.active_repo.write() = Some("repo".to_string());
        let mut rx = state.bus.subscribe();
        spawn(state.clone()).unwrap();

        // Noise: diff temp-index writes and read-side index/object updates.
        std::fs::create_dir_all(repo.join(".git/objects/ab")).unwrap();
        std::fs::write(repo.join(".git/objects/ab/cdef"), "blob").unwrap();
        std::fs::write(repo.join(".git/index"), "index").unwrap();
        std::fs::write(repo.join(".git/index.lock"), "lock").unwrap();
        std::fs::create_dir_all(repo.join("target/debug")).unwrap();
        std::fs::write(repo.join("target/debug/out"), "build").unwrap();
        std::fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
        std::fs::write(repo.join("node_modules/pkg/a.js"), "x").unwrap();
        std::fs::write(repo.join("README.md.lock"), "tmp").unwrap();
        assert!(
            next_repo_changed(&mut rx, Duration::from_millis(600))
                .await
                .is_none(),
            "ignored paths must not trigger a refresh loop"
        );

        // HEAD and refs are meaningful.
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/other\n").unwrap();
        let pushed = next_repo_changed(&mut rx, Duration::from_secs(5))
            .await
            .expect("HEAD change should push");
        assert_eq!(pushed, "repo");

        std::fs::write(
            repo.join(".git/refs/heads/other"),
            "0123456789012345678901234567890123456789\n",
        )
        .unwrap();
        let pushed = next_repo_changed(&mut rx, Duration::from_secs(5))
            .await
            .expect("ref change should push");
        assert_eq!(pushed, "repo");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn filters_ignore_access_events_and_noise_names() {
        let access = notify::Event::new(notify::EventKind::Access(
            notify::event::AccessKind::Close(notify::event::AccessMode::Read),
        ))
        .add_path(PathBuf::from("/repo/src/main.rs"));
        assert!(!event_relevant(&access));

        assert!(!path_relevant(Path::new("/repo/.git/objects/ab/cd")));
        assert!(!path_relevant(Path::new("/repo/.git/index")));
        assert!(!path_relevant(Path::new("/repo/.git/index.lock")));
        assert!(!path_relevant(Path::new("/repo/target/debug/bin")));
        assert!(!path_relevant(Path::new("/repo/node_modules/a.js")));
        assert!(!path_relevant(Path::new("/repo/.editor.swp")));
        assert!(path_relevant(Path::new("/repo/src/main.rs")));
        assert!(path_relevant(Path::new("/repo/.git/HEAD")));
        assert!(path_relevant(Path::new("/repo/.git/refs/heads/main")));
        assert!(path_relevant(Path::new("/repo/.git/packed-refs")));
        assert!(path_relevant(Path::new("/repo/.git/worktrees/linked/HEAD")));
    }

    #[tokio::test]
    async fn retargets_when_the_active_repo_changes_and_ignores_inactive_repos() {
        let dir = temp_dir("retarget");
        let tasks_dir = dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();
        let alpha = make_fake_git_repo(&dir.join("alpha"));
        let beta = make_fake_git_repo(&dir.join("beta"));

        let state = test_state(&dir, &tasks_dir).await;
        state.repos.write().push(test_repo("alpha", &alpha));
        state.repos.write().push(test_repo("beta", &beta));
        *state.active_repo.write() = Some("alpha".to_string());
        let mut rx = state.bus.subscribe();
        spawn(state.clone()).unwrap();

        // Changes in beta are not watched while alpha is active.
        std::fs::write(beta.join("README.md"), "beta edit\n").unwrap();
        assert!(
            next_repo_changed(&mut rx, Duration::from_millis(500))
                .await
                .is_none(),
            "inactive repo changes must not push"
        );

        // Activating beta retargets the watcher.
        crate::repos::activate(&state, Some("beta".to_string()))
            .await
            .unwrap();
        // Drain the activation's catalog.updated and wait for the control
        // signal to be applied before editing.
        tokio::time::sleep(Duration::from_millis(100)).await;
        while rx.try_recv().is_ok() {}

        std::fs::write(beta.join("README.md"), "beta again\n").unwrap();
        let pushed = next_repo_changed(&mut rx, Duration::from_secs(5))
            .await
            .expect("beta change should push");
        assert_eq!(pushed, "beta");

        // Alpha is now inactive.
        std::fs::write(alpha.join("README.md"), "alpha again\n").unwrap();
        assert!(
            next_repo_changed(&mut rx, Duration::from_millis(500))
                .await
                .is_none(),
            "the previous active repo must be unwatched"
        );

        // Clearing the active repo stops pushes.
        crate::repos::activate(&state, None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        while rx.try_recv().is_ok() {}
        std::fs::write(beta.join("README.md"), "global\n").unwrap();
        assert!(
            next_repo_changed(&mut rx, Duration::from_millis(500))
                .await
                .is_none(),
            "global scope has no watched checkout"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn missing_checkout_falls_back_to_an_ancestor_and_retargets_when_created() {
        let dir = temp_dir("missing");
        let tasks_dir = dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();
        let repo = dir.join("not-yet/checkout");

        let state = test_state(&dir, &tasks_dir).await;
        state.repos.write().push(test_repo("later", &repo));
        *state.active_repo.write() = Some("later".to_string());
        let mut rx = state.bus.subscribe();
        spawn(state.clone()).unwrap();

        std::fs::create_dir_all(&repo).unwrap();
        let pushed = next_repo_changed(&mut rx, Duration::from_secs(5))
            .await
            .expect("creating the checkout should push");
        assert_eq!(pushed, "later");

        // After retargeting, a file inside the new checkout is watched.
        while rx.try_recv().is_ok() {}
        std::fs::write(repo.join("file.txt"), "hello\n").unwrap();
        let pushed = next_repo_changed(&mut rx, Duration::from_secs(5))
            .await
            .expect("editing the new checkout should push");
        assert_eq!(pushed, "later");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reading_a_diff_does_not_trigger_a_refresh_loop() {
        let dir = temp_dir("no-loop");
        let tasks_dir = dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        // Build a real tiny git repository so `git_diff` writes loose objects.
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.email=test@example.com", "-c", "user.name=Test"])
                .args(args)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["commit", "-q", "-m", "initial"]);

        let state = test_state(&dir, &tasks_dir).await;
        state.repos.write().push(test_repo("repo", &repo));
        *state.active_repo.write() = Some("repo".to_string());
        let mut rx = state.bus.subscribe();
        spawn(state.clone()).unwrap();

        let repo_read = crate::repo_read::read_repo(&state, Some("repo")).unwrap();
        let result = crate::git_diff::targets_async(repo_read.clone())
            .await
            .unwrap();
        assert!(result.available);
        let base = result
            .targets
            .iter()
            .find(|target| target.kind == favetto_core::rpc::DiffTargetKind::Branch)
            .map(|target| target.id.clone())
            .unwrap_or_else(|| result.targets[0].id.clone());
        let compare = result.targets[0].id.clone();
        // Possibly dirty worktree tree triggers temp-index + object writes.
        std::fs::write(repo.join("untracked.txt"), "new\n").unwrap();
        while rx.try_recv().is_ok() {}
        let _ = next_repo_changed(&mut rx, Duration::from_millis(350)).await;

        let params = favetto_core::rpc::ReposDiffParams {
            repo: Some("repo".to_string()),
            base: if base == compare {
                result
                    .targets
                    .iter()
                    .find(|target| target.id != compare)
                    .map(|target| target.id.clone())
                    .unwrap_or(compare.clone())
            } else {
                base
            },
            compare,
            context_lines: Some(3),
        };
        let summary = crate::git_diff::diff_async(repo_read.clone(), params)
            .await
            .unwrap();
        assert!(summary.available);
        assert!(
            next_repo_changed(&mut rx, Duration::from_millis(700))
                .await
                .is_none(),
            "building the worktree diff must not publish repo.changed"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
