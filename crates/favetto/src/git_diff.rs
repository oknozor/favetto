//! Read-only, repo-scoped `git diff` for the Changes surface.
//!
//! The engine shells out to plain `git`; it never links libgit2. A ref endpoint
//! resolves to its commit tree. A worktree endpoint reflects the current
//! checkout: `HEAD` plus staged, unstaged and untracked non-ignored files. To
//! read that state without touching the real index, [`worktree_tree`] builds a
//! throwaway `GIT_INDEX_FILE`, runs `read-tree`/`add -A`/`write-tree` against it,
//! and deletes it again. It creates ordinary unreachable objects (later pruned
//! by `git gc`) but no commit, branch, ref or working-tree change.
//!
//! The public surface follows the wire contract in [`favetto_core::rpc`]:
//! [`targets`] discovers refs and worktrees, [`diff`] returns a bounded file
//! summary plus an opaque revision, and [`diff_file`] re-resolves that revision
//! before returning unified hunks. Every response is bounded and every endpoint
//! is validated against the current repository before it reaches git.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use favetto_core::rpc::{
    DiffFileSummary, DiffHunk, DiffLine, DiffLineKind, DiffStatus, DiffTarget, DiffTargetId,
    DiffTargetKind, ReposDiffFileParams, ReposDiffFileResult, ReposDiffParams, ReposDiffResult,
    ReposDiffTargetsResult, RpcError,
};
use serde::{Deserialize, Serialize};

use crate::repo_read::RepoRead;

/// Maximum number of file summaries returned by one diff.
pub const MAX_FILES: usize = 500;
/// Maximum patch bytes considered for one file.
pub const MAX_FILE_BYTES: usize = 1024 * 1024;
/// Maximum hunk lines returned for one file.
pub const MAX_FILE_LINES: usize = 2_000;
/// Maximum patch bytes across one request.
pub const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// Maximum unified context lines accepted from a client.
pub const MAX_CONTEXT_LINES: u8 = 20;
/// Default unified context lines.
pub const DEFAULT_CONTEXT_LINES: u8 = 3;
/// Per-request bound for git work run on the blocking pool.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

const REVISION_PREFIX: &str = "d1.";
const ZERO_COMMIT: &str = "0000000000000000000000000000000000000000";

/// A finite target-discovery result, including the main worktree's HEAD.
struct Discovery {
    root: PathBuf,
    path: String,
    head: Option<String>,
    branch: Option<String>,
    targets: Vec<DiffTarget>,
}

/// One file parsed from `git diff --raw` plus the raw path bytes needed to feed
/// git a non-UTF-8 path back without a lossy round trip.
struct FileEntry {
    summary: DiffFileSummary,
    old_path: Vec<u8>,
    new_path: Vec<u8>,
}

/// Why an endpoint could not become a tree.
enum EndpointFailure {
    Unavailable(String),
    Internal(String),
}

/// Why git itself could not be run.
enum GitError {
    Missing,
    Spawn(String),
}

/// `repos.diff_targets`: discover refs and worktrees for `repo`.
pub fn targets(repo: &RepoRead) -> ReposDiffTargetsResult {
    if !repo.availability.available {
        return unavailable_targets(repo, repo.availability.reason.clone());
    }
    match discover(repo) {
        Ok(discovery) => ReposDiffTargetsResult {
            repo: repo.name.clone(),
            path: discovery.path,
            available: true,
            reason: None,
            head: discovery.head,
            branch: discovery.branch,
            targets: discovery.targets,
        },
        Err(reason) => unavailable_targets(repo, Some(reason)),
    }
}

/// `repos.diff`: compare two discovered endpoints directly (two-dot).
pub fn diff(repo: &RepoRead, params: &ReposDiffParams) -> Result<ReposDiffResult, RpcError> {
    if !repo.availability.available {
        return Ok(unavailable_diff(
            repo,
            repo.availability.reason.clone().unwrap_or_default(),
        ));
    }
    validate_target_id(&params.base)?;
    validate_target_id(&params.compare)?;

    let discovery = match discover(repo) {
        Ok(discovery) => discovery,
        Err(reason) => return Ok(unavailable_diff(repo, reason)),
    };

    let base = match find_target(&discovery, &params.base)? {
        Ok(target) => target,
        Err(reason) => return Ok(unavailable_diff(repo, reason)),
    };
    let compare = match find_target(&discovery, &params.compare)? {
        Ok(target) => target,
        Err(reason) => return Ok(unavailable_diff(repo, reason)),
    };

    let base_tree = match resolve_tree(&discovery.root, &base) {
        Ok(tree) => tree,
        Err(EndpointFailure::Unavailable(reason)) => return Ok(unavailable_diff(repo, reason)),
        Err(EndpointFailure::Internal(error)) => return Err(RpcError::Internal(error)),
    };
    let compare_tree = match resolve_tree(&discovery.root, &compare) {
        Ok(tree) => tree,
        Err(EndpointFailure::Unavailable(reason)) => return Ok(unavailable_diff(repo, reason)),
        Err(EndpointFailure::Internal(error)) => return Err(RpcError::Internal(error)),
    };

    let context = clamp_context(params.context_lines);
    let revision = encode_revision(&RevisionPayload {
        version: 1,
        repo: repo.name.clone(),
        base: base.id.clone(),
        compare: compare.id.clone(),
        context_lines: context,
        base_tree: base_tree.clone(),
        compare_tree: compare_tree.clone(),
    })?;
    let (entries, truncated) = summary_entries(&discovery.root, &base_tree, &compare_tree)?;

    let additions = entries.iter().map(|entry| entry.summary.additions).sum();
    let deletions = entries.iter().map(|entry| entry.summary.deletions).sum();
    Ok(ReposDiffResult {
        repo: repo.name.clone(),
        available: true,
        reason: None,
        revision,
        base: Some(base),
        compare: Some(compare),
        files: entries.into_iter().map(|entry| entry.summary).collect(),
        additions,
        deletions,
        truncated,
    })
}

/// `repos.diff_file`: verify `revision`, then return one file's unified hunks.
pub fn diff_file(
    repo: &RepoRead,
    params: &ReposDiffFileParams,
) -> Result<ReposDiffFileResult, RpcError> {
    validate_repo_path(&params.path)?;
    if !repo.availability.available {
        return Ok(unavailable_file(
            repo,
            params,
            false,
            repo.availability.reason.clone().unwrap_or_default(),
        ));
    }

    let payload = decode_revision(&params.revision)?;
    if payload.repo != repo.name {
        return Err(RpcError::InvalidParams(format!(
            "diff revision belongs to repo '{}'",
            payload.repo
        )));
    }

    let discovery = match discover(repo) {
        Ok(discovery) => discovery,
        Err(reason) => return Ok(unavailable_file(repo, params, false, reason)),
    };

    let base = match find_target(&discovery, &payload.base) {
        Ok(Ok(target)) => target,
        Ok(Err(reason)) => return Ok(unavailable_file(repo, params, true, reason)),
        Err(_) => {
            return Ok(unavailable_file(
                repo,
                params,
                true,
                "the base diff target is no longer available; refresh the file list".to_string(),
            ))
        }
    };
    let compare = match find_target(&discovery, &payload.compare) {
        Ok(Ok(target)) => target,
        Ok(Err(reason)) => return Ok(unavailable_file(repo, params, true, reason)),
        Err(_) => {
            return Ok(unavailable_file(
                repo,
                params,
                true,
                "the compare diff target is no longer available; refresh the file list".to_string(),
            ))
        }
    };

    let base_tree = match resolve_tree(&discovery.root, &base) {
        Ok(tree) => tree,
        Err(EndpointFailure::Unavailable(reason)) => {
            return Ok(unavailable_file(repo, params, true, reason))
        }
        Err(EndpointFailure::Internal(error)) => return Err(RpcError::Internal(error)),
    };
    let compare_tree = match resolve_tree(&discovery.root, &compare) {
        Ok(tree) => tree,
        Err(EndpointFailure::Unavailable(reason)) => {
            return Ok(unavailable_file(repo, params, true, reason))
        }
        Err(EndpointFailure::Internal(error)) => return Err(RpcError::Internal(error)),
    };

    let current_revision = encode_revision(&RevisionPayload {
        version: 1,
        repo: repo.name.clone(),
        base: base.id.clone(),
        compare: compare.id.clone(),
        context_lines: payload.context_lines,
        base_tree: base_tree.clone(),
        compare_tree: compare_tree.clone(),
    })?;
    if base_tree != payload.base_tree || compare_tree != payload.compare_tree {
        let mut result = unavailable_file(
            repo,
            params,
            true,
            "the diff changed since this revision; refresh the file list".to_string(),
        );
        result.revision = current_revision;
        return Ok(result);
    }

    let (entries, _) = summary_entries(&discovery.root, &base_tree, &compare_tree)?;
    let Some(entry) = entries
        .into_iter()
        .find(|entry| entry.summary.path == params.path)
    else {
        return Err(RpcError::InvalidParams(format!(
            "path '{}' is not in this diff revision",
            params.path
        )));
    };

    let mut file = entry.summary.clone();
    if file.binary {
        return Ok(ReposDiffFileResult {
            repo: repo.name.clone(),
            revision: params.revision.clone(),
            path: params.path.clone(),
            available: true,
            stale: false,
            reason: None,
            file: Some(file),
            hunks: Vec::new(),
            crlf: false,
            truncated: false,
        });
    }

    let context = clamp_context(params.context_lines.or(Some(payload.context_lines)));
    let (hunks, crlf, truncated) =
        patch_for_file(&discovery.root, &base_tree, &compare_tree, &entry, context)?;
    file.truncated = truncated;
    Ok(ReposDiffFileResult {
        repo: repo.name.clone(),
        revision: params.revision.clone(),
        path: params.path.clone(),
        available: true,
        stale: false,
        reason: None,
        file: Some(file),
        hunks,
        crlf,
        truncated,
    })
}

