//! The pure Files tree model.
//!
//! `repos.files` returns a flat, bounded, repo-relative snapshot. The GPUI panel
//! needs a visible, navigable tree, so this module derives directories from file
//! paths, keeps the expanded set and the selection, and flattens only the rows
//! the panel should paint. It is deliberately free of GPUI types (docs/design/
//! workspace-ui.md §4): sorting, filtering, expansion and the selection clamp
//! are unit-tested without a window.
//!
//! Rules implemented here:
//!
//! - directories sort before files at every level, then case-insensitive natural
//!   order (`file2` before `file10`);
//! - the root is always expanded and its immediate children are visible, while
//!   deeper directories start collapsed;
//! - a filter is a case-insensitive literal substring over the full repo-relative
//!   path, auto-expands matching ancestors and leaves the stored expansion alone
//!   so clearing the query restores it;
//! - the selection is a stable index that is clamped after every rebuild, and a
//!   refresh keeps the selected path when it still exists (otherwise its nearest
//!   surviving ancestor);
//! - a repository switch starts a fresh tree with no stale expansion.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use favetto_wire::rpc::ReposFilesResult;

use crate::file_icons::{resolve_path, FileIcon};

/// The fixed row height the panel's virtualized list uses.
pub const FILES_ROW_HEIGHT: f32 = 32.0;

/// The horizontal indent applied per tree depth.
pub const FILES_INDENT: f32 = 12.0;

/// A sane cap on the depth indentation so a pathological path cannot push the
/// name off the panel.
pub const FILES_MAX_INDENT_DEPTH: usize = 16;

/// How many rows `PgUp`/`PgDn` move when the panel does not know its viewport.
pub const FILES_PAGE_ROWS: usize = 10;

/// One normalized `repos.files` snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoFilesSnapshot {
    /// The registered repo the snapshot belongs to.
    pub repo: String,
    /// The daemon-host checkout root, for display only.
    pub cwd: String,
    /// Whether the checkout was a readable git working tree.
    pub available: bool,
    /// Why the checkout was unavailable, for display.
    pub reason: Option<String>,
    /// Repo-relative, `/`-separated, sorted and deduplicated paths.
    pub files: Vec<String>,
    /// Whether discovery hit the file cap.
    pub truncated: bool,
}

impl RepoFilesSnapshot {
    /// Build a snapshot from a typed `repos.files` result.
    pub fn from_result(result: ReposFilesResult) -> Self {
        Self {
            repo: result.repo,
            cwd: result.cwd,
            available: result.available,
            reason: result.reason,
            files: normalize_files(result.files),
            truncated: result.truncated,
        }
    }

    /// Build an available snapshot from raw paths (tests and simulations).
    #[cfg(test)]
    pub fn new(
        repo: impl Into<String>,
        cwd: impl Into<String>,
        files: Vec<String>,
        truncated: bool,
    ) -> Self {
        Self {
            repo: repo.into(),
            cwd: cwd.into(),
            available: true,
            reason: None,
            files: normalize_files(files),
            truncated,
        }
    }

    /// Build an unavailable snapshot that explains why the checkout cannot be
    /// browsed.
    #[cfg(test)]
    pub fn unavailable(
        repo: impl Into<String>,
        cwd: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            repo: repo.into(),
            cwd: cwd.into(),
            available: false,
            reason: Some(reason.into()),
            files: Vec::new(),
            truncated: false,
        }
    }
}

impl From<ReposFilesResult> for RepoFilesSnapshot {
    fn from(result: ReposFilesResult) -> Self {
        Self::from_result(result)
    }
}

/// Normalize the daemon's paths: trim a leading `./`, drop empty entries and
/// deduplicate, keeping the first occurrence.
fn normalize_files(files: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::with_capacity(files.len());
    for file in files {
        let file = file.trim_start_matches("./");
        if file.is_empty() || file.starts_with('/') || !seen.insert(file.to_string()) {
            continue;
        }
        normalized.push(file.to_string());
    }
    normalized
}

/// One derived tree node.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeNode {
    path: String,
    name: String,
    is_dir: bool,
}

