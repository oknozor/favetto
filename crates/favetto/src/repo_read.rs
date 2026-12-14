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

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use favetto_core::rpc::{RepoAvailability, RepoFileStatus, ReposReadFileResult, RpcError};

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

/// Maximum bytes read from one file preview. Larger files return their
/// readable prefix with `truncated: true`.
pub const FILE_READ_MAX_BYTES: usize = 512 * 1024;

/// Maximum lines kept in one file preview. Larger files return the first
/// `FILE_READ_MAX_LINES` lines with `truncated: true`.
pub const FILE_READ_MAX_LINES: usize = 10_000;

/// Per-request timeout for a bounded file read on the blocking pool.
pub const FILE_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Read one repo-relative regular file as a bounded, read-only UTF-8 preview.
///
/// The path is validated component by component against the checkout: empty,
/// absolute, traversal, `.git` and backslash components are rejected, no
/// symlink is followed, and only regular working-tree files are readable.
/// Binary files (any NUL byte), invalid UTF-8 and oversized files are reported
/// as explicit typed statuses instead of panicking or returning mojibake. The
/// function never writes to the checkout.
pub fn read_repo_file(repo: &RepoRead, path: &str) -> ReposReadFileResult {
    let base =
        |status: RepoFileStatus, available: bool, reason: Option<String>| ReposReadFileResult {
            repo: repo.name.clone(),
            path: path.to_string(),
            available,
            status,
            reason,
            content: String::new(),
            truncated: false,
            bytes: 0,
        };

    if !repo.availability.available {
        return base(
            RepoFileStatus::Unavailable,
            false,
            repo.availability
                .reason
                .clone()
                .or_else(|| Some("checkout is unavailable".to_string())),
        );
    }

    let relative = match validate_repo_relative_path(path) {
        Ok(relative) => relative,
        Err(reason) => return base(RepoFileStatus::InvalidPath, false, Some(reason)),
    };

    let mut current = repo.cwd.clone();
    let mut components = relative.iter().peekable();
    while let Some(component) = components.next() {
        current.push(component);
        let is_last = components.peek().is_none();
        let metadata = match std::fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return base(
                    RepoFileStatus::Missing,
                    false,
                    Some("file does not exist".to_string()),
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return base(
                    RepoFileStatus::PermissionDenied,
                    false,
                    Some("permission denied while reading the path".to_string()),
                );
            }
            Err(error) => {
                return base(
                    RepoFileStatus::Unavailable,
                    false,
                    Some(format!("could not inspect the path: {error}")),
                );
            }
        };
        if metadata.file_type().is_symlink() {
            return base(
                RepoFileStatus::Symlink,
                false,
                Some("symbolic links are not readable".to_string()),
            );
        }
        if !is_last {
            if !metadata.is_dir() {
                return base(
                    RepoFileStatus::NotAFile,
                    false,
                    Some("a path component is not a directory".to_string()),
                );
            }
        } else if !metadata.is_file() {
            let reason = if metadata.is_dir() {
                "path is a directory, not a file"
            } else {
                "only regular files can be read"
            };
            return base(RepoFileStatus::NotAFile, false, Some(reason.to_string()));
        }
    }

    // Defence in depth: the component walk already rejects symlinks and `..`,
    // and this confirms the resolved file stays inside the checkout root.
    match (
        std::fs::canonicalize(&repo.cwd),
        std::fs::canonicalize(&current),
    ) {
        (Ok(root), Ok(resolved)) if resolved.starts_with(&root) => {}
        (Ok(_), Ok(_)) => {
            return base(
                RepoFileStatus::InvalidPath,
                false,
                Some("path resolves outside the repository checkout".to_string()),
            );
        }
        (Err(_), _) | (_, Err(_)) => {
            return base(
                RepoFileStatus::Unavailable,
                false,
                Some("the file could not be resolved in the checkout".to_string()),
            );
        }
    }

    let file = match std::fs::File::open(&current) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return base(
                RepoFileStatus::Missing,
                false,
                Some("file does not exist".to_string()),
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return base(
                RepoFileStatus::PermissionDenied,
                false,
                Some("permission denied while reading the file".to_string()),
            );
        }
        Err(error) => {
            return base(
                RepoFileStatus::Unavailable,
                false,
                Some(format!("could not open the file: {error}")),
            );
        }
    };

    let mut bytes = Vec::new();
    let read_limit = FILE_READ_MAX_BYTES as u64 + 1;
    if let Err(error) = file.take(read_limit).read_to_end(&mut bytes) {
        let status = if error.kind() == std::io::ErrorKind::PermissionDenied {
            RepoFileStatus::PermissionDenied
        } else {
            RepoFileStatus::Unavailable
        };
        return base(
            status,
            false,
            Some(format!("could not read the file: {error}")),
        );
    }
    let bytes_read = bytes.len() as u64;
    let byte_truncated = bytes.len() > FILE_READ_MAX_BYTES;
    if byte_truncated {
        bytes.truncate(FILE_READ_MAX_BYTES);
    }

    if bytes.contains(&0) {
        let mut result = base(
            RepoFileStatus::Binary,
            true,
            Some("file appears to be binary (contains a NUL byte)".to_string()),
        );
        result.bytes = bytes_read;
        return result;
    }

    let mut text = match std::str::from_utf8(&bytes) {
        Ok(text) => text.to_string(),
        Err(error) if byte_truncated && error.error_len().is_none() => {
            // The byte cap split a multi-byte character at the very end of the
            // loaded prefix; that boundary is not invalid UTF-8 in the file.
            let valid = error.valid_up_to();
            match std::str::from_utf8(&bytes[..valid]) {
                Ok(text) => text.to_string(),
                Err(_) => {
                    let mut result = base(
                        RepoFileStatus::InvalidUtf8,
                        true,
                        Some("file is not valid UTF-8".to_string()),
                    );
                    result.bytes = bytes_read;
                    return result;
                }
            }
        }
        Err(_) => {
            let mut result = base(
                RepoFileStatus::InvalidUtf8,
                true,
                Some("file is not valid UTF-8".to_string()),
            );
            result.bytes = bytes_read;
            return result;
        }
    };

    let line_truncated = truncate_lines(&mut text, FILE_READ_MAX_LINES);
    let truncated = byte_truncated || line_truncated;
    let mut result = base(RepoFileStatus::Ok, true, None);
    result.content = text;
    result.truncated = truncated;
    result.bytes = bytes_read;
    result
}