/// Run [`targets`] on the blocking pool under the per-request timeout.
pub async fn targets_async(repo: RepoRead) -> Result<ReposDiffTargetsResult, RpcError> {
    blocking(move || Ok(targets(&repo))).await
}

/// Run [`diff`] on the blocking pool under the per-request timeout.
pub async fn diff_async(
    repo: RepoRead,
    params: ReposDiffParams,
) -> Result<ReposDiffResult, RpcError> {
    blocking(move || diff(&repo, &params)).await
}

/// Run [`diff_file`] on the blocking pool under the per-request timeout.
pub async fn diff_file_async(
    repo: RepoRead,
    params: ReposDiffFileParams,
) -> Result<ReposDiffFileResult, RpcError> {
    blocking(move || diff_file(&repo, &params)).await
}

async fn blocking<T, F>(work: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, RpcError> + Send + 'static,
{
    match tokio::time::timeout(REQUEST_TIMEOUT, tokio::task::spawn_blocking(work)).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(RpcError::Internal(format!("git diff task failed: {error}"))),
        Err(_) => Err(RpcError::Internal(
            "git diff timed out after 10 seconds".to_string(),
        )),
    }
}

/// Clamp client context to the documented `0..=20` window.
pub fn clamp_context(value: Option<u8>) -> u8 {
    value
        .unwrap_or(DEFAULT_CONTEXT_LINES)
        .min(MAX_CONTEXT_LINES)
}

fn unavailable_targets(repo: &RepoRead, reason: Option<String>) -> ReposDiffTargetsResult {
    ReposDiffTargetsResult {
        repo: repo.name.clone(),
        path: repo.cwd.to_string_lossy().into_owned(),
        available: false,
        reason,
        head: None,
        branch: None,
        targets: Vec::new(),
    }
}

fn unavailable_diff(repo: &RepoRead, reason: String) -> ReposDiffResult {
    ReposDiffResult {
        repo: repo.name.clone(),
        available: false,
        reason: Some(reason),
        revision: String::new(),
        base: None,
        compare: None,
        files: Vec::new(),
        additions: 0,
        deletions: 0,
        truncated: false,
    }
}

fn unavailable_file(
    repo: &RepoRead,
    params: &ReposDiffFileParams,
    stale: bool,
    reason: String,
) -> ReposDiffFileResult {
    ReposDiffFileResult {
        repo: repo.name.clone(),
        revision: params.revision.clone(),
        path: params.path.clone(),
        available: false,
        stale,
        reason: Some(reason),
        file: None,
        hunks: Vec::new(),
        crlf: false,
        truncated: false,
    }
}

fn validate_target_id(id: &DiffTargetId) -> Result<(), RpcError> {
    match id {
        DiffTargetId::Ref { name } => {
            if name.is_empty()
                || name.starts_with('-')
                || name.contains('\0')
                || !(name.starts_with("refs/heads/")
                    || name.starts_with("refs/remotes/")
                    || name.starts_with("refs/tags/"))
            {
                return Err(RpcError::InvalidParams(
                    "diff ref must be a full refs/heads, refs/remotes or refs/tags name"
                        .to_string(),
                ));
            }
        }
        DiffTargetId::Worktree { path } => {
            if path.is_empty() || path.starts_with('-') || path.contains('\0') {
                return Err(RpcError::InvalidParams(
                    "diff worktree path is not valid".to_string(),
                ));
            }
        }
    }
    Ok(())
}

fn validate_repo_path(path: &str) -> Result<(), RpcError> {
    if path.is_empty() || path.starts_with('-') || path.contains('\0') {
        return Err(RpcError::InvalidParams(
            "diff path must be a non-empty repo-relative path".to_string(),
        ));
    }
    let mut saw_normal = false;
    for component in Path::new(path).components() {
        match component {
            Component::Normal(_) => saw_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(RpcError::InvalidParams(
                    "diff path must stay inside the repository".to_string(),
                ));
            }
        }
    }
    if !saw_normal {
        return Err(RpcError::InvalidParams(
            "diff path must name a file".to_string(),
        ));
    }
    Ok(())
}

/// Discover the checkout root, refs and worktrees, or explain why it is not a
/// readable git working tree. The error string is a display reason, not an
/// internal error: callers turn it into `available: false`.
fn discover(repo: &RepoRead) -> Result<Discovery, String> {
    let root = match run_git(&repo.cwd, ["rev-parse", "--show-toplevel"]) {
        Ok(output) if output.status.success() => {
            let value = trimmed(&output.stdout);
            if value.is_empty() {
                repo.cwd.clone()
            } else {
                PathBuf::from(value)
            }
        }
        Ok(_) => return Err("not a git working tree".to_string()),
        Err(GitError::Missing) => return Err("git executable is not available".to_string()),
        Err(GitError::Spawn(error)) => return Err(format!("could not run git: {error}")),
    };

    let head = run_git(&root, ["rev-parse", "--short", "HEAD"])
        .ok()
        .filter(|output| output.status.success())
        .map(|output| trimmed(&output.stdout))
        .filter(|value| !value.is_empty());
    let branch = run_git(&root, ["symbolic-ref", "--short", "-q", "HEAD"])
        .ok()
        .filter(|output| output.status.success())
        .map(|output| trimmed(&output.stdout))
        .filter(|value| !value.is_empty());

    let mut refs = read_refs(&root)?;
    let mut worktrees = read_worktrees(&root)?;
    worktrees.sort_by_key(|worktree| worktree.0);
    let mut targets: Vec<DiffTarget> = worktrees.into_iter().map(|(_, target)| target).collect();
    refs.sort_by(|a, b| {
        target_kind_order(a.kind)
            .cmp(&target_kind_order(b.kind))
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| target_name(&a.id).cmp(target_name(&b.id)))
    });
    targets.extend(refs);

    Ok(Discovery {
        path: root.to_string_lossy().into_owned(),
        root,
        head,
        branch,
        targets,
    })
}

fn target_kind_order(kind: DiffTargetKind) -> u8 {
    match kind {
        DiffTargetKind::Worktree => 0,
        DiffTargetKind::Branch => 1,
        DiffTargetKind::RemoteBranch => 2,
        DiffTargetKind::Tag => 3,
    }
}

