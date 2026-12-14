//! The pure model behind the Changes diff review surface.
//!
//! Everything that can be decided without a window lives here: grouping and
//! filtering the discovered targets, choosing the initial base/compare pair,
//! filtering the file list, summary counts, the selected file, the request
//! identity that drops stale replies, the unified-hunk document (kept for
//! Copy patch and the optional unified view), and the side-by-side split rows
//! the Changes surface paints by default.
//!
//! No GPUI types are used in this module (docs/design/workspace-ui.md §6), so
//! the stale-reply and empty/binary/truncated rules are unit-tested without a
//! window. The view in [`crate::views::diff`] only reads this state and paints.

use favetto_wire::rpc::{
    DiffFileSummary, DiffHunk, DiffLineKind, DiffStatus, DiffTarget, DiffTargetId, DiffTargetKind,
    ReposDiffFileResult, ReposDiffResult, ReposDiffTargetsResult,
};

use crate::document::{Document, DocumentLine, LineDecoration};
use crate::load::Loadable;
use crate::text_input::TextInput;

/// Unified context lines requested from `repos.diff` / `repos.diff_file`.
///
/// The daemon clamps the value to `0..=20`; three is git's default and the
/// issue's v1 baseline.
pub const CONTEXT_LINES: u8 = 3;

/// The endpoint a target selector edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffSide {
    /// The left side of the comparison.
    Base,
    /// The right side of the comparison.
    Compare,
}

impl DiffSide {
    /// The selector label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Base => "Base",
            Self::Compare => "Compare",
        }
    }

    /// The picker heading.
    pub fn picker_title(self) -> &'static str {
        match self {
            Self::Base => "Choose a base target",
            Self::Compare => "Choose a compare target",
        }
    }
}

/// A complete two-endpoint comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffSelection {
    /// The left endpoint.
    pub base: DiffTargetId,
    /// The right endpoint.
    pub compare: DiffTargetId,
}

/// `repos.diff_targets` request identity: the repo scopes the reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffTargetsRequest {
    /// The request id [`Loadable`] must still consider current.
    pub request_id: u64,
    /// The registered repository the target list belongs to.
    pub repo: String,
}

/// `repos.diff` request identity.
///
/// A reply is applied only while the same repo and selection are current, so a
/// slow response cannot replace a newer pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffSummaryRequest {
    /// The request id [`Loadable`] must still consider current.
    pub request_id: u64,
    /// The registered repository.
    pub repo: String,
    /// The two endpoints that were compared.
    pub selection: DiffSelection,
}

/// `repos.diff_file` request identity.
///
/// The revision pins the summary and the path pins the selected file; a reply
/// for another repo, revision, revision or request id is dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffFileRequest {
    /// The request id [`Loadable`] must still consider current.
    pub request_id: u64,
    /// The registered repository.
    pub repo: String,
    /// The opaque summary revision the client asked for.
    pub revision: String,
    /// The repo-relative path the client asked for.
    pub path: String,
}

/// One deterministic target group in the picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffGroup {
    /// Main and linked worktrees.
    Worktrees,
    /// Local branches.
    Branches,
    /// Remote-tracking branches.
    RemoteBranches,
    /// Tags.
    Tags,
}

impl DiffGroup {
    /// The group heading.
    pub fn title(self) -> &'static str {
        match self {
            Self::Worktrees => "WORKTREES",
            Self::Branches => "BRANCHES",
            Self::RemoteBranches => "REMOTE BRANCHES",
            Self::Tags => "TAGS",
        }
    }

    /// The group a target kind belongs to.
    pub fn of(kind: DiffTargetKind) -> Self {
        match kind {
            DiffTargetKind::Worktree => Self::Worktrees,
            DiffTargetKind::Branch => Self::Branches,
            DiffTargetKind::RemoteBranch => Self::RemoteBranches,
            DiffTargetKind::Tag => Self::Tags,
        }
    }
}

/// The tone the view uses for a file status. Status is always painted with a
/// glyph and a word as well, never color alone (docs §2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffTone {
    /// Added/untracked.
    Added,
    /// Removed.
    Removed,
    /// Modified or otherwise changed.
    Changed,
    /// Unmerged or otherwise needs attention.
    Warning,
    /// Muted metadata.
    Muted,
}

/// The one-letter status glyph shown before a file's word and path.
pub fn status_glyph(status: DiffStatus) -> &'static str {
    match status {
        DiffStatus::Added => "A",
        DiffStatus::Modified => "M",
        DiffStatus::Deleted => "D",
        DiffStatus::Renamed => "R",
        DiffStatus::Copied => "C",
        DiffStatus::TypeChanged => "T",
        DiffStatus::Unmerged => "U",
    }
}

/// The status word shown after the glyph.
pub fn status_word(status: DiffStatus) -> &'static str {
    match status {
        DiffStatus::Added => "Added",
        DiffStatus::Modified => "Modified",
        DiffStatus::Deleted => "Deleted",
        DiffStatus::Renamed => "Renamed",
        DiffStatus::Copied => "Copied",
        DiffStatus::TypeChanged => "Type changed",
        DiffStatus::Unmerged => "Unmerged",
    }
}

/// The semantic tone for a status.
pub fn status_tone(status: DiffStatus) -> DiffTone {
    match status {
        DiffStatus::Added => DiffTone::Added,
        DiffStatus::Deleted => DiffTone::Removed,
        DiffStatus::Modified | DiffStatus::Renamed | DiffStatus::Copied => DiffTone::Changed,
        DiffStatus::TypeChanged => DiffTone::Warning,
        DiffStatus::Unmerged => DiffTone::Warning,
    }
}

/// The per-file body state the view renders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffFileBody {
    /// Unified hunks are available.
    Hunks,
    /// Git reports the file as binary; there is no text to paint.
    Binary,
    /// The file changed only in mode/metadata or the patch has no text lines.
    NoTextChanges,
    /// The worktree, path or revision is no longer available.
    Unavailable {
        /// Why the body cannot be shown.
        reason: String,
    },
    /// The comparison moved; the surface must refresh instead of mixing hunks.
    Stale {
        /// Why the revision changed.
        reason: String,
    },
}

/// Summary counts shown in the header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiffSummary {
    /// The number of changed files in the bounded summary.
    pub files: usize,
    /// Added lines across the summary.
    pub additions: u64,
    /// Deleted lines across the summary.
    pub deletions: u64,
}

impl DiffSummary {
    /// The compact header label, e.g. `4 files, +42 -7`.
    pub fn label(self) -> String {
        format!(
            "{} file{}, +{} -{}",
            self.files,
            if self.files == 1 { "" } else { "s" },
            self.additions,
            self.deletions
        )
    }
}

/// Whether a target matches a case-insensitive filter over its label, branch
/// and path.
pub fn target_matches(target: &DiffTarget, filter: &str) -> bool {
    let filter = filter.trim().to_lowercase();
    if filter.is_empty() {
        return true;
    }
    target.label.to_lowercase().contains(&filter)
        || target.short_commit.to_lowercase().contains(&filter)
        || target
            .branch
            .as_deref()
            .is_some_and(|branch| branch.to_lowercase().contains(&filter))
        || target
            .path
            .as_deref()
            .is_some_and(|path| path.to_lowercase().contains(&filter))
}

/// Filter targets while preserving the daemon's deterministic order.
pub fn filter_targets<'a>(targets: &'a [DiffTarget], filter: &str) -> Vec<&'a DiffTarget> {
    targets
        .iter()
        .filter(|target| target_matches(target, filter))
        .collect()
}

/// Filter and group targets in Worktrees → Branches → Remote branches → Tags
/// order. Empty groups are omitted.
pub fn grouped_targets<'a>(
    targets: &'a [DiffTarget],
    filter: &str,
) -> Vec<(DiffGroup, Vec<&'a DiffTarget>)> {
    let filtered = filter_targets(targets, filter);
    let groups = [
        DiffGroup::Worktrees,
        DiffGroup::Branches,
        DiffGroup::RemoteBranches,
        DiffGroup::Tags,
    ];
    groups
        .into_iter()
        .filter_map(|group| {
            let rows: Vec<_> = filtered
                .iter()
                .copied()
                .filter(|target| DiffGroup::of(target.kind) == group)
                .collect();
            (!rows.is_empty()).then_some((group, rows))
        })
        .collect()
}