/// One visible row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRow {
    /// The full repo-relative path.
    pub path: String,
    /// The final path component, painted as the row label.
    pub name: String,
    /// Zero-based tree depth (the root is `-1`, its children are `0`).
    pub depth: usize,
    /// Whether the row is a directory.
    pub is_dir: bool,
    /// For a directory, whether its children are painted below it.
    pub expanded: bool,
    /// The resolved file-type icon key.
    pub icon: FileIcon,
    /// The inferred MIME type (`inode/directory` for directories).
    pub mime: &'static str,
}

/// The Files tree and its per-panel session state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoFiles {
    snapshot: Option<RepoFilesSnapshot>,
    children: BTreeMap<String, Vec<TreeNode>>,
    node_paths: HashSet<String>,
    dirs: Vec<String>,
    expanded: HashSet<String>,
    query: String,
    rows: Vec<FileRow>,
    selected: usize,
    visible_files: usize,
    matched_files: usize,
}

impl RepoFiles {
    /// Replace the snapshot.
    ///
    /// A refresh keeps the expanded set and the selected path when possible; a
    /// repository switch clears the expansion and starts a fresh tree.
    pub fn apply(&mut self, snapshot: RepoFilesSnapshot) {
        let previous_path = self.selection_path().map(str::to_string);
        let previous_repo = self.snapshot.as_ref().map(|snapshot| snapshot.repo.clone());
        let repo_changed = previous_repo.as_deref() != Some(snapshot.repo.as_str());

        if repo_changed {
            self.expanded.clear();
            self.selected = 0;
        }
        self.build_tree(&snapshot);
        self.snapshot = Some(snapshot);
        let preserve = if repo_changed { None } else { previous_path };
        self.rebuild(preserve.as_deref());
    }

    /// Drop the snapshot and every derived row.
    ///
    /// The filter text and the panel's open state are session-scoped, so they
    /// deliberately survive a transient "no active repo" state.
    pub fn reset(&mut self) {
        self.snapshot = None;
        self.children.clear();
        self.node_paths.clear();
        self.dirs.clear();
        self.expanded.clear();
        self.rows.clear();
        self.selected = 0;
        self.visible_files = 0;
        self.matched_files = 0;
    }