fn target_name(id: &DiffTargetId) -> &str {
    match id {
        DiffTargetId::Ref { name } => name,
        DiffTargetId::Worktree { path } => path,
    }
}

fn read_refs(root: &Path) -> Result<Vec<DiffTarget>, String> {
    let output = run_git(
        root,
        [
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(*objectname)%00%(objecttype)%00%(*objecttype)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )
    .map_err(|error| git_reason("list refs", error))?;
    if !output.status.success() {
        return Err(format!("could not list refs: {}", output_message(&output)));
    }

    let mut targets = Vec::new();
    for line in output.stdout.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = line.split(|byte| *byte == 0).collect();
        if fields.len() < 5 {
            continue;
        }
        let refname = String::from_utf8_lossy(fields[0]).into_owned();
        let objectname = String::from_utf8_lossy(fields[1]).into_owned();
        let peeled_name = String::from_utf8_lossy(fields[2]).into_owned();
        let objecttype = String::from_utf8_lossy(fields[3]).into_owned();
        let peeled_type = String::from_utf8_lossy(fields[4]).into_owned();

        let (kind, label) = if let Some(label) = refname.strip_prefix("refs/heads/") {
            (DiffTargetKind::Branch, label.to_string())
        } else if let Some(label) = refname.strip_prefix("refs/remotes/") {
            (DiffTargetKind::RemoteBranch, label.to_string())
        } else if let Some(label) = refname.strip_prefix("refs/tags/") {
            (DiffTargetKind::Tag, label.to_string())
        } else {
            continue;
        };

        let commit = if peeled_type == "commit" && !peeled_name.is_empty() {
            peeled_name
        } else if objecttype == "commit" {
            objectname
        } else {
            String::new()
        };
        let unavailable = commit.is_empty();
        targets.push(DiffTarget {
            id: DiffTargetId::Ref { name: refname },
            kind,
            label,
            short_commit: short_commit(&commit),
            commit,
            branch: None,
            path: None,
            dirty: false,
            unavailable,
            reason: unavailable.then(|| "ref does not point to a commit".to_string()),
        });
    }
    Ok(targets)
}

/// Parse `git worktree list --porcelain`, keeping the main worktree first and
/// then sorting linked worktrees by their exact reported path.
fn read_worktrees(root: &Path) -> Result<Vec<(usize, DiffTarget)>, String> {
    let output = run_git(root, ["worktree", "list", "--porcelain"])
        .map_err(|error| git_reason("list worktrees", error))?;
    if !output.status.success() {
        return Err(format!(
            "could not list worktrees: {}",
            output_message(&output)
        ));
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut blocks: Vec<WorktreeBlock> = Vec::new();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            blocks.push(WorktreeBlock {
                path: path.to_string(),
                ..WorktreeBlock::default()
            });
        } else if let Some(block) = blocks.last_mut() {
            if let Some(head) = line.strip_prefix("HEAD ") {
                block.head = Some(head.to_string());
            } else if let Some(branch) = line.strip_prefix("branch ") {
                block.branch = Some(branch.to_string());
            } else if line == "bare" {
                block.bare = true;
            } else if let Some(reason) = line.strip_prefix("prunable ") {
                block.prunable = Some(reason.to_string());
            }
        }
    }

    let mut worktrees = Vec::new();
    for (index, block) in blocks.into_iter().enumerate() {
        let path = PathBuf::from(&block.path);
        let mut reason = None;
        let mut unavailable = false;
        if block.bare {
            unavailable = true;
            reason = Some("bare worktree has no working tree".to_string());
        } else if !path.is_dir() {
            unavailable = true;
            reason = Some("worktree directory is missing".to_string());
        } else if let Some(prunable) = &block.prunable {
            unavailable = true;
            reason = Some(format!("worktree is prunable: {prunable}"));
        }

        let commit = block
            .head
            .filter(|head| head != ZERO_COMMIT)
            .unwrap_or_default();
        if commit.is_empty() && !unavailable {
            unavailable = true;
            reason = Some("worktree has no commits yet".to_string());
        }
        let short = short_commit(&commit);
        let branch = block
            .branch
            .as_deref()
            .and_then(|branch| branch.strip_prefix("refs/heads/"))
            .map(str::to_string);
        let base_label = branch.clone().unwrap_or_else(|| {
            format!(
                "detached {}",
                if short.is_empty() { "HEAD" } else { &short }
            )
        });
        let directory = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| block.path.clone());
        let label = format!("{base_label} ({directory})");

        let dirty = if unavailable {
            false
        } else {
            match worktree_dirty(&path) {
                Ok(dirty) => dirty,
                Err(error) => {
                    unavailable = true;
                    reason = Some(error);
                    false
                }
            }
        };

        worktrees.push((
            index,
            DiffTarget {
                id: DiffTargetId::Worktree {
                    path: block.path.clone(),
                },
                kind: DiffTargetKind::Worktree,
                label,
                commit,
                short_commit: short,
                branch,
                path: Some(block.path),
                dirty,
                unavailable,
                reason,
            },
        ));
    }
    // The main worktree is first in git's output; keep it first, then order the
    // linked worktrees by the exact path git reported.
    worktrees.sort_by(|a, b| {
        let a_main = if a.0 == 0 { 0 } else { 1 };
        let b_main = if b.0 == 0 { 0 } else { 1 };
        a_main
            .cmp(&b_main)
            .then_with(|| target_name(&a.1.id).cmp(target_name(&b.1.id)))
    });
    Ok(worktrees)
}

#[derive(Default)]
struct WorktreeBlock {
    path: String,
    head: Option<String>,
    branch: Option<String>,
    bare: bool,
    prunable: Option<String>,
}

fn worktree_dirty(path: &Path) -> Result<bool, String> {
    let output = run_git(
        path,
        ["status", "--porcelain=v2", "-z", "--untracked-files=normal"],
    )
    .map_err(|error| git_reason("read worktree status", error))?;
    if !output.status.success() {
        return Err(format!(
            "could not read worktree status: {}",
            output_message(&output)
        ));
    }
    Ok(!output.stdout.is_empty())
}

/// Find exactly the discovered target named by `id`; never resolve a ref or
/// path the repository did not just report.
fn find_target(
    discovery: &Discovery,
    id: &DiffTargetId,
) -> Result<Result<DiffTarget, String>, RpcError> {
    let found = discovery
        .targets
        .iter()
        .find(|target| same_target(&target.id, id))
        .cloned();
    match found {
        None => Err(RpcError::InvalidParams(
            "diff target is not present in this repository".to_string(),
        )),
        Some(target) if target.unavailable => Ok(Err(target
            .reason
            .unwrap_or_else(|| "diff target is unavailable".to_string()))),
        Some(target) => Ok(Ok(target)),
    }
}

fn same_target(left: &DiffTargetId, right: &DiffTargetId) -> bool {
    match (left, right) {
        (DiffTargetId::Ref { name: left }, DiffTargetId::Ref { name: right }) => left == right,
        (DiffTargetId::Worktree { path: left }, DiffTargetId::Worktree { path: right }) => {
            left == right
        }
        _ => false,
    }
}

fn resolve_tree(root: &Path, target: &DiffTarget) -> Result<String, EndpointFailure> {
    if target.unavailable {
        return Err(EndpointFailure::Unavailable(
            target
                .reason
                .clone()
                .unwrap_or_else(|| "diff target is unavailable".to_string()),
        ));
    }
    match &target.id {
        DiffTargetId::Ref { .. } => {
            if target.commit.is_empty() {
                return Err(EndpointFailure::Unavailable(
                    "ref does not point to a commit".to_string(),
                ));
            }
            let expression = format!("{}^{{tree}}", target.commit);
            match run_git(root, ["rev-parse", "--verify", "--quiet", &expression]) {
                Ok(output) if output.status.success() => Ok(trimmed(&output.stdout)),
                Ok(_) => Err(EndpointFailure::Unavailable(
                    "ref no longer resolves to a tree".to_string(),
                )),
                Err(GitError::Missing) => Err(EndpointFailure::Internal(
                    "git executable is not available".to_string(),
                )),
                Err(GitError::Spawn(error)) => Err(EndpointFailure::Internal(format!(
                    "could not resolve diff ref: {error}"
                ))),
            }
        }
        DiffTargetId::Worktree { path } => {
            let worktree = Path::new(path);
            worktree_tree(worktree, target.dirty).map_err(EndpointFailure::Unavailable)
        }
    }
}