/// Filter the file list by a case-insensitive path substring.
///
/// Renames match both the old and the new path, so typing either name finds the
/// row. The daemon order is preserved.
pub fn filter_files<'a>(files: &'a [DiffFileSummary], filter: &str) -> Vec<&'a DiffFileSummary> {
    let filter = filter.trim().to_lowercase();
    if filter.is_empty() {
        return files.iter().collect();
    }
    files
        .iter()
        .filter(|file| {
            file.path.to_lowercase().contains(&filter)
                || file
                    .old_path
                    .as_deref()
                    .is_some_and(|path| path.to_lowercase().contains(&filter))
        })
        .collect()
}

/// Choose the initial base/compare pair for a fresh target list.
///
/// Base prefers the default branch (`origin/HEAD`, then local `main`/`master`,
/// then the main worktree's branch, then `origin/main`/`origin/master`) and
/// compare prefers the first worktree (the daemon lists the main worktree
/// first). Unavailable targets are never chosen.
pub fn default_selection(targets: &[DiffTarget]) -> Option<DiffSelection> {
    let available = |target: &DiffTarget| !target.unavailable;

    let compare = targets
        .iter()
        .find(|target| target.kind == DiffTargetKind::Worktree && available(target))
        .or_else(|| targets.iter().find(|target| available(target)))?;

    let mut base = None;
    for name in [
        "refs/remotes/origin/HEAD",
        "refs/heads/main",
        "refs/heads/master",
    ] {
        base = targets.iter().find(|target| {
            matches!(&target.id, DiffTargetId::Ref { name: candidate } if candidate == name)
                && available(target)
        });
        if base.is_some() {
            break;
        }
    }
    if base.is_none() {
        // The main worktree's branch is the closest equivalent to `HEAD` when
        // the daemon did not discover `origin/HEAD`.
        if let Some(branch) = compare.branch.as_deref() {
            base = targets.iter().find(|target| {
                matches!(&target.id, DiffTargetId::Ref { name } if name == &format!("refs/heads/{branch}"))
                    && available(target)
            });
        }
    }
    for name in ["refs/remotes/origin/main", "refs/remotes/origin/master"] {
        if base.is_some() {
            break;
        }
        base = targets.iter().find(|target| {
            matches!(&target.id, DiffTargetId::Ref { name: candidate } if candidate == name)
                && available(target)
        });
    }
    if base.is_none() {
        base = targets
            .iter()
            .find(|target| target.kind != DiffTargetKind::Worktree && available(target));
    }
    if base.is_none() {
        base = targets
            .iter()
            .find(|target| target.id != compare.id && available(target));
    }

    let base = base?;
    if base.id == compare.id {
        return None;
    }
    Some(DiffSelection {
        base: base.id.clone(),
        compare: compare.id.clone(),
    })
}

/// The picker's transient state: which side it edits, its filter and highlight.
#[derive(Debug, Default)]
struct TargetPicker {
    open: bool,
    side: Option<DiffSide>,
    filter: TextInput,
    selected: usize,
}

/// The Changes surface's model.
///
/// It owns the target list, the selected endpoints, the summary and the lazily
/// loaded file. Every async read goes through [`Loadable`], and the request
/// identities above make a stale reply a no-op.
#[derive(Debug, Default)]
pub struct DiffState {
    repo: Option<String>,
    targets: Loadable<ReposDiffTargetsResult>,
    base: Option<DiffTargetId>,
    compare: Option<DiffTargetId>,
    summary: Loadable<ReposDiffResult>,
    file: Loadable<ReposDiffFileResult>,
    selected_path: Option<String>,
    summary_request: Option<DiffSummaryRequest>,
    file_request: Option<DiffFileRequest>,
    file_filter: TextInput,
    file_filter_active: bool,
    picker: TargetPicker,
    file_generation: u64,
}

impl DiffState {
    /// Scope the surface to `repo`. A different repo resets every fetched value.
    pub fn set_repo(&mut self, repo: Option<String>) -> bool {
        if self.repo == repo {
            return false;
        }
        self.repo = repo;
        self.targets.clear();
        self.base = None;
        self.compare = None;
        self.clear_diff();
        self.file_filter.set_value(String::new());
        self.file_filter_active = false;
        self.close_picker();
        true
    }

    /// The registered repository this surface is scoped to.
    pub fn repo(&self) -> Option<&str> {
        self.repo.as_deref()
    }

    /// The target list request state.
    pub fn targets(&self) -> &Loadable<ReposDiffTargetsResult> {
        &self.targets
    }

    /// The summary request state.
    pub fn summary(&self) -> &Loadable<ReposDiffResult> {
        &self.summary
    }

    /// The selected file request state. `data()` deliberately keeps the
    /// previous file visible while the next one loads.
    pub fn file(&self) -> &Loadable<ReposDiffFileResult> {
        &self.file
    }

    /// The selected base endpoint, if one has been chosen.
    #[allow(dead_code)] // Asserted by the picker tests; the view paints labels.
    pub fn base(&self) -> Option<&DiffTargetId> {
        self.base.as_ref()
    }

    /// The selected compare endpoint, if one has been chosen.
    #[allow(dead_code)] // Kept symmetric with [`Self::base`] for callers.
    pub fn compare(&self) -> Option<&DiffTargetId> {
        self.compare.as_ref()
    }

    /// The selected pair, once both sides exist.
    pub fn selection(&self) -> Option<DiffSelection> {
        Some(DiffSelection {
            base: self.base.clone()?,
            compare: self.compare.clone()?,
        })
    }

    /// The loaded target list, when it is available for display.
    pub fn targets_data(&self) -> Option<&ReposDiffTargetsResult> {
        self.targets.data()
    }

    /// The loaded summary, when it is available for display.
    pub fn summary_data(&self) -> Option<&ReposDiffResult> {
        self.summary.data()
    }

    /// The selected file result, when one is available for display.
    pub fn file_data(&self) -> Option<&ReposDiffFileResult> {
        self.file.data()
    }

    /// Look up a discovered target by id.
    pub fn target(&self, id: &DiffTargetId) -> Option<&DiffTarget> {
        self.targets
            .data()?
            .targets
            .iter()
            .find(|target| &target.id == id)
    }

    /// The selected base target's discovery row.
    pub fn base_target(&self) -> Option<&DiffTarget> {
        self.target(self.base.as_ref()?)
    }

    /// The selected compare target's discovery row.
    pub fn compare_target(&self) -> Option<&DiffTarget> {
        self.target(self.compare.as_ref()?)
    }

    /// The resolved base endpoint from the summary reply, which is fresher than
    /// the target list when a worktree moved.
    pub fn resolved_base(&self) -> Option<&DiffTarget> {
        self.summary_data()?.base.as_ref()
    }

    /// The resolved compare endpoint from the summary reply.
    pub fn resolved_compare(&self) -> Option<&DiffTarget> {
        self.summary_data()?.compare.as_ref()
    }

    /// The selected file path.
    pub fn selected_path(&self) -> Option<&str> {
        self.selected_path.as_deref()
    }

    /// A generation bumped whenever the painted document must be replaced.
    pub fn file_generation(&self) -> u64 {
        self.file_generation
    }

    /// The file-list filter buffer.
    pub fn file_filter(&self) -> &TextInput {
        &self.file_filter
    }

    /// Mutable access for the shared text element.
    pub fn file_filter_mut(&mut self) -> &mut TextInput {
        &mut self.file_filter
    }

    /// Whether typed characters currently go to the file filter.
    pub fn is_filter_active(&self) -> bool {
        self.file_filter_active
    }

    /// Focus the file filter (`f`).
    pub fn activate_filter(&mut self) {
        self.file_filter_active = true;
    }

    /// Leave the file filter (Escape or a route switch).
    pub fn deactivate_filter(&mut self) {
        self.file_filter_active = false;
    }

    /// Re-clamp after an in-place filter edit.
    pub fn after_filter_edit(&mut self) {
        // The selection intentionally stays on its file: moving it while the
        // user types would fire a lazy load per keystroke.
    }

