//! Shared repo-scoped read helpers for the daemon.
//!
//! `repos.files` (#646) and the repo-scoped diff backend (#647) resolve a
//! registered repository name here instead of accepting a client path or each
//! re-implementing checkout validation. Resolution only ever consults the
//! daemon registry: an unknown name and a missing active repo are invalid
//! parameters, while a registered repo whose checkout is missing, is not a
//! directory, is not a git working tree, or is bare is reported as a typed
//! unavailable state.
//!
//! File discovery reuses [`crate::context::discover_files`] and
//! [`crate::context::FILE_LIMIT`], so tracked plus untracked-not-ignored files
//! are returned, `.gitignore` is respected, `.git`/`target`/`node_modules` are
//! skipped, symlinks are not followed, and the snapshot is bounded. Results are
//! repo-relative and `/`-separated.

#![allow(dead_code)] // Foundation consumed by `repos.files` (#646) and the diff backend (#647).

use std::path::{Path, PathBuf};

use favetto_core::rpc::{RepoAvailability, RpcError};

use crate::state::State;

/// A resolved registered repository and the state of its checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRead {
    /// The registered repo name; never a client-supplied path.
    pub name: String,
    /// The daemon-host checkout directory.
    pub cwd: PathBuf,
    /// Whether the checkout can be read by a repo-scoped method.
    pub availability: RepoAvailability,
}

/// Resolve the daemon active repo or the registered repo called `name`.
///
/// Only a registered name is accepted: a path, `cwd` or unknown name is an
/// `InvalidParams` error, as is omitting the name when no repo is active. A
/// registered repo whose checkout cannot be used is returned with
/// `availability.available == false` and a display reason instead of an error,
/// so callers can distinguish "unknown repo" from "checkout went away".
pub fn read_repo(state: &State, name: Option<&str>) -> Result<RepoRead, RpcError> {
    let name = match name {
        Some(name) => {
            let name = name.trim();
            if name.is_empty() {
                return Err(RpcError::InvalidParams(
                    "repo name must not be empty".to_string(),
                ));
            }
            name.to_string()
        }
        None => state
            .active_repo
            .read()
            .clone()
            .ok_or_else(|| RpcError::InvalidParams("no active repo".to_string()))?,
    };

    let repo = crate::repos::resolve(state, &name)
        .ok_or_else(|| RpcError::InvalidParams(format!("unknown repo '{name}'")))?;
    let availability = checkout_availability(&repo.path);
    Ok(RepoRead {
        name: repo.name,
        cwd: repo.path,
        availability,
    })
}

/// Discover the repo's mentionable files, capped at `limit`.
///
/// Returns `(files, truncated)`. Paths are repo-relative and `/`-separated and
/// follow the shared [`crate::context::discover_files`] rules. An unavailable
/// checkout yields an empty snapshot rather than falling back to an arbitrary
/// directory walk.
pub fn discover_repo_files(repo: &RepoRead, limit: usize) -> (Vec<String>, bool) {
    if !repo.availability.available {
        return (Vec::new(), false);
    }
    crate::context::discover_files(&repo.cwd, limit)
}

/// Run [`discover_repo_files`] on the blocking pool.
///
/// Git-backed discovery shells out, so async callers must not run it inline.
/// Callers that need a per-request bound wrap the returned future in
/// `tokio::time::timeout`.
pub async fn discover_repo_files_async(
    repo: &RepoRead,
    limit: usize,
) -> Result<(Vec<String>, bool), RpcError> {
    let repo = repo.clone();
    tokio::task::spawn_blocking(move || discover_repo_files(&repo, limit))
        .await
        .map_err(|error| RpcError::Internal(format!("repo file discovery failed: {error}")))
}

/// Validate a registered repo's checkout for browsing or diffing.
///
/// `RepoInfo::available` is deliberately not consulted: it only reports whether
/// `.favetto/tasks/` exists, which is unrelated to reading a checkout.
fn checkout_availability(path: &Path) -> RepoAvailability {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return unavailable("checkout directory is missing");
        }
        Err(_) => return unavailable("checkout directory is not readable"),
    };
    if !metadata.is_dir() {
        return unavailable("checkout path is not a directory");
    }
    if std::fs::read_dir(path).is_err() {
        return unavailable("checkout directory is not readable");
    }
    if !path.join(".git").exists() {
        return if is_bare_repository(path) {
            unavailable("bare repository has no working tree")
        } else {
            unavailable("not a git checkout")
        };
    }
    RepoAvailability {
        available: true,
        reason: None,
    }
}