/// Resolve a worktree's current tree, building a throwaway index when dirty.
fn worktree_tree(path: &Path, dirty: bool) -> Result<String, String> {
    if !path.is_dir() {
        return Err("worktree directory is missing".to_string());
    }
    let head = match run_git(path, ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]) {
        Ok(output) if output.status.success() => trimmed(&output.stdout),
        Ok(_) => return Err("worktree has no commits yet".to_string()),
        Err(error) => return Err(git_reason("resolve worktree HEAD", error)),
    };
    if !dirty {
        return tree_of_commit(path, &head);
    }

    let index = TempIndex::new()?;
    let index_value: &OsStr = index.path.as_os_str();
    let env = [("GIT_INDEX_FILE", index_value)];
    for args in [
        &["read-tree", "HEAD"][..],
        &["add", "-A", "--", "."][..],
        &["write-tree"][..],
    ] {
        let is_write_tree = args == ["write-tree"];
        let output = run_git_with_env(path, args.iter().copied(), &env)
            .map_err(|error| git_reason("build worktree tree", error))?;
        if !output.status.success() {
            return Err(format!(
                "could not build worktree tree: {}",
                output_message(&output)
            ));
        }
        if is_write_tree {
            return Ok(trimmed(&output.stdout));
        }
    }
    // The loop always returns on `write-tree`.
    Err("could not build worktree tree".to_string())
}

fn tree_of_commit(path: &Path, commit: &str) -> Result<String, String> {
    let expression = format!("{commit}^{{tree}}");
    match run_git(path, ["rev-parse", "--verify", "--quiet", &expression]) {
        Ok(output) if output.status.success() => Ok(trimmed(&output.stdout)),
        Ok(_) => Err("worktree HEAD no longer resolves to a tree".to_string()),
        Err(error) => Err(git_reason("resolve worktree tree", error)),
    }
}

/// Delete the throwaway index and any lock file, whatever the outcome.
struct TempIndex {
    path: PathBuf,
}

impl TempIndex {
    fn new() -> Result<Self, String> {
        let path =
            std::env::temp_dir().join(format!("favetto-diff-index-{}", uuid::Uuid::new_v4()));
        Ok(Self { path })
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let lock = self.path.with_file_name(format!(
            "{}.lock",
            self.path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
        let _ = std::fs::remove_file(lock);
    }
}

fn summary_entries(
    root: &Path,
    base_tree: &str,
    compare_tree: &str,
) -> Result<(Vec<FileEntry>, bool), RpcError> {
    let raw = run_diff(root, "--raw", None, base_tree, compare_tree)?;
    let numstat = run_diff(root, "--numstat", None, base_tree, compare_tree)?;
    let numstat = parse_numstat(&numstat);
    let mut entries = parse_raw(&raw, &numstat);
    let truncated = entries.len() > MAX_FILES;
    entries.truncate(MAX_FILES);
    Ok((entries, truncated))
}

fn run_diff(
    root: &Path,
    kind: &str,
    context: Option<u8>,
    base_tree: &str,
    compare_tree: &str,
) -> Result<Vec<u8>, RpcError> {
    let mut args: Vec<OsString> = vec![
        "diff".into(),
        kind.into(),
        "-z".into(),
        "-M".into(),
        "-C".into(),
        "--no-ext-diff".into(),
        "--no-textconv".into(),
    ];
    if let Some(context) = context {
        args.push(format!("--unified={context}").into());
    }
    args.push(base_tree.into());
    args.push(compare_tree.into());
    let output = run_git(root, args).map_err(|error| git_internal("compute diff", error))?;
    if !output.status.success() {
        return Err(RpcError::Internal(format!(
            "git diff failed: {}",
            output_message(&output)
        )));
    }
    Ok(output.stdout)
}

fn parse_raw(raw: &[u8], numstat: &HashMap<Vec<u8>, (Option<u64>, Option<u64>)>) -> Vec<FileEntry> {
    let tokens: Vec<&[u8]> = raw.split(|byte| *byte == 0).collect();
    let mut entries = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let header = tokens[index];
        if !header.starts_with(b":") {
            index += 1;
            continue;
        }
        let fields: Vec<&[u8]> = header
            .split(|byte| *byte == b' ')
            .filter(|field| !field.is_empty())
            .collect();
        if fields.len() < 5 {
            break;
        }
        let old_mode =
            String::from_utf8_lossy(fields[0].strip_prefix(b":").unwrap_or(fields[0])).into_owned();
        let new_mode = String::from_utf8_lossy(fields[1]).into_owned();
        let status_code = fields[4].first().copied().unwrap_or(b'M');
        index += 1;

        let (status, old_path, new_path) = match status_code {
            b'R' | b'C' => {
                let Some(old) = tokens.get(index) else { break };
                let Some(new) = tokens.get(index + 1) else {
                    break;
                };
                index += 2;
                (
                    if status_code == b'R' {
                        DiffStatus::Renamed
                    } else {
                        DiffStatus::Copied
                    },
                    Some((*old).to_vec()),
                    (*new).to_vec(),
                )
            }
            code => {
                let Some(path) = tokens.get(index) else { break };
                index += 1;
                let status = match code {
                    b'A' => DiffStatus::Added,
                    b'D' => DiffStatus::Deleted,
                    b'T' => DiffStatus::TypeChanged,
                    b'U' => DiffStatus::Unmerged,
                    _ => DiffStatus::Modified,
                };
                (status, None, (*path).to_vec())
            }
        };

        let (additions, deletions) = numstat
            .get(&new_path)
            .copied()
            .unwrap_or((Some(0), Some(0)));
        let (path, non_utf8) = display_path(&new_path);
        let old_display = old_path.as_ref().map(|path| display_path(path).0);
        entries.push(FileEntry {
            summary: DiffFileSummary {
                path,
                old_path: old_display,
                status,
                binary: additions.is_none(),
                additions: additions.unwrap_or(0),
                deletions: deletions.unwrap_or(0),
                mode_changed: old_mode != new_mode && old_mode != "000000" && new_mode != "000000",
                non_utf8,
                symlink: old_mode == "120000" || new_mode == "120000",
                submodule: old_mode == "160000" || new_mode == "160000",
                truncated: false,
            },
            old_path: old_path.unwrap_or_default(),
            new_path,
        });
    }
    entries
}

fn parse_numstat(raw: &[u8]) -> HashMap<Vec<u8>, (Option<u64>, Option<u64>)> {
    let tokens: Vec<&[u8]> = raw.split(|byte| *byte == 0).collect();
    let mut map = HashMap::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        if token.is_empty() {
            index += 1;
            continue;
        }
        let Some(first) = token.iter().position(|byte| *byte == b'\t') else {
            index += 1;
            continue;
        };
        let Some(second_offset) = token[first + 1..].iter().position(|byte| *byte == b'\t') else {
            index += 1;
            continue;
        };
        let second = first + 1 + second_offset;
        let additions = parse_count(&token[..first]);
        let deletions = parse_count(&token[first + 1..second]);
        let path = &token[second + 1..];
        if path.is_empty() {
            // Rename/copy records are `add\tdel\t\0old\0new\0`.
            if index + 2 < tokens.len() {
                map.insert(tokens[index + 2].to_vec(), (additions, deletions));
                index += 3;
            } else {
                break;
            }
        } else {
            map.insert(path.to_vec(), (additions, deletions));
            index += 1;
        }
    }
    map
}

fn parse_count(bytes: &[u8]) -> Option<u64> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn display_path(bytes: &[u8]) -> (String, bool) {
    match std::str::from_utf8(bytes) {
        Ok(path) => (path.to_string(), false),
        Err(_) => (String::from_utf8_lossy(bytes).into_owned(), true),
    }
}