    /// The summary counts from the loaded reply.
    pub fn summary_counts(&self) -> DiffSummary {
        self.summary_data()
            .map(|summary| DiffSummary {
                files: summary.files.len(),
                additions: summary.additions,
                deletions: summary.deletions,
            })
            .unwrap_or_default()
    }

    /// The files in the loaded summary, or an empty slice.
    pub fn summary_files(&self) -> &[DiffFileSummary] {
        self.summary_data()
            .map(|summary| summary.files.as_slice())
            .unwrap_or(&[])
    }

    /// The filtered file rows for the virtualized list.
    pub fn filtered_files(&self) -> Vec<&DiffFileSummary> {
        filter_files(self.summary_files(), self.file_filter.value())
    }

    /// The opaque revision of the loaded summary.
    pub fn revision(&self) -> Option<&str> {
        let revision = &self.summary_data()?.revision;
        (!revision.is_empty()).then_some(revision.as_str())
    }

    /// The body state for the selected file.
    pub fn file_body(&self) -> Option<DiffFileBody> {
        self.file.data().map(file_body)
    }

    /// The unified-hunk document for the selected file, when it has hunks.
    ///
    /// Copy patch and the optional unified view keep using this representation;
    /// the default Changes body paints [`Self::file_split_diff`] instead.
    pub fn file_document(&self) -> Option<Document> {
        let file = self.file.data()?;
        (file_body(file) == DiffFileBody::Hunks).then(|| document_for_file(file))
    }

    /// The side-by-side split model for the selected file, when it has hunks.
    pub fn file_split_diff(&self) -> Option<SplitDiff> {
        let file = self.file.data()?;
        (file_body(file) == DiffFileBody::Hunks).then(|| split_diff_for_file(file))
    }

    /// The patch text for the selected file, used by Copy patch.
    pub fn patch_text(&self) -> Option<String> {
        let file = self.file.data()?;
        (file_body(file) == DiffFileBody::Hunks).then(|| file_patch(file))
    }

    /// The next or previous file in the filtered list, wrapping at the ends.
    pub fn adjacent_file(&self, delta: isize) -> Option<String> {
        let files = self.filtered_files();
        if files.is_empty() {
            return None;
        }
        let current = self
            .selected_path
            .as_deref()
            .and_then(|path| files.iter().position(|file| file.path == path))
            .unwrap_or(if delta < 0 { 0 } else { files.len() - 1 });
        let next = (current as isize + delta).rem_euclid(files.len() as isize) as usize;
        Some(files[next].path.clone())
    }

    /// Start a `repos.diff_targets` read.
    pub fn begin_targets(&mut self) -> Option<DiffTargetsRequest> {
        let repo = self.repo.clone()?;
        let request_id = self.targets.begin();
        Some(DiffTargetsRequest { request_id, repo })
    }

    /// Accept a target list only while its repo is still current.
    pub fn accept_targets(
        &mut self,
        request: &DiffTargetsRequest,
        result: ReposDiffTargetsResult,
    ) -> bool {
        if self.repo.as_deref() != Some(request.repo.as_str()) {
            return false;
        }
        if !self.targets.accept(request.request_id, result) {
            return false;
        }

        let available = self.targets.data().is_some_and(|data| data.available);
        if !available {
            self.base = None;
            self.compare = None;
            self.clear_diff();
            return true;
        }

        let previous = self.selection();
        let targets = self
            .targets
            .data()
            .map(|data| data.targets.as_slice())
            .unwrap_or(&[]);
        let still_valid = targets.iter().any(|target| {
            self.base.as_ref().is_some_and(|base| &target.id == base)
                && self
                    .compare
                    .as_ref()
                    .is_some_and(|compare| &target.id == compare)
        });
        if !still_valid {
            match default_selection(targets) {
                Some(selection) => {
                    self.base = Some(selection.base);
                    self.compare = Some(selection.compare);
                }
                None => {
                    self.base = None;
                    self.compare = None;
                }
            }
        }
        if self.selection() != previous {
            self.clear_diff();
        }
        true
    }

    /// Fail a target read while keeping any earlier list visible.
    pub fn fail_targets(
        &mut self,
        request: &DiffTargetsRequest,
        message: impl Into<String>,
    ) -> bool {
        if self.repo.as_deref() != Some(request.repo.as_str()) {
            return false;
        }
        self.targets.fail(request.request_id, message)
    }

    /// Start a `repos.diff` read for the selected pair.
    pub fn begin_summary(&mut self) -> Option<DiffSummaryRequest> {
        let repo = self.repo.clone()?;
        let selection = self.selection()?;
        let request_id = self.summary.begin();
        let request = DiffSummaryRequest {
            request_id,
            repo,
            selection,
        };
        self.summary_request = Some(request.clone());
        Some(request)
    }

    /// Accept a summary only for the current repo and still-selected pair.
    pub fn accept_summary(
        &mut self,
        request: &DiffSummaryRequest,
        result: ReposDiffResult,
    ) -> bool {
        if self.summary_request.as_ref() != Some(request)
            || self.repo.as_deref() != Some(request.repo.as_str())
            || self.selection().as_ref() != Some(&request.selection)
        {
            return false;
        }
        let previous_files: Vec<String> = self
            .summary_files()
            .iter()
            .map(|file| file.path.clone())
            .collect();
        let previous_selected = self.selected_path.clone();
        if !self.summary.accept(request.request_id, result) {
            return false;
        }
        self.summary_request = None;

        let available = self.summary.data().is_some_and(|data| data.available);
        let files = self.summary_files();
        if !available || files.is_empty() {
            self.selected_path = None;
            self.file.clear();
            self.file_request = None;
            self.file_generation = self.file_generation.wrapping_add(1);
            return true;
        }

        let keep_selection = self
            .selected_path
            .as_deref()
            .is_some_and(|path| files.iter().any(|file| file.path == path));
        if !keep_selection {
            self.selected_path =
                self.nearest_surviving_path(&previous_files, previous_selected.as_deref());
        }
        true
    }

    /// Pick the row nearest the previous selection when that file disappeared:
    /// keep its old index in the new list (the following row shifts into place),
    /// or fall back to the last/first surviving row.
    fn nearest_surviving_path(
        &self,
        previous_files: &[String],
        previous_selected: Option<&str>,
    ) -> Option<String> {
        let files = self.summary_files();
        if files.is_empty() {
            return None;
        }
        let old_index = previous_selected.and_then(|path| {
            previous_files
                .iter()
                .position(|candidate| candidate == path)
        });
        match old_index {
            Some(index) => files
                .get(index)
                .or_else(|| files.last())
                .map(|file| file.path.clone()),
            None => files.first().map(|file| file.path.clone()),
        }
    }

    /// Fail a summary read while keeping the previous list visible.
    pub fn fail_summary(
        &mut self,
        request: &DiffSummaryRequest,
        message: impl Into<String>,
    ) -> bool {
        if self.summary_request.as_ref() != Some(request)
            || self.repo.as_deref() != Some(request.repo.as_str())
            || self.selection().as_ref() != Some(&request.selection)
        {
            return false;
        }
        let applied = self.summary.fail(request.request_id, message);
        if applied {
            self.summary_request = None;
        }
        applied
    }

    /// Start a lazy `repos.diff_file` read for the current selection when the
    /// painted file does not already match the current revision and path.
    pub fn begin_file(&mut self) -> Option<DiffFileRequest> {
        let repo = self.repo.clone()?;
        let revision = self.revision()?.to_string();
        let path = self.selected_path.clone()?;
        if self.file_request.as_ref().is_some_and(|request| {
            request.repo == repo && request.revision == revision && request.path == path
        }) {
            return None;
        }
        if self.file.is_ready()
            && self
                .file_data()
                .is_some_and(|file| file.revision == revision && file.path == path)
        {
            return None;
        }
        let request_id = self.file.begin();
        let request = DiffFileRequest {
            request_id,
            repo,
            revision,
            path,
        };
        self.file_request = Some(request.clone());
        Some(request)
    }