/// Split a repo-relative path into validated components.
///
/// Rejects empty/absolute paths, `.`/`..`, `.git` anywhere, backslashes and NUL.
fn validate_repo_relative_path(path: &str) -> Result<Vec<&str>, String> {
    if path.is_empty() {
        return Err("path must not be empty".to_string());
    }
    if path.starts_with('/') || Path::new(path).is_absolute() {
        return Err("path must be repo-relative, not absolute".to_string());
    }
    if path.contains('\\') {
        return Err("path must use '/' separators".to_string());
    }
    if path.contains('\0') {
        return Err("path must not contain NUL bytes".to_string());
    }
    let mut components = Vec::new();
    for component in path.split('/') {
        if component.is_empty() {
            return Err("path must not contain empty components".to_string());
        }
        if component == "." || component == ".." {
            return Err("path must not contain '.' or '..' components".to_string());
        }
        if component.eq_ignore_ascii_case(".git") {
            return Err("path must not read from .git".to_string());
        }
        components.push(component);
    }
    if components.is_empty() {
        return Err("path must not be empty".to_string());
    }
    Ok(components)
}

/// Keep at most `max_lines` lines in `text`. Returns whether lines were cut.
fn truncate_lines(text: &mut String, max_lines: usize) -> bool {
    if max_lines == 0 {
        text.clear();
        return true;
    }
    let mut kept = String::new();
    let mut truncated = false;
    for (index, segment) in text.split_inclusive('\n').enumerate() {
        if index == max_lines {
            truncated = true;
            break;
        }
        kept.push_str(segment);
    }
    if truncated {
        if kept.ends_with('\n') {
            kept.pop();
        }
        *text = kept;
    }
    truncated
}

/// Run [`read_repo_file`] on the blocking pool under the per-request timeout.
pub async fn read_repo_file_async(
    repo: RepoRead,
    path: String,
) -> Result<ReposReadFileResult, RpcError> {
    blocking_with_timeout(FILE_READ_TIMEOUT, move || Ok(read_repo_file(&repo, &path))).await
}