fn patch_for_file(
    root: &Path,
    base_tree: &str,
    compare_tree: &str,
    entry: &FileEntry,
    context: u8,
) -> Result<(Vec<DiffHunk>, bool, bool), RpcError> {
    let mut args: Vec<OsString> = vec![
        "diff".into(),
        "--no-color".into(),
        "--no-ext-diff".into(),
        "--no-textconv".into(),
        format!("--unified={context}").into(),
        "-M".into(),
        "-C".into(),
        base_tree.into(),
        compare_tree.into(),
        "--".into(),
    ];
    args.push(path_argument(&entry.new_path));
    if !entry.old_path.is_empty() && entry.old_path != entry.new_path {
        args.push(path_argument(&entry.old_path));
    }
    let limit = MAX_FILE_BYTES.min(MAX_TOTAL_BYTES);
    let (bytes, bytes_truncated) = run_git_bounded(root, args, limit)
        .map_err(|error| git_internal("load diff file", error))?;
    let (hunks, crlf, line_truncated) = parse_patch(&bytes, bytes_truncated);
    Ok((hunks, crlf, bytes_truncated || line_truncated))
}

fn parse_patch(bytes: &[u8], bytes_truncated: bool) -> (Vec<DiffHunk>, bool, bool) {
    let mut data = bytes;
    if !data.ends_with(b"\n") {
        if let Some(last_newline) = data.iter().rposition(|byte| *byte == b'\n') {
            data = &data[..=last_newline];
        } else {
            data = &[];
        }
    }
    let mut raw_lines: Vec<&[u8]> = data.split(|byte| *byte == b'\n').collect();
    if data.ends_with(b"\n") {
        raw_lines.pop();
    }

    let mut hunks = Vec::new();
    let mut current: Option<DiffHunk> = None;
    let mut old_lineno = 0u32;
    let mut new_lineno = 0u32;
    let mut line_count = 0usize;
    let mut truncated = bytes_truncated;
    let mut crlf = false;

    for raw in raw_lines {
        if line_count >= MAX_FILE_LINES {
            truncated = true;
            break;
        }
        if raw.starts_with(b"@@") {
            if let Some(hunk) = current.take() {
                hunks.push(hunk);
            }
            if let Some((old_start, old_len, new_start, new_len, section)) = parse_hunk_header(raw)
            {
                old_lineno = old_start;
                new_lineno = new_start;
                current = Some(DiffHunk {
                    old_start,
                    old_len,
                    new_start,
                    new_len,
                    section,
                    lines: Vec::new(),
                });
                line_count += 1;
            }
            continue;
        }

        let Some(hunk) = current.as_mut() else {
            continue;
        };
        if raw == b"\\ No newline at end of file" {
            if let Some(line) = hunk.lines.last_mut() {
                line.no_newline = true;
            }
            continue;
        }
        if raw.is_empty() {
            continue;
        }
        let marker = raw[0];
        let mut text = &raw[1..];
        if text.ends_with(b"\r") {
            text = &text[..text.len() - 1];
            crlf = true;
        }
        let (kind, old, new) = match marker {
            b' ' => (DiffLineKind::Context, Some(old_lineno), Some(new_lineno)),
            b'+' => (DiffLineKind::Added, None, Some(new_lineno)),
            b'-' => (DiffLineKind::Removed, Some(old_lineno), None),
            _ => continue,
        };
        hunk.lines.push(DiffLine {
            kind,
            old_lineno: old,
            new_lineno: new,
            text: String::from_utf8_lossy(text).into_owned(),
            no_newline: false,
        });
        line_count += 1;
        match kind {
            DiffLineKind::Context => {
                old_lineno = old_lineno.saturating_add(1);
                new_lineno = new_lineno.saturating_add(1);
            }
            DiffLineKind::Added => new_lineno = new_lineno.saturating_add(1),
            DiffLineKind::Removed => old_lineno = old_lineno.saturating_add(1),
        }
    }
    if let Some(hunk) = current {
        hunks.push(hunk);
    }
    (hunks, crlf, truncated)
}

fn parse_hunk_header(raw: &[u8]) -> Option<(u32, u32, u32, u32, Option<String>)> {
    let line = std::str::from_utf8(raw).ok()?;
    let rest = line.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let ranges = &rest[..end];
    let section = rest[end + 3..].trim();
    let mut parts = ranges.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let (old_start, old_len) = parse_range(old)?;
    let (new_start, new_len) = parse_range(new)?;
    Some((
        old_start,
        old_len,
        new_start,
        new_len,
        (!section.is_empty()).then(|| section.to_string()),
    ))
}

fn parse_range(raw: &str) -> Option<(u32, u32)> {
    let (start, len) = match raw.split_once(',') {
        Some((start, len)) => (start, len),
        None => (raw, "1"),
    };
    Some((start.parse().ok()?, len.parse().ok()?))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RevisionPayload {
    version: u8,
    repo: String,
    base: DiffTargetId,
    compare: DiffTargetId,
    context_lines: u8,
    base_tree: String,
    compare_tree: String,
}

fn encode_revision(payload: &RevisionPayload) -> Result<String, RpcError> {
    let bytes = serde_json::to_vec(payload)
        .map_err(|error| RpcError::Internal(format!("could not encode diff revision: {error}")))?;
    Ok(format!(
        "{REVISION_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(bytes)
    ))
}

fn decode_revision(revision: &str) -> Result<RevisionPayload, RpcError> {
    let encoded = revision
        .strip_prefix(REVISION_PREFIX)
        .ok_or_else(|| RpcError::InvalidParams("invalid diff revision".to_string()))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| RpcError::InvalidParams("invalid diff revision".to_string()))?;
    let payload: RevisionPayload = serde_json::from_slice(&bytes)
        .map_err(|_| RpcError::InvalidParams("invalid diff revision".to_string()))?;
    if payload.version != 1 {
        return Err(RpcError::InvalidParams(
            "unsupported diff revision".to_string(),
        ));
    }
    Ok(payload)
}

fn short_commit(commit: &str) -> String {
    if commit.is_empty() {
        String::new()
    } else {
        commit.get(..7).unwrap_or(commit).to_string()
    }
}

fn trimmed(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches(['\n', '\r'])
        .to_string()
}

fn output_message(output: &Output) -> String {
    let message = trimmed(&output.stderr);
    if message.is_empty() {
        format!("git exited with {}", output.status)
    } else {
        message
    }
}

fn git_reason(context: &str, error: GitError) -> String {
    match error {
        GitError::Missing => "git executable is not available".to_string(),
        GitError::Spawn(error) => format!("{context}: {error}"),
    }
}

fn git_internal(context: &str, error: GitError) -> RpcError {
    RpcError::Internal(git_reason(context, error))
}

fn git_command(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(cwd)
        .arg("-c")
        .arg("core.quotepath=false")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("gc.auto=0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    command
}

fn run_git<I, S>(cwd: &Path, args: I) -> Result<Output, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    run_git_with_env(cwd, args, &[])
}

fn run_git_with_env<I, S>(cwd: &Path, args: I, envs: &[(&str, &OsStr)]) -> Result<Output, GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = git_command(cwd);
    command.args(args);
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().map_err(spawn_error)
}

fn run_git_bounded<I, S>(cwd: &Path, args: I, limit: usize) -> Result<(Vec<u8>, bool), GitError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = git_command(cwd);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(spawn_error)?;
    let Some(mut stdout) = child.stdout.take() else {
        return Err(GitError::Spawn("git stdout was not captured".to_string()));
    };
    let mut stderr = child.stderr.take();
    let mut bytes = Vec::new();
    if let Err(error) = stdout
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GitError::Spawn(error.to_string()));
    }
    drop(stdout);
    let status = child.wait().map_err(spawn_error)?;
    let mut error_bytes = Vec::new();
    if let Some(stderr) = stderr.as_mut() {
        let _ = stderr.read_to_end(&mut error_bytes);
    }
    let truncated = bytes.len() > limit;
    if truncated {
        bytes.truncate(limit);
    }
    if !status.success() && !truncated {
        let message = trimmed(&error_bytes);
        return Err(GitError::Spawn(if message.is_empty() {
            format!("git exited with {status}")
        } else {
            message
        }));
    }
    Ok((bytes, truncated))
}