    /// Select one file from the loaded summary and start loading it.
    pub fn select_file(&mut self, path: impl Into<String>) -> Option<DiffFileRequest> {
        let path = path.into();
        if !self.summary_files().iter().any(|file| file.path == path) {
            return None;
        }
        self.selected_path = Some(path);
        self.begin_file()
    }

    /// Accept a file reply only for the current repo, revision and path.
    pub fn accept_file(&mut self, request: &DiffFileRequest, result: ReposDiffFileResult) -> bool {
        if self.file_request.as_ref() != Some(request)
            || self.repo.as_deref() != Some(request.repo.as_str())
            || self.revision() != Some(request.revision.as_str())
            || self.selected_path.as_deref() != Some(request.path.as_str())
            || result.path != request.path
        {
            return false;
        }
        if !self.file.accept(request.request_id, result) {
            return false;
        }
        self.file_request = None;
        self.file_generation = self.file_generation.wrapping_add(1);
        true
    }

    /// Fail a file reply while keeping the previous file visible.
    pub fn fail_file(&mut self, request: &DiffFileRequest, message: impl Into<String>) -> bool {
        if self.file_request.as_ref() != Some(request)
            || self.repo.as_deref() != Some(request.repo.as_str())
            || self.revision() != Some(request.revision.as_str())
            || self.selected_path.as_deref() != Some(request.path.as_str())
        {
            return false;
        }
        let applied = self.file.fail(request.request_id, message);
        if applied {
            self.file_request = None;
        }
        applied
    }

    fn clear_diff(&mut self) {
        self.summary.clear();
        self.file.clear();
        self.selected_path = None;
        self.summary_request = None;
        self.file_request = None;
        self.file_generation = self.file_generation.wrapping_add(1);
    }

    /// Set one side of the comparison, clearing the now-stale diff.
    pub fn set_target(&mut self, side: DiffSide, id: DiffTargetId) -> bool {
        let slot = match side {
            DiffSide::Base => &mut self.base,
            DiffSide::Compare => &mut self.compare,
        };
        if slot.as_ref() == Some(&id) {
            return false;
        }
        *slot = Some(id);
        self.clear_diff();
        true
    }

    /// Swap base and compare, clearing the now-mirrored diff.
    pub fn swap_targets(&mut self) -> bool {
        if self.base.is_none() && self.compare.is_none() {
            return false;
        }
        std::mem::swap(&mut self.base, &mut self.compare);
        self.clear_diff();
        true
    }

    /// Whether the target picker is open.
    pub fn is_picker_open(&self) -> bool {
        self.picker.open
    }

    /// The side the picker edits.
    pub fn picker_side(&self) -> Option<DiffSide> {
        self.picker.side
    }

    /// The picker's filter buffer.
    pub fn picker_filter(&self) -> &TextInput {
        &self.picker.filter
    }

    /// Mutable picker filter for the shared text element.
    pub fn picker_filter_mut(&mut self) -> &mut TextInput {
        &mut self.picker.filter
    }

    /// Open the picker on `side`, highlighting the current target.
    pub fn open_picker(&mut self, side: DiffSide) -> bool {
        if self.targets.data().is_none() {
            return false;
        }
        let current = match side {
            DiffSide::Base => self.base.as_ref(),
            DiffSide::Compare => self.compare.as_ref(),
        };
        let selected = current
            .and_then(|id| {
                self.targets
                    .data()?
                    .targets
                    .iter()
                    .position(|target| &target.id == id)
            })
            .unwrap_or(0);
        self.picker.open = true;
        self.picker.side = Some(side);
        self.picker.filter.set_value(String::new());
        self.picker.selected = selected;
        true
    }

    /// Close the picker without changing the selection.
    pub fn close_picker(&mut self) {
        self.picker.open = false;
        self.picker.side = None;
        self.picker.filter.set_value(String::new());
        self.picker.selected = 0;
    }

    /// The filtered picker rows.
    pub fn picker_rows(&self) -> Vec<&DiffTarget> {
        self.targets
            .data()
            .map(|data| filter_targets(&data.targets, self.picker.filter.value()))
            .unwrap_or_default()
    }

    /// The filtered picker rows, grouped for display.
    pub fn picker_groups(&self) -> Vec<(DiffGroup, Vec<&DiffTarget>)> {
        self.targets
            .data()
            .map(|data| grouped_targets(&data.targets, self.picker.filter.value()))
            .unwrap_or_default()
    }

    /// The picker row index that is highlighted.
    pub fn picker_selected(&self) -> usize {
        self.picker.selected
    }

    /// Move the picker highlight, wrapping at both ends.
    pub fn move_picker(&mut self, delta: isize) {
        let count = self.picker_rows().len();
        if count == 0 {
            self.picker.selected = 0;
            return;
        }
        self.picker.selected =
            (self.picker.selected as isize + delta).rem_euclid(count as isize) as usize;
    }

    /// Highlight one picker row.
    #[allow(dead_code)] // Used by the picker model tests and click handlers.
    pub fn select_picker_row(&mut self, index: usize) {
        let count = self.picker_rows().len();
        self.picker.selected = if count == 0 { 0 } else { index.min(count - 1) };
    }

    /// Re-clamp the highlight after an in-place filter edit.
    pub fn after_picker_edit(&mut self) {
        let count = self.picker_rows().len();
        self.picker.selected = if count == 0 {
            0
        } else {
            self.picker.selected.min(count - 1)
        };
    }

    /// The highlighted picker target.
    pub fn picker_target(&self) -> Option<&DiffTarget> {
        self.picker_rows().into_iter().nth(self.picker.selected)
    }

    /// Apply the highlighted target. Unavailable rows are inert and return
    /// `None`; the view shows their reason instead.
    pub fn choose_picker_target(&mut self) -> Option<(DiffSide, DiffTargetId)> {
        let side = self.picker.side?;
        let id = {
            let target = self.picker_target()?;
            if target.unavailable {
                return None;
            }
            target.id.clone()
        };
        self.close_picker();
        self.set_target(side, id.clone());
        Some((side, id))
    }
}

/// The body state of one file result.
pub fn file_body(file: &ReposDiffFileResult) -> DiffFileBody {
    if file.stale {
        return DiffFileBody::Stale {
            reason: file.reason.clone().unwrap_or_else(|| {
                "The diff changed since it was loaded. Refresh to review it again.".to_string()
            }),
        };
    }
    if !file.available {
        return DiffFileBody::Unavailable {
            reason: file
                .reason
                .clone()
                .unwrap_or_else(|| "This file is not available in the current diff.".to_string()),
        };
    }
    if file.file.as_ref().is_some_and(|summary| summary.binary) {
        return DiffFileBody::Binary;
    }
    if file.hunks.is_empty() {
        return DiffFileBody::NoTextChanges;
    }
    DiffFileBody::Hunks
}

/// Build the shared document's rows for one file's unified hunks.
///
/// Added/context rows use the new line number; removed rows use the old one.
/// Hunk headers and the "no newline" marker are unnumbered. The file's and the
/// summary's truncation flags both mark the document as truncated.
pub fn document_for_file(file: &ReposDiffFileResult) -> Document {
    let mut lines = Vec::new();
    for hunk in &file.hunks {
        lines.push(DocumentLine::new(
            None,
            hunk_header(hunk),
            LineDecoration::HunkHeader,
        ));
        for line in &hunk.lines {
            let (number, decoration) = match line.kind {
                DiffLineKind::Removed => (line.old_lineno, LineDecoration::Removed),
                DiffLineKind::Added => (line.new_lineno.or(line.old_lineno), LineDecoration::Added),
                DiffLineKind::Context => {
                    (line.new_lineno.or(line.old_lineno), LineDecoration::Context)
                }
            };
            lines.push(DocumentLine::new(number, line.text.clone(), decoration));
            if line.no_newline {
                lines.push(DocumentLine::plain("\\ No newline at end of file"));
            }
        }
    }
    let truncated = file.truncated || file.file.as_ref().is_some_and(|summary| summary.truncated);
    Document::from_lines(lines).with_truncated(truncated)
}

/// The marker git prints for a line that has no trailing newline.
pub const NO_NEWLINE_MARKER: &str = "\\ No newline at end of file";