/// An unavailable checkout with a display reason.
fn unavailable(reason: &str) -> RepoAvailability {
    RepoAvailability {
        available: false,
        reason: Some(reason.to_string()),
    }
}

/// Whether `path` looks like a bare repository (no `.git` working tree).
fn is_bare_repository(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir() && path.join("refs").is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::Arc;

    use favetto_core::model::RepoSource;

    use crate::event_bus::EventBus;
    use crate::repos::KnownRepo;
    use crate::state::StateInit;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("favetto-read-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn test_state(dir: &Path) -> Arc<State> {
        let pool = crate::db::open(&dir.join("test.db")).await.unwrap();
        crate::db::migrate(&pool).await.unwrap();
        let tasks_dir = dir.join("tasks");
        std::fs::create_dir_all(&tasks_dir).unwrap();
        let catalog = Arc::new(parking_lot::RwLock::new(Vec::new()));
        let scheduler = crate::scheduler::Scheduler::new().await.unwrap();
        Arc::new(State::new(StateInit {
            config_path: PathBuf::new(),
            db: pool,
            bus: EventBus::new(64),
            token: favetto_core::auth::Token::generate(),
            agents: crate::agents::AgentManager::new(),
            registry: crate::agents::AgentRegistry::default(),
            config: Arc::new(crate::config::FavettoConfig::default()),
            data_dir: dir.to_path_buf(),
            tasks_dir,
            catalog,
            scheduler,
        }))
    }

    fn register(state: &State, name: &str, path: &Path) {
        state.repos.write().push(KnownRepo {
            name: name.to_string(),
            path: path.to_path_buf(),
            source: RepoSource::Manual,
        });
        state.repos.write().sort_by(|a, b| a.name.cmp(&b.name));
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn test_git(repo: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_repo(root: &Path, name: &str) -> PathBuf {
        let repo = root.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        test_git(&repo, &["init", "-q"]);
        repo
    }

    #[tokio::test]
    async fn active_and_explicit_names_resolve_to_the_registry_checkout() {
        let root = temp_dir("names");
        let state = test_state(&root).await;
        let alpha = git_repo(&root, "alpha");
        let beta = git_repo(&root, "beta");
        register(&state, "alpha", &alpha);
        register(&state, "beta", &beta);
        *state.active_repo.write() = Some("alpha".to_string());

        let active = read_repo(&state, None).unwrap();
        assert_eq!(active.name, "alpha");
        assert_eq!(active.cwd, alpha);
        assert!(active.availability.available);
        assert_eq!(active.availability.reason, None);

        let explicit = read_repo(&state, Some("beta")).unwrap();
        assert_eq!(explicit.name, "beta");
        assert_eq!(explicit.cwd, beta);
        assert!(explicit.availability.available);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn unknown_path_like_or_missing_active_names_are_invalid_params() {
        let root = temp_dir("invalid");
        let state = test_state(&root).await;
        let repo = git_repo(&root, "alpha");
        register(&state, "alpha", &repo);

        let unknown = read_repo(&state, Some("does-not-exist"));
        assert!(
            matches!(unknown, Err(RpcError::InvalidParams(ref message)) if message.contains("unknown repo 'does-not-exist'"))
        );

        // A registered checkout's path is not a repo name, so it cannot smuggle
        // a client-supplied path through the resolver.
        let path_name = repo.to_string_lossy().into_owned();
        assert!(matches!(
            read_repo(&state, Some(&path_name)),
            Err(RpcError::InvalidParams(_))
        ));
        assert!(matches!(
            read_repo(&state, Some("../alpha")),
            Err(RpcError::InvalidParams(_))
        ));
        assert!(matches!(
            read_repo(&state, Some("")),
            Err(RpcError::InvalidParams(_))
        ));

        assert!(matches!(
            read_repo(&state, None),
            Err(RpcError::InvalidParams(ref message)) if message.contains("no active repo")
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn missing_and_non_directory_checkouts_are_typed_unavailable() {
        let root = temp_dir("missing");
        let state = test_state(&root).await;
        let missing = root.join("gone");
        register(&state, "gone", &missing);

        let read = read_repo(&state, Some("gone")).unwrap();
        assert!(!read.availability.available);
        assert_eq!(
            read.availability.reason.as_deref(),
            Some("checkout directory is missing")
        );
        assert_eq!(
            discover_repo_files(&read, crate::context::FILE_LIMIT),
            (Vec::new(), false)
        );

        let file = root.join("not-a-dir");
        write(&file, "x");
        register(&state, "file", &file);
        let read = read_repo(&state, Some("file")).unwrap();
        assert!(!read.availability.available);
        assert_eq!(
            read.availability.reason.as_deref(),
            Some("checkout path is not a directory")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn catalog_unavailable_does_not_hide_a_readable_checkout() {
        let root = temp_dir("catalog");
        let state = test_state(&root).await;
        let repo = git_repo(&root, "checkout");
        write(&repo.join("README.md"), "readable\n");
        // No `.favetto/tasks/`: the catalog-only `RepoInfo.available` is false.
        register(&state, "checkout", &repo);
        let info = crate::repos::list(&state)
            .into_iter()
            .find(|info| info.name == "checkout")
            .unwrap();
        assert!(!info.available);

        let read = read_repo(&state, Some("checkout")).unwrap();
        assert!(read.availability.available);
        assert_eq!(read.availability.reason, None);
        let (files, _) = discover_repo_files(&read, crate::context::FILE_LIMIT);
        assert!(files.contains(&"README.md".to_string()), "{files:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn non_git_directory_is_unavailable_without_a_directory_walk() {
        let root = temp_dir("non-git");
        let state = test_state(&root).await;
        let repo = root.join("plain");
        write(&repo.join("secret.txt"), "not repo data\n");
        register(&state, "plain", &repo);

        let read = read_repo(&state, Some("plain")).unwrap();
        assert!(!read.availability.available);
        assert_eq!(
            read.availability.reason.as_deref(),
            Some("not a git checkout")
        );
        // Discovery must not fall back to walking an arbitrary directory.
        assert_eq!(
            discover_repo_files(&read, crate::context::FILE_LIMIT),
            (Vec::new(), false)
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn bare_repository_has_no_working_tree_to_read() {
        let root = temp_dir("bare");
        let state = test_state(&root).await;
        let repo = root.join("bare.git");
        std::fs::create_dir_all(repo.join("objects")).unwrap();
        std::fs::create_dir_all(repo.join("refs")).unwrap();
        write(&repo.join("HEAD"), "ref: refs/heads/main\n");
        register(&state, "bare", &repo);

        let read = read_repo(&state, Some("bare")).unwrap();
        assert!(!read.availability.available);
        assert_eq!(
            read.availability.reason.as_deref(),
            Some("bare repository has no working tree")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn discovery_reports_repo_relative_paths_ignore_rules_and_the_cap() {
        let root = temp_dir("discovery");
        let state = test_state(&root).await;
        let repo = git_repo(&root, "work");
        write(&repo.join(".gitignore"), "ignored.txt\ntarget/\n");
        write(&repo.join("src/lib.rs"), "lib\n");
        write(&repo.join("ignored.txt"), "ignored\n");
        write(&repo.join("target/build.txt"), "ignored\n");
        register(&state, "work", &repo);
        let read = read_repo(&state, Some("work")).unwrap();

        let (files, truncated) = discover_repo_files(&read, crate::context::FILE_LIMIT);
        assert!(files.contains(&"src/lib.rs".to_string()), "{files:?}");
        assert!(!files.contains(&"ignored.txt".to_string()), "{files:?}");
        assert!(
            !files.iter().any(|path| path.starts_with("target/")),
            "{files:?}"
        );
        assert!(!truncated);

        let (capped, truncated) = discover_repo_files(&read, 1);
        assert_eq!(capped.len(), 1);
        assert!(truncated);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn discovery_does_not_follow_symlinks() {
        let root = temp_dir("symlink");
        let state = test_state(&root).await;
        let repo = git_repo(&root, "work");
        let outside = root.join("outside");
        write(&outside.join("secret.txt"), "outside\n");
        std::os::unix::fs::symlink(&outside, repo.join("link")).unwrap();
        register(&state, "work", &repo);
        let read = read_repo(&state, Some("work")).unwrap();

        let (files, _) = discover_repo_files(&read, crate::context::FILE_LIMIT);
        assert!(
            !files.iter().any(|path| path.starts_with("link/")),
            "discovery must not follow symlinks: {files:?}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn async_discovery_runs_on_the_blocking_pool() {
        let root = temp_dir("async");
        let state = test_state(&root).await;
        let repo = git_repo(&root, "work");
        write(&repo.join("kept.txt"), "kept\n");
        register(&state, "work", &repo);
        let read = read_repo(&state, Some("work")).unwrap();

        let (files, truncated) = discover_repo_files_async(&read, crate::context::FILE_LIMIT)
            .await
            .unwrap();
        assert!(files.contains(&"kept.txt".to_string()), "{files:?}");
        assert!(!truncated);

        let _ = std::fs::remove_dir_all(&root);
    }
}