fn spawn_error(error: std::io::Error) -> GitError {
    if error.kind() == std::io::ErrorKind::NotFound {
        GitError::Missing
    } else {
        GitError::Spawn(error.to_string())
    }
}

#[cfg(unix)]
fn path_argument(path: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(path.to_vec())
}

#[cfg(not(unix))]
fn path_argument(path: &[u8]) -> OsString {
    OsString::from(String::from_utf8_lossy(path).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_is_defaulted_and_clamped() {
        assert_eq!(clamp_context(None), DEFAULT_CONTEXT_LINES);
        assert_eq!(clamp_context(Some(0)), 0);
        assert_eq!(clamp_context(Some(20)), 20);
        assert_eq!(clamp_context(Some(99)), MAX_CONTEXT_LINES);
    }

    #[test]
    fn hunk_headers_accept_omitted_lengths_and_sections() {
        assert_eq!(
            parse_hunk_header(b"@@ -10,6 +10,8 @@ fn main() {"),
            Some((10, 6, 10, 8, Some("fn main() {".to_string())))
        );
        assert_eq!(parse_hunk_header(b"@@ -1 +2 @@"), Some((1, 1, 2, 1, None)));
        assert_eq!(parse_hunk_header(b"not a hunk"), None);
    }

    use std::path::Path;
    use std::process::Command;

    use favetto_core::rpc::RepoAvailability;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "favetto-git-diff-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git(repo: &Path, args: &[&str]) {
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

    fn git_stdout(repo: &Path, args: &[&str]) -> String {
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
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn init_repo(root: &Path, name: &str) -> PathBuf {
        let repo = root.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Favetto Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        repo
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn commit(repo: &Path, message: &str) {
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-qm", message]);
    }

    fn repo_read(name: &str, path: &Path) -> RepoRead {
        RepoRead {
            name: name.to_string(),
            cwd: path.to_path_buf(),
            availability: RepoAvailability {
                available: true,
                reason: None,
            },
        }
    }

    fn ref_target(name: &str) -> DiffTargetId {
        DiffTargetId::Ref {
            name: name.to_string(),
        }
    }

    fn worktree_target(path: &Path) -> DiffTargetId {
        DiffTargetId::Worktree {
            path: path.to_string_lossy().into_owned(),
        }
    }

    fn target<'a>(targets: &'a ReposDiffTargetsResult, id: &DiffTargetId) -> &'a DiffTarget {
        targets
            .targets
            .iter()
            .find(|target| same_target(&target.id, id))
            .expect("target is discovered")
    }

    #[test]
    fn targets_discover_refs_tags_and_worktrees_deterministically() {
        let root = temp_dir("targets");
        let repo = init_repo(&root, "repo");
        write(&repo.join("a.txt"), "one\n");
        commit(&repo, "initial");
        let first = git_stdout(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["branch", "feature"]);
        git(&repo, &["update-ref", "refs/remotes/origin/main", &first]);
        git(&repo, &["tag", "v1"]);
        git(&repo, &["tag", "-a", "v2", "-m", "release"]);

        let linked = root.join("linked");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt-branch",
                linked.to_str().unwrap(),
            ],
        );
        write(&repo.join("a.txt"), "dirty\n");
        write(&repo.join("untracked.txt"), "new\n");
        write(&linked.join("linked.txt"), "new\n");

        let result = targets(&repo_read("repo", &repo));
        assert!(result.available, "{:?}", result.reason);
        assert_eq!(result.branch.as_deref(), Some("main"));
        assert_eq!(result.head.as_deref(), Some(&first[..7]));
        assert_eq!(result.path, repo.to_string_lossy());

        let worktrees: Vec<&DiffTarget> = result
            .targets
            .iter()
            .filter(|target| target.kind == DiffTargetKind::Worktree)
            .collect();
        assert_eq!(worktrees.len(), 2, "{:?}", result.targets);
        assert_eq!(
            worktrees[0].path.as_deref(),
            Some(repo.to_string_lossy().as_ref())
        );
        assert_eq!(
            worktrees[1].path.as_deref(),
            Some(linked.to_string_lossy().as_ref())
        );
        assert!(worktrees[0].dirty);
        assert!(worktrees[1].dirty);
        assert_eq!(worktrees[0].branch.as_deref(), Some("main"));
        assert_eq!(worktrees[1].branch.as_deref(), Some("wt-branch"));

        let branches: Vec<&str> = result
            .targets
            .iter()
            .filter(|target| target.kind == DiffTargetKind::Branch)
            .map(|target| target.label.as_str())
            .collect();
        assert_eq!(branches, vec!["feature", "main", "wt-branch"]);
        let remote: Vec<&str> = result
            .targets
            .iter()
            .filter(|target| target.kind == DiffTargetKind::RemoteBranch)
            .map(|target| target.label.as_str())
            .collect();
        assert_eq!(remote, vec!["origin/main"]);
        let tags: Vec<&str> = result
            .targets
            .iter()
            .filter(|target| target.kind == DiffTargetKind::Tag)
            .map(|target| target.label.as_str())
            .collect();
        assert_eq!(tags, vec!["v1", "v2"]);
        for target in &result.targets {
            if !target.unavailable {
                assert_eq!(target.commit.len(), 40, "{target:?}");
                assert_eq!(target.short_commit, target.commit[..7]);
            }
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn worktree_endpoint_includes_staged_unstaged_and_untracked_but_is_read_only() {
        let root = temp_dir("worktree");
        let repo = init_repo(&root, "repo");
        write(&repo.join(".gitignore"), "*.log\nignored/\n");
        write(&repo.join("a.txt"), "one\n");
        write(&repo.join("tracked.txt"), "tracked\n");
        commit(&repo, "initial");

        write(&repo.join("a.txt"), "two\n");
        git(&repo, &["add", "a.txt"]);
        write(&repo.join("b.txt"), "new file\n");
        write(&repo.join("c.txt"), "staged then edited\n");
        git(&repo, &["add", "c.txt"]);
        write(&repo.join("c.txt"), "staged then edited again\n");
        write(&repo.join("ignored.log"), "ignored\n");
        write(&repo.join("ignored/secret.txt"), "ignored\n");

        let index_path = git_stdout(&repo, &["rev-parse", "--git-path", "index"]);
        let index_before = std::fs::read(repo.join(&index_path)).unwrap();
        let head_before = git_stdout(&repo, &["rev-parse", "HEAD"]);
        let refs_before = git_stdout(
            &repo,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        );
        let status_before = git_stdout(
            &repo,
            &["status", "--porcelain=v2", "--untracked-files=normal"],
        );
        let worktrees_before = git_stdout(&repo, &["worktree", "list", "--porcelain"]);
        let a_before = std::fs::read(repo.join("a.txt")).unwrap();
        let c_before = std::fs::read(repo.join("c.txt")).unwrap();

        let read = repo_read("repo", &repo);
        let targets = targets(&read);
        assert!(targets.available, "{:?}", targets.reason);
        let params = ReposDiffParams {
            repo: Some("repo".to_string()),
            base: ref_target("refs/heads/main"),
            compare: worktree_target(&repo),
            context_lines: None,
        };
        let diff = diff(&read, &params).unwrap();
        assert!(diff.available, "{:?}", diff.reason);
        let paths: Vec<&str> = diff.files.iter().map(|file| file.path.as_str()).collect();
        assert!(paths.contains(&"a.txt"), "{paths:?}");
        assert!(paths.contains(&"b.txt"), "{paths:?}");
        assert!(paths.contains(&"c.txt"), "{paths:?}");
        assert!(!paths.contains(&"ignored.log"), "{paths:?}");
        assert!(
            !paths.iter().any(|path| path.starts_with("ignored/")),
            "{paths:?}"
        );

        let modified = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: diff.revision.clone(),
                path: "a.txt".to_string(),
                context_lines: None,
            },
        )
        .unwrap();
        assert!(modified.available, "{:?}", modified.reason);
        assert!(modified.hunks.iter().any(|hunk| hunk
            .lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Removed && line.text == "one" })));
        assert!(modified.hunks.iter().any(|hunk| hunk
            .lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Added && line.text == "two" })));

        // `c.txt` is new relative to the committed base, so the worktree tree
        // must contain the final unstaged text, not the earlier staged version.
        let file = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: diff.revision.clone(),
                path: "c.txt".to_string(),
                context_lines: None,
            },
        )
        .unwrap();
        assert!(file.available, "{:?}", file.reason);
        assert!(file.hunks.iter().any(|hunk| hunk.lines.iter().any(|line| {
            line.kind == DiffLineKind::Added && line.text == "staged then edited again"
        })));
        assert!(!file.hunks.iter().any(|hunk| hunk.lines.iter().any(|line| {
            line.kind == DiffLineKind::Added && line.text == "staged then edited"
        })));

        assert_eq!(git_stdout(&repo, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(
            git_stdout(
                &repo,
                &["for-each-ref", "--format=%(refname) %(objectname)"]
            ),
            refs_before
        );
        assert_eq!(
            git_stdout(
                &repo,
                &["status", "--porcelain=v2", "--untracked-files=normal"]
            ),
            status_before
        );
        assert_eq!(
            git_stdout(&repo, &["worktree", "list", "--porcelain"]),
            worktrees_before
        );
        assert_eq!(std::fs::read(repo.join(index_path)).unwrap(), index_before);
        assert_eq!(std::fs::read(repo.join("a.txt")).unwrap(), a_before);
        assert_eq!(std::fs::read(repo.join("c.txt")).unwrap(), c_before);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ref_diff_summaries_and_hunks_match_git_and_revision_is_stable() {
        let root = temp_dir("refs");
        let repo = init_repo(&root, "repo");
        write(&repo.join("src/lib.rs"), "fn main() {\n    old();\n}\n");
        write(&repo.join("removed.txt"), "gone\n");
        commit(&repo, "initial");
        git(&repo, &["tag", "v1"]);

        write(&repo.join("src/lib.rs"), "fn main() {\n    new();\n}\n");
        std::fs::remove_file(repo.join("removed.txt")).unwrap();
        write(&repo.join("added.txt"), "added\n");
        commit(&repo, "second");
        git(&repo, &["tag", "v2"]);

        let read = repo_read("repo", &repo);
        let params = ReposDiffParams {
            repo: Some("repo".to_string()),
            base: ref_target("refs/tags/v1"),
            compare: ref_target("refs/tags/v2"),
            context_lines: Some(3),
        };
        let first = diff(&read, &params).unwrap();
        let second = diff(&read, &params).unwrap();
        assert!(first.available);
        assert_eq!(first.revision, second.revision);
        assert_eq!(first.base.as_ref().unwrap().label, "v1");
        assert_eq!(first.compare.as_ref().unwrap().label, "v2");

        let added = first
            .files
            .iter()
            .find(|file| file.path == "added.txt")
            .unwrap();
        assert_eq!(added.status, DiffStatus::Added);
        assert_eq!(added.additions, 1);
        let removed = first
            .files
            .iter()
            .find(|file| file.path == "removed.txt")
            .unwrap();
        assert_eq!(removed.status, DiffStatus::Deleted);
        assert_eq!(removed.deletions, 1);
        let modified = first
            .files
            .iter()
            .find(|file| file.path == "src/lib.rs")
            .unwrap();
        assert_eq!(modified.status, DiffStatus::Modified);
        assert_eq!((modified.additions, modified.deletions), (1, 1));
        assert_eq!(first.additions, 2);
        assert_eq!(first.deletions, 2);

        let file = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: first.revision.clone(),
                path: "src/lib.rs".to_string(),
                context_lines: None,
            },
        )
        .unwrap();
        assert!(file.available, "{:?}", file.reason);
        assert!(!file.stale);
        assert_eq!(file.hunks.len(), 1);
        let hunk = &file.hunks[0];
        assert_eq!((hunk.old_start, hunk.new_start), (1, 1));
        let removed_line = hunk
            .lines
            .iter()
            .find(|line| line.kind == DiffLineKind::Removed)
            .unwrap();
        assert_eq!(removed_line.old_lineno, Some(2));
        assert_eq!(removed_line.text, "    old();");
        let added_line = hunk
            .lines
            .iter()
            .find(|line| line.kind == DiffLineKind::Added)
            .unwrap();
        assert_eq!(added_line.new_lineno, Some(2));
        assert_eq!(added_line.text, "    new();");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_worktree_edit_changes_the_revision_and_stales_the_old_file_request() {
        let root = temp_dir("stale");
        let repo = init_repo(&root, "repo");
        write(&repo.join("a.txt"), "one\n");
        commit(&repo, "initial");

        let read = repo_read("repo", &repo);
        let params = ReposDiffParams {
            repo: Some("repo".to_string()),
            base: ref_target("refs/heads/main"),
            compare: worktree_target(&repo),
            context_lines: None,
        };
        let before = diff(&read, &params).unwrap();
        assert!(before.available);
        assert!(before.files.is_empty(), "{:?}", before.files);

        write(&repo.join("a.txt"), "two\n");
        let stale = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: before.revision.clone(),
                path: "a.txt".to_string(),
                context_lines: None,
            },
        )
        .unwrap();
        assert!(stale.stale);
        assert!(!stale.available);
        assert!(stale.reason.as_deref().unwrap().contains("refresh"));

        let after = diff(&read, &params).unwrap();
        assert_ne!(after.revision, before.revision);
        let file = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: after.revision.clone(),
                path: "a.txt".to_string(),
                context_lines: None,
            },
        )
        .unwrap();
        assert!(file.available);
        assert!(file.hunks.iter().any(|hunk| hunk
            .lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Added && line.text == "two" })));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_mode_binary_symlink_submodule_and_no_newline_are_explicit() {
        let root = temp_dir("metadata");
        let repo = init_repo(&root, "repo");
        write(&repo.join("old.txt"), "rename me\n");
        write(&repo.join("script.sh"), "#!/bin/sh\necho ok\n");
        write(&repo.join("no-newline.txt"), "first");
        write(&repo.join("crlf.txt"), "one\r\n");
        std::fs::write(repo.join("binary.dat"), [0_u8, 1, 2, 3, 0]).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("old.txt", repo.join("link")).unwrap();
        commit(&repo, "initial");
        git(&repo, &["tag", "v1"]);
        let head = git_stdout(&repo, &["rev-parse", "HEAD"]);

        git(&repo, &["mv", "old.txt", "new.txt"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = repo.join("script.sh");
            let mut permissions = std::fs::metadata(&script).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&script, permissions).unwrap();
        }
        std::fs::write(repo.join("binary.dat"), [0_u8, 9, 8, 7, 0]).unwrap();
        write(&repo.join("no-newline.txt"), "second");
        write(&repo.join("crlf.txt"), "two\r\n");
        #[cfg(unix)]
        {
            std::fs::remove_file(repo.join("link")).unwrap();
            std::os::unix::fs::symlink("new.txt", repo.join("link")).unwrap();
        }
        git(&repo, &["add", "-A"]);
        // Add a gitlink directly: `git add -A` would drop it because the path
        // is not a populated submodule checkout.
        git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{head},submodule"),
            ],
        );
        git(&repo, &["commit", "-qm", "second"]);
        git(&repo, &["tag", "v2"]);

        let read = repo_read("repo", &repo);
        let result = diff(
            &read,
            &ReposDiffParams {
                repo: Some("repo".to_string()),
                base: ref_target("refs/tags/v1"),
                compare: ref_target("refs/tags/v2"),
                context_lines: None,
            },
        )
        .unwrap();
        assert!(result.available);
        let renamed = result
            .files
            .iter()
            .find(|file| file.path == "new.txt")
            .unwrap();
        assert_eq!(renamed.status, DiffStatus::Renamed);
        assert_eq!(renamed.old_path.as_deref(), Some("old.txt"));
        let mode = result
            .files
            .iter()
            .find(|file| file.path == "script.sh")
            .unwrap();
        assert!(mode.mode_changed);
        let binary = result
            .files
            .iter()
            .find(|file| file.path == "binary.dat")
            .unwrap();
        assert!(binary.binary);
        let submodule = result
            .files
            .iter()
            .find(|file| file.path == "submodule")
            .unwrap();
        assert!(submodule.submodule);
        #[cfg(unix)]
        {
            let link = result
                .files
                .iter()
                .find(|file| file.path == "link")
                .unwrap();
            assert!(link.symlink);
        }

        let binary_file = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: result.revision.clone(),
                path: "binary.dat".to_string(),
                context_lines: None,
            },
        )
        .unwrap();
        assert!(binary_file.available);
        assert!(binary_file.hunks.is_empty());

        let no_newline = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: result.revision.clone(),
                path: "no-newline.txt".to_string(),
                context_lines: None,
            },
        )
        .unwrap();
        let added = no_newline
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .find(|line| line.kind == DiffLineKind::Added)
            .unwrap();
        assert_eq!(added.text, "second");
        assert!(added.no_newline);

        let crlf = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: result.revision.clone(),
                path: "crlf.txt".to_string(),
                context_lines: None,
            },
        )
        .unwrap();
        assert!(crlf.available);
        assert!(crlf.crlf);
        assert!(crlf.hunks.iter().any(|hunk| hunk
            .lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Added && line.text == "two" })));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_are_marked_and_still_load_hunks() {
        use std::os::unix::ffi::OsStrExt;

        let root = temp_dir("non-utf8");
        let repo = init_repo(&root, "repo");
        write(&repo.join("a.txt"), "one\n");
        commit(&repo, "initial");
        git(&repo, &["tag", "v1"]);

        let name = std::ffi::OsStr::from_bytes(b"bad-\xff.txt");
        std::fs::write(repo.join(name), "before\n").unwrap();
        commit(&repo, "add non-utf8");
        git(&repo, &["tag", "v2"]);

        let read = repo_read("repo", &repo);
        let result = diff(
            &read,
            &ReposDiffParams {
                repo: Some("repo".to_string()),
                base: ref_target("refs/tags/v1"),
                compare: ref_target("refs/tags/v2"),
                context_lines: None,
            },
        )
        .unwrap();
        let file = result
            .files
            .iter()
            .find(|file| file.non_utf8)
            .expect("non-UTF-8 file summary");
        let loaded = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: result.revision.clone(),
                path: file.path.clone(),
                context_lines: None,
            },
        )
        .unwrap();
        assert!(loaded.available, "{:?}", loaded.reason);
        assert!(loaded.hunks.iter().any(|hunk| hunk
            .lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Added && line.text == "before" })));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn caps_and_context_bounds_are_enforced() {
        let root = temp_dir("caps");
        let repo = init_repo(&root, "repo");
        write(&repo.join("base.txt"), "base\n");
        commit(&repo, "initial");
        git(&repo, &["tag", "v1"]);

        for index in 0..(MAX_FILES + 1) {
            write(&repo.join(format!("many/file-{index:04}.txt")), "x\n");
        }
        write(
            &repo.join("long.txt"),
            &(0..(MAX_FILE_LINES + 100))
                .map(|index| format!("line {index}\n"))
                .collect::<String>(),
        );
        commit(&repo, "many files");
        git(&repo, &["tag", "v2"]);

        let read = repo_read("repo", &repo);
        let result = diff(
            &read,
            &ReposDiffParams {
                repo: Some("repo".to_string()),
                base: ref_target("refs/tags/v1"),
                compare: ref_target("refs/tags/v2"),
                context_lines: Some(99),
            },
        )
        .unwrap();
        assert!(result.available);
        assert!(result.truncated);
        assert_eq!(result.files.len(), MAX_FILES);

        let long = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: result.revision.clone(),
                path: "long.txt".to_string(),
                context_lines: Some(99),
            },
        )
        .unwrap();
        assert!(long.truncated);
        let lines: usize = long.hunks.iter().map(|hunk| hunk.lines.len()).sum();
        assert!(lines <= MAX_FILE_LINES, "{lines}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn invalid_targets_paths_and_revisions_are_rejected() {
        let root = temp_dir("invalid");
        let repo = init_repo(&root, "repo");
        write(&repo.join("a.txt"), "one\n");
        commit(&repo, "initial");
        git(&repo, &["tag", "v1"]);
        let read = repo_read("repo", &repo);

        for base in [
            ref_target("HEAD"),
            ref_target("refs/heads/missing"),
            ref_target("-refs/heads/main"),
            worktree_target(Path::new("/tmp/not-the-repo")),
        ] {
            let error = diff(
                &read,
                &ReposDiffParams {
                    repo: Some("repo".to_string()),
                    base,
                    compare: ref_target("refs/tags/v1"),
                    context_lines: None,
                },
            )
            .unwrap_err();
            assert!(matches!(error, RpcError::InvalidParams(_)));
        }

        let result = diff(
            &read,
            &ReposDiffParams {
                repo: Some("repo".to_string()),
                base: ref_target("refs/tags/v1"),
                compare: worktree_target(&repo),
                context_lines: None,
            },
        )
        .unwrap();
        for path in ["../outside", "/etc/passwd", "-a.txt", "missing.txt"] {
            let error = diff_file(
                &read,
                &ReposDiffFileParams {
                    repo: Some("repo".to_string()),
                    revision: result.revision.clone(),
                    path: path.to_string(),
                    context_lines: None,
                },
            )
            .unwrap_err();
            assert!(matches!(error, RpcError::InvalidParams(_)), "{path}");
        }
        let error = diff_file(
            &read,
            &ReposDiffFileParams {
                repo: Some("repo".to_string()),
                revision: "not-a-revision".to_string(),
                path: "a.txt".to_string(),
                context_lines: None,
            },
        )
        .unwrap_err();
        assert!(matches!(error, RpcError::InvalidParams(_)));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_non_git_and_bare_repositories_are_typed_unavailable() {
        let root = temp_dir("unavailable");
        let missing = root.join("missing");
        let unavailable = RepoRead {
            name: "missing".to_string(),
            cwd: missing.clone(),
            availability: RepoAvailability {
                available: false,
                reason: Some("checkout directory is missing".to_string()),
            },
        };
        let result = targets(&unavailable);
        assert!(!result.available);
        assert_eq!(
            result.reason.as_deref(),
            Some("checkout directory is missing")
        );

        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let result = targets(&repo_read("plain", &plain));
        assert!(!result.available);
        assert_eq!(result.reason.as_deref(), Some("not a git working tree"));

        let bare = root.join("bare.git");
        std::fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "-q", "--bare"]);
        let result = targets(&repo_read("bare", &bare));
        assert!(!result.available);
        assert_eq!(result.reason.as_deref(), Some("not a git working tree"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detached_unborn_and_missing_worktrees_are_reported() {
        let root = temp_dir("worktree-states");
        let repo = init_repo(&root, "repo");
        write(&repo.join("a.txt"), "one\n");
        commit(&repo, "initial");
        let head = git_stdout(&repo, &["rev-parse", "HEAD"]);

        let detached = root.join("detached");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                detached.to_str().unwrap(),
                &head,
            ],
        );
        let missing = root.join("missing");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "gone",
                missing.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&missing).unwrap();

        let result = targets(&repo_read("repo", &repo));
        let detached_target = target(&result, &worktree_target(&detached));
        assert!(!detached_target.unavailable);
        assert!(detached_target.branch.is_none());
        assert!(detached_target.label.starts_with("detached "));
        let missing_target = target(&result, &worktree_target(&missing));
        assert!(missing_target.unavailable);
        assert_eq!(
            missing_target.reason.as_deref(),
            Some("worktree directory is missing")
        );

        let unborn = init_repo(&root, "unborn");
        let result = targets(&repo_read("unborn", &unborn));
        assert!(result.available);
        assert!(result.head.is_none());
        let main = result
            .targets
            .iter()
            .find(|target| target.kind == DiffTargetKind::Worktree)
            .unwrap();
        assert!(main.unavailable);
        assert_eq!(main.reason.as_deref(), Some("worktree has no commits yet"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