/// One aligned row in the side-by-side (split) diff.
///
/// The split model carries no GPUI types; the Changes view paints it directly.
/// The unified [`Document`] built by [`document_for_file`] stays intact for
/// Copy patch and the optional unified toggle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitDiffRow {
    /// A full-width hunk separator, including its optional section text.
    HunkHeader(String),
    /// One paired old/new line. `None` is an empty filler on that side; a
    /// removal with no paired addition leaves `new` empty and an addition with
    /// no paired removal leaves `old` empty.
    Line {
        /// The base/old side cell.
        old: Option<DocumentLine>,
        /// The compare/new side cell.
        new: Option<DocumentLine>,
    },
    /// A `\ No newline at end of file` marker row. The flags name the side(s)
    /// lacking a trailing newline; the row still aligns both columns.
    NoNewline {
        /// Whether the old/base line has no trailing newline.
        old: bool,
        /// Whether the new/compare line has no trailing newline.
        new: bool,
    },
}

impl SplitDiffRow {
    /// The text this row contributes to one side's selectable buffer.
    pub fn side_text(&self, side: DiffSide) -> &str {
        match self {
            Self::HunkHeader(header) => header.as_str(),
            Self::Line { old, new } => match side {
                DiffSide::Base => old.as_ref().map_or("", |line| line.text.as_str()),
                DiffSide::Compare => new.as_ref().map_or("", |line| line.text.as_str()),
            },
            Self::NoNewline { old, new } => {
                let marked = match side {
                    DiffSide::Base => *old,
                    DiffSide::Compare => *new,
                };
                if marked {
                    NO_NEWLINE_MARKER
                } else {
                    ""
                }
            }
        }
    }
}

/// The complete two-column row layout for one file's hunks.
///
/// Rows are shared vertically, so a row index is the same on both sides.
/// Horizontal scrolling is shared by both columns in the view; each column
/// still has its own line-number gutter and diff decoration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitDiff {
    /// The rows in display order.
    pub rows: Vec<SplitDiffRow>,
    /// Whether the file or its summary was truncated by the daemon.
    pub truncated: bool,
}

impl SplitDiff {
    /// Build a split model from its rows.
    pub fn new(rows: Vec<SplitDiffRow>, truncated: bool) -> Self {
        Self { rows, truncated }
    }

    /// Whether there are no diff rows at all.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The number of shared rows (hunk headers, paired lines and markers).
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// The row at `index`, if it exists.
    pub fn row(&self, index: usize) -> Option<&SplitDiffRow> {
        self.rows.get(index)
    }

    /// The largest old-side line number in the split rows, or `0`.
    pub fn max_old_line_number(&self) -> u32 {
        self.rows
            .iter()
            .filter_map(|row| match row {
                SplitDiffRow::Line { old, .. } => old.as_ref().and_then(|line| line.number),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }

    /// The largest new-side line number in the split rows, or `0`.
    pub fn max_new_line_number(&self) -> u32 {
        self.rows
            .iter()
            .filter_map(|row| match row {
                SplitDiffRow::Line { new, .. } => new.as_ref().and_then(|line| line.number),
                _ => None,
            })
            .max()
            .unwrap_or(0)
    }

    /// The number of characters in the longest row on either side.
    pub fn max_line_chars(&self) -> usize {
        self.rows
            .iter()
            .map(|row| {
                let old = row.side_text(DiffSide::Base).chars().count();
                let new = row.side_text(DiffSide::Compare).chars().count();
                old.max(new)
            })
            .max()
            .unwrap_or(0)
    }

    /// The full height of the rows at `line_height`.
    pub fn content_height(&self, line_height: f32) -> f32 {
        self.rows.len() as f32 * line_height.max(0.0)
    }

    /// The furthest the shared vertical scroll may move.
    pub fn max_scroll_y(&self, viewport_height: f32, line_height: f32) -> f32 {
        (self.content_height(line_height) - viewport_height.max(0.0)).max(0.0)
    }

    /// The row range that needs shaping for a viewport.
    pub fn visible_range(
        &self,
        scroll_y: f32,
        line_height: f32,
        viewport_height: f32,
        overscan: usize,
    ) -> std::ops::Range<usize> {
        if self.rows.is_empty() || line_height <= 0.0 {
            return 0..0;
        }
        let line_height = line_height as f64;
        let max_scroll_y = self.max_scroll_y(viewport_height, line_height as f32) as f64;
        let scroll_y = (if scroll_y.is_finite() {
            scroll_y.max(0.0)
        } else {
            0.0
        } as f64)
            .min(max_scroll_y);
        let rows = (viewport_height.max(0.0) as f64 / line_height).ceil() as usize;
        let first = (scroll_y / line_height).floor() as usize;
        let count = self.row_count();
        let start = first.saturating_sub(overscan).min(count);
        let end = first
            .saturating_add(rows)
            .saturating_add(overscan)
            .min(count);
        start..end
    }

    /// The one `\n`-joined text of one side, aligned row-for-row with the
    /// other side. Selection and copy use this buffer.
    pub fn side_text(&self, side: DiffSide) -> String {
        let mut text = String::new();
        for (index, row) in self.rows.iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            text.push_str(row.side_text(side));
        }
        text
    }

    /// The calm footer note shown when the daemon truncated the file.
    pub fn truncated_note(&self) -> Option<String> {
        self.truncated.then(|| {
            format!(
                "Showing the first {} line{}; the document is larger than the preview limit.",
                self.rows.len(),
                if self.rows.len() == 1 { "" } else { "s" }
            )
        })
    }
}

/// Build the side-by-side rows for one file's hunks.
///
/// Context lines occupy one row with both line numbers. Contiguous change runs
/// pair removals and additions row-by-row in order, padding the shorter side
/// with empty fillers, so additions and deletions stay aligned. Hunk headers
/// are full-width rows and no-newline markers get their own aligned row.
pub fn split_diff_for_file(file: &ReposDiffFileResult) -> SplitDiff {
    let mut rows = Vec::new();
    for hunk in &file.hunks {
        rows.push(SplitDiffRow::HunkHeader(hunk_header(hunk)));
        let mut index = 0;
        while index < hunk.lines.len() {
            let line = &hunk.lines[index];
            match line.kind {
                DiffLineKind::Context => {
                    let old = DocumentLine::new(
                        line.old_lineno.or(line.new_lineno),
                        line.text.clone(),
                        LineDecoration::Context,
                    );
                    let new = DocumentLine::new(
                        line.new_lineno.or(line.old_lineno),
                        line.text.clone(),
                        LineDecoration::Context,
                    );
                    rows.push(SplitDiffRow::Line {
                        old: Some(old),
                        new: Some(new),
                    });
                    if line.no_newline {
                        rows.push(SplitDiffRow::NoNewline {
                            old: true,
                            new: true,
                        });
                    }
                    index += 1;
                }
                DiffLineKind::Removed | DiffLineKind::Added => {
                    let mut removed = Vec::new();
                    let mut added = Vec::new();
                    while index < hunk.lines.len()
                        && hunk.lines[index].kind != DiffLineKind::Context
                    {
                        let changed = &hunk.lines[index];
                        match changed.kind {
                            DiffLineKind::Removed => removed.push(changed),
                            DiffLineKind::Added => added.push(changed),
                            DiffLineKind::Context => {}
                        }
                        index += 1;
                    }
                    let paired = removed.len().max(added.len());
                    for pair_index in 0..paired {
                        let old_line = removed.get(pair_index).copied();
                        let new_line = added.get(pair_index).copied();
                        let old = old_line.map(|line| {
                            DocumentLine::new(
                                line.old_lineno,
                                line.text.clone(),
                                LineDecoration::Removed,
                            )
                        });
                        let new = new_line.map(|line| {
                            DocumentLine::new(
                                line.new_lineno,
                                line.text.clone(),
                                LineDecoration::Added,
                            )
                        });
                        let old_marker = old_line.is_some_and(|line| line.no_newline);
                        let new_marker = new_line.is_some_and(|line| line.no_newline);
                        rows.push(SplitDiffRow::Line { old, new });
                        if old_marker || new_marker {
                            rows.push(SplitDiffRow::NoNewline {
                                old: old_marker,
                                new: new_marker,
                            });
                        }
                    }
                }
            }
        }
    }
    let truncated = file.truncated || file.file.as_ref().is_some_and(|summary| summary.truncated);
    SplitDiff::new(rows, truncated)
}

/// The unified hunk header, including its optional section text.
pub fn hunk_header(hunk: &DiffHunk) -> String {
    let mut header = format!(
        "@@ -{},{} +{},{} @@",
        hunk.old_start, hunk.old_len, hunk.new_start, hunk.new_len
    );
    if let Some(section) = hunk
        .section
        .as_deref()
        .filter(|section| !section.is_empty())
    {
        header.push(' ');
        header.push_str(section);
    }
    header
}

/// Format a selected file as a unified patch for Copy patch.
pub fn file_patch(file: &ReposDiffFileResult) -> String {
    let path = &file.path;
    let summary = file.file.as_ref();
    let old_path = summary
        .and_then(|summary| summary.old_path.as_deref())
        .unwrap_or(path);
    let status = summary.map(|summary| summary.status);

    let mut patch = String::new();
    patch.push_str(&format!("diff --git a/{old_path} b/{path}\n"));
    match status {
        Some(DiffStatus::Added) => patch.push_str("--- /dev/null\n"),
        Some(DiffStatus::Deleted) => patch.push_str(&format!("--- a/{old_path}\n")),
        _ => patch.push_str(&format!("--- a/{old_path}\n")),
    }
    match status {
        Some(DiffStatus::Deleted) => patch.push_str("+++ /dev/null\n"),
        _ => patch.push_str(&format!("+++ b/{path}\n")),
    }

    for hunk in &file.hunks {
        patch.push_str(&hunk_header(hunk));
        patch.push('\n');
        for line in &hunk.lines {
            patch.push(match line.kind {
                DiffLineKind::Context => ' ',
                DiffLineKind::Added => '+',
                DiffLineKind::Removed => '-',
            });
            patch.push_str(&line.text);
            patch.push('\n');
            if line.no_newline {
                patch.push_str("\\ No newline at end of file\n");
            }
        }
    }
    patch
}

#[cfg(test)]
mod tests {
    use super::*;
    use favetto_wire::rpc::{DiffHunk, DiffLine};