async fn blocking_with_timeout<T, F>(timeout: Duration, work: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, RpcError> + Send + 'static,
{
    match tokio::time::timeout(timeout, tokio::task::spawn_blocking(work)).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(RpcError::Internal(format!(
            "file read task failed: {error}"
        ))),
        Err(_) => Err(RpcError::Internal(format!(
            "file read timed out after {} seconds",
            timeout.as_secs()
        ))),
    }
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

    #[tokio::test]
    async fn read_file_returns_bounded_text_and_classifies_binary_and_utf8() {
        let root = temp_dir("read-file");
        let state = test_state(&root).await;
        let repo = git_repo(&root, "work");
        write(&repo.join("src/main.rs"), "fn main() {}\n");
        write(&repo.join("empty.txt"), "");
        std::fs::write(repo.join("binary.bin"), b"ab\0cd").unwrap();
        std::fs::write(repo.join("invalid.txt"), b"ok\xff\xfe").unwrap();
        register(&state, "work", &repo);
        let read = read_repo(&state, Some("work")).unwrap();

        let ok = read_repo_file(&read, "src/main.rs");
        assert_eq!(ok.status, RepoFileStatus::Ok);
        assert!(ok.available);
        assert_eq!(ok.content, "fn main() {}\n");
        assert!(!ok.truncated);
        assert_eq!(ok.repo, "work");
        assert_eq!(ok.path, "src/main.rs");

        let empty = read_repo_file(&read, "empty.txt");
        assert_eq!(empty.status, RepoFileStatus::Ok);
        assert_eq!(empty.content, "");

        let binary = read_repo_file(&read, "binary.bin");
        assert_eq!(binary.status, RepoFileStatus::Binary);
        assert!(binary.available);
        assert!(binary.content.is_empty());
        assert!(binary.reason.is_some());

        let invalid = read_repo_file(&read, "invalid.txt");
        assert_eq!(invalid.status, RepoFileStatus::InvalidUtf8);
        assert!(invalid.available);
        assert!(invalid.content.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn read_file_truncates_by_bytes_and_lines_without_invalid_utf8() {
        let root = temp_dir("read-trunc");
        let state = test_state(&root).await;
        let repo = git_repo(&root, "work");
        let big = "é".repeat((FILE_READ_MAX_BYTES / 2) + 10);
        write(&repo.join("big.txt"), &big);
        let long = (0..FILE_READ_MAX_LINES + 5)
            .map(|index| format!("line {index}\n"))
            .collect::<String>();
        write(&repo.join("many.txt"), &long);
        register(&state, "work", &repo);
        let read = read_repo(&state, Some("work")).unwrap();

        let bytes = read_repo_file(&read, "big.txt");
        assert_eq!(bytes.status, RepoFileStatus::Ok);
        assert!(bytes.truncated);
        assert!(bytes.bytes as usize > FILE_READ_MAX_BYTES);
        assert!(bytes.content.len() <= FILE_READ_MAX_BYTES);
        assert!(bytes.content.chars().all(|character| character == 'é'));

        let lines = read_repo_file(&read, "many.txt");
        assert_eq!(lines.status, RepoFileStatus::Ok);
        assert!(lines.truncated);
        assert_eq!(lines.content.lines().count(), FILE_READ_MAX_LINES);
        assert!(lines
            .content
            .ends_with(&format!("line {}", FILE_READ_MAX_LINES - 1)));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn read_file_rejects_invalid_traversal_git_symlink_and_special_paths() {
        let root = temp_dir("read-paths");
        let state = test_state(&root).await;
        let repo = git_repo(&root, "work");
        write(&repo.join("dir/file.txt"), "inside\n");
        write(&root.join("outside.txt"), "outside\n");
        write(&repo.join(".git/secret"), "nope\n");
        register(&state, "work", &repo);
        let read = read_repo(&state, Some("work")).unwrap();

        for path in [
            "",
            "/etc/passwd",
            "../outside.txt",
            "dir/../../outside.txt",
            "dir/./file.txt",
            ".git/secret",
            "dir//file.txt",
            "dir\\file.txt",
            "missing.txt",
            "dir",
        ] {
            let result = read_repo_file(&read, path);
            assert!(!result.available, "path {path:?} must be unavailable");
            assert!(
                matches!(
                    result.status,
                    RepoFileStatus::InvalidPath
                        | RepoFileStatus::Missing
                        | RepoFileStatus::NotAFile
                ),
                "path {path:?} got {:?}",
                result.status
            );
            assert!(result.content.is_empty());
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(root.join("outside.txt"), repo.join("link.txt")).unwrap();
            symlink(root.join("outside.txt"), repo.join("dirlink")).unwrap();
            let link = read_repo_file(&read, "link.txt");
            assert_eq!(link.status, RepoFileStatus::Symlink);
            assert!(!link.available);
            let nested = read_repo_file(&read, "dirlink/outside.txt");
            assert_eq!(nested.status, RepoFileStatus::Symlink);
            assert!(!nested.available);
            let fifo = repo.join("pipe");
            let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
            if status.success() {
                let special = read_repo_file(&read, "pipe");
                assert_eq!(special.status, RepoFileStatus::NotAFile);
                assert!(!special.available);
            }
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn read_file_reports_unavailable_checkout_and_blocking_pool() {
        let root = temp_dir("read-unavailable");
        let state = test_state(&root).await;
        let missing = root.join("gone");
        register(&state, "gone", &missing);
        let read = read_repo(&state, Some("gone")).unwrap();
        let result = read_repo_file(&read, "README.md");
        assert_eq!(result.status, RepoFileStatus::Unavailable);
        assert!(!result.available);

        let repo = git_repo(&root, "work");
        write(&repo.join("a.txt"), "hello\n");
        register(&state, "work", &repo);
        let read = read_repo(&state, Some("work")).unwrap();
        let result = read_repo_file_async(read, "a.txt".to_string())
            .await
            .unwrap();
        assert_eq!(result.status, RepoFileStatus::Ok);
        assert_eq!(result.content, "hello\n");

        let timed_out = blocking_with_timeout(Duration::from_millis(1), || {
            std::thread::sleep(Duration::from_millis(40));
            Ok(())
        })
        .await;
        assert!(
            matches!(timed_out, Err(RpcError::Internal(message)) if message.contains("timed out"))
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