    /// The registered repo name, when a snapshot is loaded.
    pub fn repo(&self) -> Option<&str> {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.repo.as_str())
    }

    /// The daemon-host checkout root, for display only.
    pub fn cwd(&self) -> &str {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.cwd.as_str())
            .unwrap_or_default()
    }

    /// Whether the checkout could be read.
    pub fn available(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_none_or(|snapshot| snapshot.available)
    }

    /// Why the checkout could not be read, for display.
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.reason.as_deref())
    }

    /// Whether the daemon reported a truncated snapshot.
    pub fn truncated(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.truncated)
    }

    /// The total number of files in the snapshot.
    pub fn total_files(&self) -> usize {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.files.len())
            .unwrap_or(0)
    }

    /// The visible, flattened rows.
    pub fn rows(&self) -> &[FileRow] {
        &self.rows
    }

    /// The highlighted row index, clamped into the visible rows.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The highlighted row.
    pub fn selected_row(&self) -> Option<&FileRow> {
        self.rows.get(self.selected)
    }

    /// The highlighted repo-relative path.
    pub fn selection_path(&self) -> Option<&str> {
        self.selected_row().map(|row| row.path.as_str())
    }

    /// The active filter text.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// How many files match the current filter (all files when it is empty).
    pub fn matched_files(&self) -> usize {
        if self.query.is_empty() {
            self.total_files()
        } else {
            self.matched_files
        }
    }

    /// How many file rows are currently visible.
    pub fn visible_files(&self) -> usize {
        self.visible_files
    }

    /// Move the highlight, clamped at both ends.
    pub fn move_selection(&mut self, delta: isize) {
        if self.rows.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.rows.len() - 1;
        self.selected = (self.selected as isize + delta).clamp(0, last as isize) as usize;
    }

    /// Highlight the first visible row.
    pub fn select_first(&mut self) {
        self.selected = 0;
    }

    /// Highlight the last visible row.
    pub fn select_last(&mut self) {
        self.selected = self.rows.len().saturating_sub(1);
    }

    /// Move one page up.
    pub fn page_up(&mut self) {
        self.move_selection(-(FILES_PAGE_ROWS as isize));
    }

    /// Move one page down.
    pub fn page_down(&mut self) {
        self.move_selection(FILES_PAGE_ROWS as isize);
    }

    /// Highlight a specific visible row (a click), clamped.
    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.rows.len().saturating_sub(1));
    }

    /// Set the filter query and rebuild the visible rows.
    pub fn set_query(&mut self, query: impl Into<String>) {
        let query = query.into();
        if query == self.query {
            return;
        }
        let preserve = self.selection_path().map(str::to_string);
        self.query = query;
        self.rebuild(preserve.as_deref());
    }

    /// Toggle one directory. Returns whether it is now expanded.
    ///
    /// The stored expansion is always updated, even while a filter is active:
    /// the filter only overrides what is *painted*.
    pub fn toggle_dir(&mut self, path: &str) -> bool {
        if !self.node_paths.contains(path) || !self.is_dir_path(path) {
            return false;
        }
        let expanded = if self.expanded.remove(path) {
            false
        } else {
            self.expanded.insert(path.to_string());
            true
        };
        let preserve = self.selection_path().map(str::to_string);
        self.rebuild(preserve.as_deref());
        expanded
    }

    /// Expand every directory.
    pub fn expand_all(&mut self) {
        self.expanded = self.dirs.iter().cloned().collect();
        let preserve = self.selection_path().map(str::to_string);
        self.rebuild(preserve.as_deref());
    }

    /// Collapse every directory (the root stays implicitly expanded).
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        let preserve = self.selection_path().map(str::to_string);
        self.rebuild(preserve.as_deref());
    }

    /// The highlighted row is a directory.
    pub fn selected_is_dir(&self) -> bool {
        self.selected_row().is_some_and(|row| row.is_dir)
    }

    /// Toggle the highlighted directory or activate the highlighted file.
    ///
    /// Returns the file path to activate, or `None` when a directory was
    /// toggled (the panel's v1 file action copies that path).
    pub fn toggle_or_activate_selected(&mut self) -> Option<String> {
        let row = self.selected_row()?.clone();
        if row.is_dir {
            self.toggle_dir(&row.path);
            None
        } else {
            Some(row.path)
        }
    }

    /// `→`: expand a collapsed directory, or move into its first child.
    pub fn expand_selected(&mut self) {
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        if !row.is_dir {
            return;
        }
        let expanded = !self.query.is_empty() || self.expanded.contains(&row.path);
        if !expanded {
            self.toggle_dir(&row.path);
            return;
        }
        if self
            .rows
            .get(self.selected + 1)
            .is_some_and(|next| next.depth == row.depth + 1)
        {
            self.selected += 1;
        }
    }

    /// `←`: collapse an expanded directory, or move to the parent row.
    pub fn collapse_selected(&mut self) {
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        if row.is_dir && self.query.is_empty() && self.expanded.contains(&row.path) {
            self.toggle_dir(&row.path);
            return;
        }
        let Some(parent) = parent_path(&row.path) else {
            return;
        };
        if let Some(index) = self
            .rows
            .iter()
            .position(|candidate| candidate.path == parent)
        {
            self.selected = index;
        }
    }

    /// Reveal a path: clear a filter that hides it, expand its ancestors and
    /// select its row.
    ///
    /// Returns whether the path belongs to the current snapshot. The panel uses
    /// this for the shared `RevealFile` action.
    pub fn reveal_path(&mut self, path: &str) -> bool {
        if !self.node_paths.contains(path) {
            return false;
        }
        if !self.query.is_empty() && !path_matches(path, &self.query) {
            self.query.clear();
        }
        let mut ancestor = String::new();
        for part in path
            .split('/')
            .take(path.split('/').count().saturating_sub(1))
        {
            if ancestor.is_empty() {
                ancestor.push_str(part);
            } else {
                ancestor.push('/');
                ancestor.push_str(part);
            }
            self.expanded.insert(ancestor.clone());
        }
        self.rebuild(Some(path));
        true
    }

    fn build_tree(&mut self, snapshot: &RepoFilesSnapshot) {
        self.children.clear();
        self.node_paths.clear();
        self.dirs.clear();

        for file in &snapshot.files {
            let parts: Vec<&str> = file.split('/').filter(|part| !part.is_empty()).collect();
            if parts.is_empty() {
                continue;
            }
            let mut parent = String::new();
            for (index, part) in parts.iter().enumerate() {
                let is_dir = index + 1 < parts.len();
                let path = if parent.is_empty() {
                    (*part).to_string()
                } else {
                    format!("{parent}/{part}")
                };
                if self.node_paths.insert(path.clone()) {
                    if is_dir {
                        self.dirs.push(path.clone());
                    }
                    self.children
                        .entry(parent.clone())
                        .or_default()
                        .push(TreeNode {
                            path: path.clone(),
                            name: (*part).to_string(),
                            is_dir,
                        });
                }
                parent = path;
            }
        }

        for children in self.children.values_mut() {
            children.sort_by(compare_nodes);
        }
        self.dirs.sort();
    }

    fn is_dir_path(&self, path: &str) -> bool {
        self.children.contains_key(path)
    }

    fn rebuild(&mut self, preserve: Option<&str>) {
        let query_active = !self.query.trim().is_empty();
        let matched: HashSet<String> = if query_active {
            self.snapshot
                .as_ref()
                .map(|snapshot| {
                    snapshot
                        .files
                        .iter()
                        .filter(|file| path_matches(file, &self.query))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        } else {
            HashSet::new()
        };

        let mut visible_dirs = HashSet::new();
        if query_active {
            for file in &matched {
                let mut ancestor = String::new();
                let count = file.split('/').count().saturating_sub(1);
                for part in file.split('/').take(count) {
                    if ancestor.is_empty() {
                        ancestor.push_str(part);
                    } else {
                        ancestor.push('/');
                        ancestor.push_str(part);
                    }
                    visible_dirs.insert(ancestor.clone());
                }
            }
        }

        let mut rows = Vec::new();
        self.flatten("", 0, query_active, &matched, &visible_dirs, &mut rows);
        self.visible_files = rows.iter().filter(|row| !row.is_dir).count();
        self.matched_files = matched.len();
        self.rows = rows;
        if self.rows.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.rows.len() - 1;
        self.selected = match preserve.and_then(|path| {
            self.rows
                .iter()
                .position(|row| row.path == path)
                .or_else(|| nearest_ancestor_index(&self.rows, path))
        }) {
            Some(index) => index,
            None => self.selected.min(last),
        };
    }

    fn flatten(
        &self,
        parent: &str,
        depth: usize,
        query_active: bool,
        matched: &HashSet<String>,
        visible_dirs: &HashSet<String>,
        rows: &mut Vec<FileRow>,
    ) {
        let Some(children) = self.children.get(parent) else {
            return;
        };
        for node in children {
            let expanded;
            if query_active {
                if node.is_dir {
                    if !visible_dirs.contains(&node.path) {
                        continue;
                    }
                    expanded = true;
                } else {
                    if !matched.contains(&node.path) {
                        continue;
                    }
                    expanded = false;
                }
            } else {
                expanded = node.is_dir && self.expanded.contains(&node.path);
            }
            let resolved = resolve_path(&node.path, node.is_dir, expanded);
            rows.push(FileRow {
                path: node.path.clone(),
                name: node.name.clone(),
                depth,
                is_dir: node.is_dir,
                expanded,
                icon: resolved.icon,
                mime: resolved.mime,
            });
            if node.is_dir && expanded {
                self.flatten(
                    &node.path,
                    depth + 1,
                    query_active,
                    matched,
                    visible_dirs,
                    rows,
                );
            }
        }
    }
}

/// The ancestor index used when the selected path disappeared: the nearest
/// surviving directory row, then the clamped old index.
fn nearest_ancestor_index(rows: &[FileRow], path: &str) -> Option<usize> {
    let mut ancestor = path;
    while let Some(index) = ancestor.rfind('/') {
        ancestor = &ancestor[..index];
        if let Some(row) = rows.iter().position(|row| row.path == ancestor) {
            return Some(row);
        }
    }
    None
}

/// The parent path of a repo-relative path, or `None` for a top-level entry.
fn parent_path(path: &str) -> Option<&str> {
    path.rfind('/').map(|index| &path[..index])
}

/// The case-insensitive literal substring rule used by the panel filter.
fn path_matches(path: &str, query: &str) -> bool {
    path.to_lowercase().contains(&query.to_lowercase())
}

/// Directories first, then case-insensitive natural order by name.
fn compare_nodes(left: &TreeNode, right: &TreeNode) -> Ordering {
    right
        .is_dir
        .cmp(&left.is_dir)
        .then_with(|| natural_cmp(&left.name, &right.name))
        .then_with(|| left.path.cmp(&right.path))
}

/// One natural-sort segment.
#[derive(Debug, PartialEq, Eq)]
enum Segment {
    Number(u128),
    Text(String),
}

fn natural_cmp(left: &str, right: &str) -> Ordering {
    let left_segments = natural_segments(left);
    let right_segments = natural_segments(right);
    for (left, right) in left_segments.iter().zip(right_segments.iter()) {
        let ordering = match (left, right) {
            (Segment::Number(left), Segment::Number(right)) => left.cmp(right),
            (Segment::Number(_), Segment::Text(_)) => Ordering::Less,
            (Segment::Text(_), Segment::Number(_)) => Ordering::Greater,
            (Segment::Text(left), Segment::Text(right)) => left.cmp(right),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left_segments
        .len()
        .cmp(&right_segments.len())
        .then_with(|| left.cmp(right))
}

fn natural_segments(value: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut chars = value.chars().peekable();
    while let Some(&character) = chars.peek() {
        if character.is_ascii_digit() {
            let mut number: u128 = 0;
            while let Some(&digit) = chars.peek() {
                let Some(value) = digit.to_digit(10) else {
                    break;
                };
                number = number.saturating_mul(10).saturating_add(value as u128);
                chars.next();
            }
            segments.push(Segment::Number(number));
        } else {
            let mut text = String::new();
            while let Some(&character) = chars.peek() {
                if character.is_ascii_digit() {
                    break;
                }
                text.extend(character.to_lowercase());
                chars.next();
            }
            segments.push(Segment::Text(text));
        }
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(paths: &[&str]) -> RepoFiles {
        let mut model = RepoFiles::default();
        model.apply(RepoFilesSnapshot::new(
            "favetto",
            "/code/favetto",
            paths.iter().map(|path| path.to_string()).collect(),
            false,
        ));
        model
    }

    fn paths(model: &RepoFiles) -> Vec<&str> {
        model.rows().iter().map(|row| row.path.as_str()).collect()
    }

    #[test]
    fn directories_are_derived_the_root_expands_and_deeper_directories_start_collapsed() {
        let model = files(&["Cargo.toml", "src/lib.rs", "src/views/files.rs"]);

        // Root children are visible; `src` is collapsed, so its files are not.
        assert_eq!(paths(&model), ["src", "Cargo.toml"]);
        assert_eq!(model.rows()[0].depth, 0);
        assert!(model.rows()[0].is_dir);
        assert!(!model.rows()[0].expanded);
        assert_eq!(model.selected(), 0);

        let mut model = model;
        assert!(model.toggle_dir("src"));
        assert_eq!(
            paths(&model),
            ["src", "src/views", "src/lib.rs", "Cargo.toml"]
        );
        assert_eq!(model.rows()[1].depth, 1);
        assert!(model.toggle_dir("src/views"));
        assert_eq!(
            paths(&model),
            [
                "src",
                "src/views",
                "src/views/files.rs",
                "src/lib.rs",
                "Cargo.toml"
            ]
        );
        assert_eq!(model.rows()[2].depth, 2);
    }

    #[test]
    fn sorting_is_directories_first_then_case_insensitive_natural_order() {
        let mut model = files(&[
            "b.txt",
            "A.txt",
            "file10",
            "file2",
            "src/z.rs",
            "src/a.rs",
            "README.md",
        ]);
        model.expand_all();
        assert_eq!(
            paths(&model),
            [
                "src",
                "src/a.rs",
                "src/z.rs",
                "A.txt",
                "b.txt",
                "file2",
                "file10",
                "README.md",
            ]
        );
        assert!(natural_cmp("file2", "file10") == Ordering::Less);
        assert!(natural_cmp("File2", "file10") == Ordering::Less);
        assert!(natural_cmp("file10", "file2") == Ordering::Greater);
        assert_eq!(
            compare_nodes(
                &TreeNode {
                    path: "z".into(),
                    name: "z".into(),
                    is_dir: true,
                },
                &TreeNode {
                    path: "a".into(),
                    name: "a".into(),
                    is_dir: false,
                },
            ),
            Ordering::Less
        );
    }

    #[test]
    fn expand_and_collapse_keep_the_selection_inside_the_visible_rows() {
        let mut model = files(&["a/one.rs", "a/two.rs", "b/three.rs", "top.txt"]);
        // Expand `a`, select its last visible child, then collapse `a`.
        model.toggle_dir("a");
        model.select_last();
        assert_eq!(model.selection_path(), Some("top.txt"));
        model.select(1); // `a/one.rs`
        assert_eq!(model.selection_path(), Some("a/one.rs"));

        model.collapse_all();
        assert_eq!(paths(&model), ["a", "b", "top.txt"]);
        assert_eq!(
            model.selection_path(),
            Some("a"),
            "a collapsed selection falls back to its nearest surviving ancestor"
        );

        model.select_last();
        model.move_selection(10);
        assert_eq!(model.selected(), 2);
        model.move_selection(-10);
        assert_eq!(model.selected(), 0);
    }

    #[test]
    fn arrow_semantics_expand_move_into_children_and_back_to_the_parent() {
        let mut model = files(&["src/lib.rs", "src/views/files.rs", "README.md"]);
        assert_eq!(model.selection_path(), Some("src"));
        model.expand_selected();
        assert_eq!(model.selection_path(), Some("src"));
        assert!(model.rows()[0].expanded);
        model.expand_selected();
        assert_eq!(
            model.selection_path(),
            Some("src/views"),
            "an expanded directory moves into its first child"
        );
        model.expand_selected();
        assert_eq!(
            model.selection_path(),
            Some("src/views"),
            "a collapsed child is expanded in place"
        );
        model.expand_selected();
        assert_eq!(model.selection_path(), Some("src/views/files.rs"));
        model.collapse_selected();
        assert_eq!(model.selection_path(), Some("src/views"));
        model.collapse_selected();
        assert_eq!(model.selection_path(), Some("src/views"));
        assert!(!model.rows()[1].expanded);
        model.collapse_selected();
        assert_eq!(model.selection_path(), Some("src"));
    }

    #[test]
    fn filtering_shows_matches_and_ancestors_then_restores_the_stored_expansion() {
        let mut model = files(&[
            "crates/favetto/src/lib.rs",
            "crates/favetto/src/state.rs",
            "gpui/src/files.rs",
            "README.md",
        ]);
        model.toggle_dir("gpui");
        model.toggle_dir("gpui/src");

        model.set_query("FAVETTO");
        assert_eq!(
            paths(&model),
            [
                "crates",
                "crates/favetto",
                "crates/favetto/src",
                "crates/favetto/src/lib.rs",
                "crates/favetto/src/state.rs",
            ],
            "matching files and every ancestor are visible"
        );
        assert_eq!(model.matched_files(), 2);
        assert_eq!(model.visible_files(), 2);
        assert!(
            model.rows()[0].expanded,
            "filtering auto-expands matching ancestors"
        );

        model.set_query("");
        assert_eq!(
            paths(&model),
            [
                "crates",
                "gpui",
                "gpui/src",
                "gpui/src/files.rs",
                "README.md"
            ],
            "the stored gpui expansion comes back when the query clears"
        );
    }

    #[test]
    fn a_zero_match_filter_is_explicit_and_clears_back_to_the_tree() {
        let mut model = files(&["README.md", "src/lib.rs"]);
        model.set_query("no-such-file");
        assert!(model.rows().is_empty());
        assert_eq!(model.matched_files(), 0);
        assert_eq!(model.selection_path(), None);
        model.set_query("");
        assert_eq!(paths(&model), ["src", "README.md"]);
    }

    #[test]
    fn a_refresh_keeps_the_selected_path_and_expansion() {
        let mut model = files(&["src/lib.rs", "src/state.rs", "README.md"]);
        model.toggle_dir("src");
        model.select(1);
        assert_eq!(model.selection_path(), Some("src/lib.rs"));

        model.apply(RepoFilesSnapshot::new(
            "favetto",
            "/code/favetto",
            vec!["src/lib.rs".into(), "src/state.rs".into(), "NEW.md".into()],
            true,
        ));
        assert_eq!(model.selection_path(), Some("src/lib.rs"));
        assert!(model.rows()[0].expanded);
        assert!(model.truncated());
    }

    #[test]
    fn a_refresh_falls_back_to_the_nearest_surviving_ancestor() {
        let mut model = files(&["src/lib.rs", "src/views/files.rs", "README.md"]);
        model.toggle_dir("src");
        model.toggle_dir("src/views");
        model.select(2);
        assert_eq!(model.selection_path(), Some("src/views/files.rs"));

        model.apply(RepoFilesSnapshot::new(
            "favetto",
            "/code/favetto",
            vec!["src/lib.rs".into(), "README.md".into()],
            false,
        ));
        assert_eq!(
            model.selection_path(),
            Some("src"),
            "the vanished file selects its nearest surviving ancestor"
        );
    }

    #[test]
    fn a_repo_switch_starts_a_fresh_tree_but_keeps_the_session_filter() {
        let mut model = files(&["src/lib.rs", "README.md"]);
        model.expand_all();
        model.select(1);
        model.set_query("lib");

        model.apply(RepoFilesSnapshot::new(
            "web",
            "/srv/web",
            vec!["app/main.ts".into(), "package.json".into()],
            false,
        ));
        assert_eq!(model.repo(), Some("web"));
        assert_eq!(model.query(), "lib");
        assert!(
            model.rows().is_empty(),
            "the new repo has no path matching the old filter"
        );

        model.set_query("");
        assert_eq!(
            paths(&model),
            ["app", "package.json"],
            "no stale expansion from the previous checkout"
        );
    }

    #[test]
    fn reveal_clears_a_hiding_filter_and_expands_the_path() {
        let mut model = files(&["src/views/files.rs", "README.md"]);
        model.set_query("README");
        assert_eq!(model.selection_path(), Some("README.md"));

        assert!(model.reveal_path("src/views/files.rs"));
        assert_eq!(model.query(), "");
        assert_eq!(model.selection_path(), Some("src/views/files.rs"));
        assert!(model.rows().iter().any(|row| row.path == "src/views"));

        assert!(!model.reveal_path("does/not/exist"));
    }

    #[test]
    fn an_unavailable_snapshot_has_no_rows_and_explains_itself() {
        let mut model = RepoFiles::default();
        model.apply(RepoFilesSnapshot::unavailable(
            "gone",
            "/srv/gone",
            "checkout directory is missing",
        ));
        assert_eq!(model.repo(), Some("gone"));
        assert!(!model.available());
        assert_eq!(
            model.unavailable_reason(),
            Some("checkout directory is missing")
        );
        assert!(model.rows().is_empty());

        model.reset();
        assert_eq!(model.repo(), None);
        assert!(model.available());
        assert_eq!(model.total_files(), 0);
    }

    #[test]
    fn rows_carry_resolved_icons_and_mime_types() {
        let mut model = files(&[
            "src/main.rs",
            "Cargo.toml",
            "Dockerfile",
            "README.md",
            "assets/logo.png",
            "archive.tar.gz",
            "unknown.xyz",
        ]);
        fn row<'a>(model: &'a RepoFiles, path: &str) -> &'a FileRow {
            model
                .rows()
                .iter()
                .find(|row| row.path == path)
                .unwrap_or_else(|| panic!("missing row {path}"))
        }

        assert_eq!(row(&model, "assets").icon, FileIcon::FolderCollapsed);
        assert_eq!(row(&model, "src").icon, FileIcon::FolderSource);
        model.expand_all();
        assert_eq!(row(&model, "assets").icon, FileIcon::FolderExpanded);

        assert_eq!(row(&model, "src/main.rs").icon, FileIcon::Rust);
        assert_eq!(row(&model, "src/main.rs").mime, "text/x-rust");
        assert_eq!(row(&model, "Cargo.toml").icon, FileIcon::Toml);
        assert_eq!(row(&model, "Dockerfile").icon, FileIcon::Docker);
        assert_eq!(row(&model, "README.md").icon, FileIcon::Markdown);
        assert_eq!(row(&model, "assets/logo.png").icon, FileIcon::Image);
        assert_eq!(row(&model, "assets/logo.png").mime, "image/png");
        assert_eq!(row(&model, "archive.tar.gz").icon, FileIcon::Archive);
        assert_eq!(row(&model, "unknown.xyz").icon, FileIcon::GenericFile);
        assert_eq!(row(&model, "unknown.xyz").mime, "application/octet-stream");
    }

    #[test]
    fn a_path_is_never_absolute_and_duplicates_are_dropped() {
        let snapshot = RepoFilesSnapshot::new(
            "favetto",
            "/code/favetto",
            vec![
                "/etc/passwd".into(),
                "src/lib.rs".into(),
                "./src/lib.rs".into(),
            ],
            false,
        );
        assert_eq!(snapshot.files, ["src/lib.rs"]);
    }
}