    fn target(kind: DiffTargetKind, name: &str, label: &str, unavailable: bool) -> DiffTarget {
        let id = match kind {
            DiffTargetKind::Worktree => DiffTargetId::Worktree {
                path: format!("/code/{name}"),
            },
            _ => DiffTargetId::Ref {
                name: format!("refs/{name}"),
            },
        };
        DiffTarget {
            id,
            kind,
            label: label.to_string(),
            commit: format!("{name}-commit"),
            short_commit: name.chars().take(7).collect(),
            branch: (kind == DiffTargetKind::Worktree).then(|| "main".to_string()),
            path: (kind == DiffTargetKind::Worktree).then(|| format!("/code/{name}")),
            dirty: kind == DiffTargetKind::Worktree,
            unavailable,
            reason: unavailable.then(|| "missing".to_string()),
        }
    }

    fn targets() -> Vec<DiffTarget> {
        vec![
            target(DiffTargetKind::Worktree, "main", "main", false),
            target(DiffTargetKind::Branch, "heads/feature", "feature", false),
            target(
                DiffTargetKind::RemoteBranch,
                "remotes/origin/main",
                "origin/main",
                false,
            ),
            target(DiffTargetKind::Tag, "tags/v1", "v1", true),
        ]
    }

    fn file(path: &str, status: DiffStatus) -> DiffFileSummary {
        DiffFileSummary {
            path: path.to_string(),
            old_path: None,
            status,
            binary: false,
            additions: 2,
            deletions: 1,
            mode_changed: false,
            non_utf8: false,
            symlink: false,
            submodule: false,
            truncated: false,
        }
    }

    fn hunk() -> DiffHunk {
        DiffHunk {
            old_start: 10,
            old_len: 2,
            new_start: 10,
            new_len: 3,
            section: Some("fn main()".to_string()),
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Context,
                    old_lineno: Some(10),
                    new_lineno: Some(10),
                    text: "fn main() {".to_string(),
                    no_newline: false,
                },
                DiffLine {
                    kind: DiffLineKind::Removed,
                    old_lineno: Some(11),
                    new_lineno: None,
                    text: "    old();".to_string(),
                    no_newline: false,
                },
                DiffLine {
                    kind: DiffLineKind::Added,
                    old_lineno: None,
                    new_lineno: Some(11),
                    text: "    new();".to_string(),
                    no_newline: true,
                },
            ],
        }
    }

    fn file_result(revision: &str, path: &str) -> ReposDiffFileResult {
        ReposDiffFileResult {
            repo: "favetto".to_string(),
            revision: revision.to_string(),
            path: path.to_string(),
            available: true,
            stale: false,
            reason: None,
            file: Some(file(path, DiffStatus::Modified)),
            hunks: vec![hunk()],
            crlf: false,
            truncated: false,
        }
    }

    fn targets_result() -> ReposDiffTargetsResult {
        ReposDiffTargetsResult {
            repo: "favetto".to_string(),
            path: "/code/favetto".to_string(),
            available: true,
            reason: None,
            head: Some("1234567".to_string()),
            branch: Some("main".to_string()),
            targets: targets(),
        }
    }

    fn summary_result(revision: &str) -> ReposDiffResult {
        ReposDiffResult {
            repo: "favetto".to_string(),
            available: true,
            reason: None,
            revision: revision.to_string(),
            base: Some(target(DiffTargetKind::Branch, "heads/main", "main", false)),
            compare: Some(target(DiffTargetKind::Worktree, "main", "main", false)),
            files: vec![file("src/main.rs", DiffStatus::Modified)],
            additions: 2,
            deletions: 1,
            truncated: false,
        }
    }

    #[test]
    fn targets_are_grouped_in_deterministic_order_and_filtered_case_insensitively() {
        let rows = targets();
        let groups = grouped_targets(&rows, "");
        let titles: Vec<_> = groups.iter().map(|(group, _)| group.title()).collect();
        assert_eq!(titles, ["WORKTREES", "BRANCHES", "REMOTE BRANCHES", "TAGS"]);
        assert_eq!(groups[0].1[0].label, "main");
        assert_eq!(groups[3].1[0].label, "v1");

        let filtered = filter_targets(&rows, "ORIGIN");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].label, "origin/main");

        let by_path = filter_targets(&rows, "/code/main");
        assert_eq!(by_path.len(), 1);
        assert_eq!(by_path[0].kind, DiffTargetKind::Worktree);
    }

    #[test]
    fn defaults_prefer_origin_head_then_main_and_the_first_worktree() {
        let mut rows = targets();
        rows.insert(
            0,
            target(
                DiffTargetKind::RemoteBranch,
                "remotes/origin/HEAD",
                "origin/HEAD",
                false,
            ),
        );
        let selection = default_selection(&rows).expect("defaults");
        assert_eq!(
            selection.base,
            DiffTargetId::Ref {
                name: "refs/remotes/origin/HEAD".to_string()
            }
        );
        assert_eq!(
            selection.compare,
            DiffTargetId::Worktree {
                path: "/code/main".to_string()
            }
        );

        // Without origin/HEAD, origin/main is preferred over a feature branch.
        let selection = default_selection(&targets()).expect("defaults");
        assert_eq!(
            selection.base,
            DiffTargetId::Ref {
                name: "refs/remotes/origin/main".to_string()
            },
            "the remote default branch is the fallback"
        );

        // Unavailable targets never become a side.
        let rows = vec![
            target(DiffTargetKind::Worktree, "main", "main", true),
            target(DiffTargetKind::Tag, "tags/v1", "v1", false),
        ];
        assert_eq!(default_selection(&rows), None);
    }

    #[test]
    fn files_filter_on_new_and_old_paths_and_count_from_the_summary() {
        let mut rows = vec![
            file("src/main.rs", DiffStatus::Modified),
            file("docs/readme.md", DiffStatus::Added),
        ];
        rows[1].old_path = Some("old/readme.md".to_string());

        assert_eq!(filter_files(&rows, "MAIN").len(), 1);
        assert_eq!(filter_files(&rows, "old/").len(), 1);
        assert_eq!(filter_files(&rows, "  ").len(), 2);

        let summary = DiffSummary {
            files: 2,
            additions: 4,
            deletions: 1,
        };
        assert_eq!(summary.label(), "2 files, +4 -1");
        assert_eq!(
            DiffSummary {
                files: 1,
                ..summary
            }
            .label(),
            "1 file, +4 -1"
        );
    }

    #[test]
    fn the_picker_sets_a_side_and_unavailable_rows_are_inert() {
        let mut state = DiffState::default();
        state.set_repo(Some("favetto".to_string()));
        let request = state.begin_targets().expect("request");
        assert!(state.accept_targets(&request, targets_result()));
        assert!(state.selection().is_some());

        assert!(state.open_picker(DiffSide::Base));
        // Highlight the unavailable tag and confirm: nothing changes.
        let rows = state.picker_rows();
        let tag_index = rows
            .iter()
            .position(|target| target.label == "v1")
            .expect("tag row");
        state.select_picker_row(tag_index);
        assert_eq!(state.choose_picker_target(), None);
        assert!(
            state.is_picker_open(),
            "an inert row leaves the picker open"
        );

        state.select_picker_row(0);
        let chosen = state.choose_picker_target().expect("a worktree choice");
        assert_eq!(chosen.0, DiffSide::Base);
        assert!(!state.is_picker_open());
        assert_eq!(state.base(), Some(&chosen.1));
    }

    #[test]
    fn stale_targets_and_summary_replies_are_dropped() {
        let mut state = DiffState::default();
        state.set_repo(Some("favetto".to_string()));
        let request = state.begin_targets().expect("request");
        // A reply from the previous repo scope is not applied.
        state.set_repo(Some("other".to_string()));
        assert!(!state.accept_targets(&request, targets_result()));
        assert!(state.targets().is_idle());

        state.set_repo(Some("favetto".to_string()));
        let request = state.begin_targets().expect("request");
        assert!(state.accept_targets(&request, targets_result()));

        // A reply for an older request id is dropped.
        let stale = state.begin_summary().expect("summary request");
        let request = state.begin_summary().expect("summary request");
        assert!(!state.accept_summary(&stale, summary_result("old")));
        assert!(state.accept_summary(&request, summary_result("r1")));
        assert_eq!(state.revision(), Some("r1"));
        assert_eq!(state.selected_path(), Some("src/main.rs"));

        // A summary for a different selection is dropped.
        let request = state.begin_summary().expect("summary request");
        state.set_target(
            DiffSide::Compare,
            DiffTargetId::Ref {
                name: "refs/heads/feature".to_string(),
            },
        );
        assert!(!state.accept_summary(&request, summary_result("r2")));
    }

    #[test]
    fn a_stale_file_reply_never_replaces_the_current_file() {
        let mut state = DiffState::default();
        state.set_repo(Some("favetto".to_string()));
        let request = state.begin_targets().expect("request");
        assert!(state.accept_targets(&request, targets_result()));
        let request = state.begin_summary().expect("summary request");
        assert!(state.accept_summary(&request, summary_result("r1")));

        let request = state.begin_file().expect("file request");
        // A new summary revision invalidates the in-flight file request.
        let summary = state.begin_summary().expect("summary request");
        assert!(state.accept_summary(&summary, summary_result("r2")));
        assert!(!state.accept_file(&request, file_result("r1", "src/main.rs")));

        let request = state.begin_file().expect("fresh file request");
        assert_eq!(request.revision, "r2");
        assert!(state.accept_file(&request, file_result("r2", "src/main.rs")));
        assert_eq!(state.file_body(), Some(DiffFileBody::Hunks));
    }

    #[test]
    fn refresh_keeps_the_previous_file_until_the_new_one_lands() {
        let mut state = DiffState::default();
        state.set_repo(Some("favetto".to_string()));
        let request = state.begin_targets().expect("request");
        assert!(state.accept_targets(&request, targets_result()));
        let request = state.begin_summary().expect("summary request");
        assert!(state.accept_summary(&request, summary_result("r1")));
        let request = state.begin_file().expect("file request");
        assert!(state.accept_file(&request, file_result("r1", "src/main.rs")));

        // A revision change keeps the r1 file on screen until r2 arrives.
        let summary = state.begin_summary().expect("summary request");
        assert!(state.accept_summary(&summary, summary_result("r2")));
        let request = state.begin_file().expect("refresh file request");
        assert!(state.file().is_refreshing());
        assert_eq!(
            state.file_data().map(|file| file.revision.as_str()),
            Some("r1"),
            "the previous file stays visible while the next one loads"
        );
        assert!(state.accept_file(&request, file_result("r2", "src/main.rs")));
    }

    #[test]
    fn refresh_preserves_the_selection_and_picks_the_nearest_surviving_file() {
        fn summary_with_paths(revision: &str, paths: &[&str]) -> ReposDiffResult {
            let mut summary = summary_result(revision);
            summary.files = paths
                .iter()
                .map(|path| file(path, DiffStatus::Modified))
                .collect();
            summary
        }

        let mut state = DiffState::default();
        state.set_repo(Some("favetto".to_string()));
        let targets = state.begin_targets().expect("targets request");
        assert!(state.accept_targets(&targets, targets_result()));
        let request = state.begin_summary().expect("summary request");
        assert!(state.accept_summary(
            &request,
            summary_with_paths("r1", &["a.rs", "b.rs", "c.rs"])
        ));
        assert_eq!(state.selected_path(), Some("a.rs"));

        state.file_filter_mut().set_value("rs".to_string());
        state.select_file("b.rs").expect("select b");
        let request = state.begin_summary().expect("refresh request");
        assert!(state.accept_summary(&request, summary_with_paths("r2", &["a.rs", "c.rs"])));
        assert_eq!(
            state.selected_path(),
            Some("c.rs"),
            "the following row shifts into the deleted file's place"
        );
        assert_eq!(state.file_filter().value(), "rs");

        // Deleting the last selected row falls back to the previous surviving row.
        let request = state.begin_summary().expect("refresh request");
        assert!(state.accept_summary(&request, summary_with_paths("r3", &["a.rs"])));
        assert_eq!(state.selected_path(), Some("a.rs"));

        // A still-present selection survives, and an empty diff clears it.
        let request = state.begin_summary().expect("refresh request");
        assert!(state.accept_summary(&request, summary_with_paths("r4", &["a.rs", "d.rs"])));
        assert_eq!(state.selected_path(), Some("a.rs"));
        let request = state.begin_summary().expect("refresh request");
        assert!(state.accept_summary(&request, summary_with_paths("r5", &[])));
        assert_eq!(state.selected_path(), None);
    }

    #[test]
    fn binary_truncated_and_unavailable_bodies_are_explicit() {
        let mut binary = file_result("r1", "image.png");
        binary.file.as_mut().expect("summary").binary = true;
        assert_eq!(file_body(&binary), DiffFileBody::Binary);

        let mut truncated = file_result("r1", "big.rs");
        truncated.truncated = true;
        let document = document_for_file(&truncated);
        assert!(document.truncated);
        assert!(document.truncated_note().is_some());

        let mut stale = file_result("r1", "src/main.rs");
        stale.stale = true;
        assert!(matches!(file_body(&stale), DiffFileBody::Stale { .. }));

        let mut unavailable = file_result("r1", "src/main.rs");
        unavailable.available = false;
        assert!(matches!(
            file_body(&unavailable),
            DiffFileBody::Unavailable { .. }
        ));
    }

    #[test]
    fn hunks_become_numbered_decorated_document_rows() {
        let document = document_for_file(&file_result("r1", "src/main.rs"));
        let texts: Vec<_> = document
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(
            texts,
            [
                "@@ -10,2 +10,3 @@ fn main()",
                "fn main() {",
                "    old();",
                "    new();",
                "\\ No newline at end of file",
            ]
        );
        assert_eq!(document.lines[0].number, None);
        assert_eq!(document.lines[1].number, Some(10));
        assert_eq!(document.lines[2].number, Some(11));
        assert_eq!(document.lines[3].number, Some(11));
        assert_eq!(document.lines[4].number, None);
        assert_eq!(document.lines[1].decoration, LineDecoration::Context);
        assert_eq!(document.lines[2].decoration, LineDecoration::Removed);
        assert_eq!(document.lines[3].decoration, LineDecoration::Added);
        assert_eq!(document.lines[0].decoration, LineDecoration::HunkHeader);
    }

    fn diff_line(
        kind: DiffLineKind,
        old_lineno: Option<u32>,
        new_lineno: Option<u32>,
        text: &str,
        no_newline: bool,
    ) -> DiffLine {
        DiffLine {
            kind,
            old_lineno,
            new_lineno,
            text: text.to_string(),
            no_newline,
        }
    }

    #[test]
    fn split_rows_pair_context_and_unequal_change_runs_with_fillers() {
        let mut file = file_result("r1", "src/main.rs");
        file.hunks = vec![DiffHunk {
            old_start: 10,
            old_len: 3,
            new_start: 10,
            new_len: 2,
            section: Some("fn main()".to_string()),
            lines: vec![
                diff_line(
                    DiffLineKind::Context,
                    Some(10),
                    Some(10),
                    "fn main() {",
                    false,
                ),
                diff_line(DiffLineKind::Removed, Some(11), None, "    old_a();", false),
                diff_line(DiffLineKind::Removed, Some(12), None, "    old_b();", false),
                diff_line(DiffLineKind::Added, None, Some(11), "    new();", false),
                diff_line(DiffLineKind::Context, Some(13), Some(12), "}", false),
            ],
        }];

        let split = split_diff_for_file(&file);
        assert_eq!(split.row_count(), 5);
        assert_eq!(
            split.rows[0],
            SplitDiffRow::HunkHeader("@@ -10,3 +10,2 @@ fn main()".to_string())
        );

        let SplitDiffRow::Line { old, new } = &split.rows[1] else {
            panic!("expected a paired context row");
        };
        let old = old.as_ref().expect("context old");
        let new = new.as_ref().expect("context new");
        assert_eq!((old.number, old.text.as_str()), (Some(10), "fn main() {"));
        assert_eq!((new.number, new.text.as_str()), (Some(10), "fn main() {"));
        assert_eq!(old.decoration, LineDecoration::Context);
        assert_eq!(new.decoration, LineDecoration::Context);

        let SplitDiffRow::Line { old, new } = &split.rows[2] else {
            panic!("expected a paired change row");
        };
        assert_eq!(old.as_ref().map(|line| line.number), Some(Some(11)));
        assert_eq!(new.as_ref().map(|line| line.number), Some(Some(11)));
        assert_eq!(
            old.as_ref().map(|line| line.decoration.clone()),
            Some(LineDecoration::Removed)
        );
        assert_eq!(
            new.as_ref().map(|line| line.decoration.clone()),
            Some(LineDecoration::Added)
        );

        // The extra removal gets an empty filler on the new side.
        let SplitDiffRow::Line { old, new } = &split.rows[3] else {
            panic!("expected a padded removal row");
        };
        assert_eq!(old.as_ref().and_then(|line| line.number), Some(12));
        assert!(new.is_none());

        let SplitDiffRow::Line { old, new } = &split.rows[4] else {
            panic!("expected the trailing context row");
        };
        assert_eq!(old.as_ref().and_then(|line| line.number), Some(13));
        assert_eq!(new.as_ref().and_then(|line| line.number), Some(12));
    }

    #[test]
    fn split_handles_pure_additions_deletions_and_zero_context_hunks() {
        let mut file = file_result("r1", "src/main.rs");
        file.hunks = vec![
            DiffHunk {
                old_start: 1,
                old_len: 0,
                new_start: 1,
                new_len: 2,
                section: None,
                lines: vec![
                    diff_line(DiffLineKind::Added, None, Some(1), "first();", false),
                    diff_line(DiffLineKind::Added, None, Some(2), "second();", false),
                ],
            },
            DiffHunk {
                old_start: 20,
                old_len: 2,
                new_start: 19,
                new_len: 0,
                section: Some("tail".to_string()),
                lines: vec![
                    diff_line(DiffLineKind::Removed, Some(20), None, "gone_a();", false),
                    diff_line(DiffLineKind::Removed, Some(21), None, "gone_b();", false),
                ],
            },
        ];

        let split = split_diff_for_file(&file);
        assert_eq!(split.row_count(), 6);
        assert_eq!(
            split.rows[0],
            SplitDiffRow::HunkHeader("@@ -1,0 +1,2 @@".to_string())
        );
        for (index, expected) in [(1, 1), (2, 2)] {
            let SplitDiffRow::Line { old, new } = &split.rows[index] else {
                panic!("expected an addition row");
            };
            assert!(old.is_none(), "pure addition has an empty old filler");
            assert_eq!(new.as_ref().and_then(|line| line.number), Some(expected));
        }
        assert_eq!(
            split.rows[3],
            SplitDiffRow::HunkHeader("@@ -20,2 +19,0 @@ tail".to_string())
        );
        for (index, expected) in [(4, 20), (5, 21)] {
            let SplitDiffRow::Line { old, new } = &split.rows[index] else {
                panic!("expected a deletion row");
            };
            assert_eq!(old.as_ref().and_then(|line| line.number), Some(expected));
            assert!(new.is_none(), "pure deletion has an empty new filler");
        }
    }

    #[test]
    fn split_no_newline_markers_and_truncation_stay_aligned() {
        let mut file = file_result("r1", "src/main.rs");
        file.hunks = vec![DiffHunk {
            old_start: 1,
            old_len: 3,
            new_start: 1,
            new_len: 3,
            section: None,
            lines: vec![
                diff_line(DiffLineKind::Context, Some(1), Some(1), "same", true),
                diff_line(DiffLineKind::Removed, Some(2), None, "old", true),
                diff_line(DiffLineKind::Added, None, Some(2), "new", false),
                diff_line(DiffLineKind::Added, None, Some(3), "extra", false),
            ],
        }];
        file.truncated = true;

        let split = split_diff_for_file(&file);
        assert_eq!(
            split.rows[1],
            SplitDiffRow::Line {
                old: Some(DocumentLine::new(Some(1), "same", LineDecoration::Context)),
                new: Some(DocumentLine::new(Some(1), "same", LineDecoration::Context)),
            }
        );
        assert_eq!(
            split.rows[2],
            SplitDiffRow::NoNewline {
                old: true,
                new: true
            }
        );
        assert_eq!(
            split.rows[4],
            SplitDiffRow::NoNewline {
                old: true,
                new: false
            }
        );
        assert_eq!(
            split.rows[5].side_text(DiffSide::Base),
            "",
            "the extra addition has no base cell"
        );
        assert_eq!(split.rows[5].side_text(DiffSide::Compare), "extra");
        assert!(split.truncated);
        assert!(split.truncated_note().is_some());
        assert!(split.side_text(DiffSide::Base).contains(NO_NEWLINE_MARKER));
        assert_eq!(
            split
                .side_text(DiffSide::Compare)
                .matches(NO_NEWLINE_MARKER)
                .count(),
            1,
            "the marker only appears on the side that lacks a newline"
        );
        assert_eq!(split.max_old_line_number(), 2);
        assert_eq!(split.max_new_line_number(), 3);
        assert!(!split.is_empty());
        assert!(split.visible_range(0.0, 18.0, 36.0, 0).end <= split.row_count());

        let mut summary_truncated = file_result("r1", "src/main.rs");
        summary_truncated.file.as_mut().expect("summary").truncated = true;
        assert!(split_diff_for_file(&summary_truncated).truncated);
    }

    #[test]
    fn the_patch_text_has_headers_markers_and_the_no_newline_marker() {
        let patch = file_patch(&file_result("r1", "src/main.rs"));
        assert!(patch.starts_with("diff --git a/src/main.rs b/src/main.rs\n"));
        assert!(patch.contains("--- a/src/main.rs\n+++ b/src/main.rs\n"));
        assert!(patch.contains("@@ -10,2 +10,3 @@ fn main()\n"));
        assert!(patch.contains(" fn main() {\n-    old();\n+    new();\n"));
        assert!(patch.contains("\\ No newline at end of file\n"));
    }
}
