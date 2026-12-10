//! The Ctrl+P quick-launch picker model.
//!
//! The picker is a global overlay: it scopes the catalog to the active repo
//! plus the global definitions, filters by the shared fuzzy search and opens
//! the Catalog launch sheet for the highlighted definition. It is deliberately
//! free of GPUI types so scope, filtering, ranking and selection are unit-tested
//! without a window (docs/design/gpui-client.md §4, "Tests").
//!
//! The picker owns its query and highlight. It never reads or writes the
//! Catalog surface's search, collapsed groups or selection, so opening it from
//! another route leaves that surface exactly as the user left it.

use std::collections::HashMap;

use favetto_wire::rpc::CatalogEntry;

use crate::catalog::{namespace_label, CatalogEntryView};
use crate::repos::catalog_visible;
use crate::search::{self, SearchField, SearchQuery};
use crate::text_input::TextInput;

/// One row in the quick-launch picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickTaskRow {
    /// The fully-qualified name passed to `tasks.start`.
    pub name: String,
    /// The visible display name (the definition's basename).
    pub label: String,
    /// A muted disambiguator shown only when another visible row shares the
    /// same display name.
    pub hint: Option<String>,
    /// `task`/`action` from the daemon, used for the row glyph.
    pub kind: String,
}

/// The quick-launch picker's session state.
#[derive(Debug, Default)]
pub struct QuickTaskPicker {
    open: bool,
    query: TextInput,
    selected: usize,
}

impl QuickTaskPicker {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Open the picker with an empty query and the first scoped task highlighted.
    pub fn open(&mut self) {
        self.open = true;
        self.query.set_value(String::new());
        self.selected = 0;
    }

    /// Close the picker and clear its transient state.
    pub fn close(&mut self) {
        self.open = false;
        self.query.set_value(String::new());
        self.selected = 0;
    }

    #[allow(dead_code)] // Read by the model's tests; the view reads the buffer.
    pub fn query(&self) -> &str {
        self.query.value()
    }

    pub fn input(&self) -> &TextInput {
        &self.query
    }

    pub fn input_mut(&mut self) -> &mut TextInput {
        &mut self.query
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The scoped, filtered rows in display order.
    ///
    /// With an empty query the rows are alphabetical by fully-qualified name
    /// (matching the Catalog's empty-filter order); with a query they are
    /// ordered by relevance and then by name. Only task names are searched —
    /// prompts, folders and metadata are documentation, not haystacks.
    pub fn rows(&self, entries: &[CatalogEntry], active_repo: Option<&str>) -> Vec<QuickTaskRow> {
        let views: Vec<CatalogEntryView> = entries
            .iter()
            .filter(|entry| catalog_visible(active_repo, entry.repo.as_deref()))
            .map(CatalogEntryView::new)
            .collect();

        let mut counts: HashMap<String, usize> = HashMap::new();
        for view in &views {
            *counts.entry(view.basename().to_string()).or_default() += 1;
        }

        let matcher = search::matcher();
        let query = SearchQuery::new(self.query.value());
        let mut scored: Vec<(i64, CatalogEntryView)> = views
            .into_iter()
            .filter_map(|view| {
                let score = if query.is_empty() {
                    0
                } else {
                    query
                        .score(
                            &matcher,
                            &[SearchField::new(view.basename(), search::weight::LABEL)],
                        )?
                        .score
                };
                Some((score, view))
            })
            .collect();

        if query.is_empty() {
            scored.sort_by(|left, right| left.1.name.cmp(&right.1.name));
        } else {
            scored.sort_by(|left, right| {
                right
                    .0
                    .cmp(&left.0)
                    .then_with(|| left.1.name.cmp(&right.1.name))
            });
        }

        scored
            .into_iter()
            .map(|(_, view)| {
                let label = view.basename().to_string();
                let hint = counts
                    .get(&label)
                    .copied()
                    .filter(|count| *count > 1)
                    .map(|_| hint_for(&view));
                QuickTaskRow {
                    name: view.name,
                    label,
                    hint,
                    kind: view.kind,
                }
            })
            .collect()
    }

    /// Clamp the highlight to `count` rows.
    pub fn clamp(&mut self, count: usize) {
        self.selected = if count == 0 {
            0
        } else {
            self.selected.min(count - 1)
        };
    }

    /// Re-clamp after an in-place edit from the shared text element.
    pub fn after_edit(&mut self, entries: &[CatalogEntry], active_repo: Option<&str>) {
        let count = self.rows(entries, active_repo).len();
        self.clamp(count);
    }

    /// Move the highlight by one row, wrapping at both ends.
    pub fn move_selection(
        &mut self,
        delta: isize,
        entries: &[CatalogEntry],
        active_repo: Option<&str>,
    ) {
        let count = self.rows(entries, active_repo).len();
        if count == 0 {
            self.selected = 0;
            return;
        }
        self.selected = (self.selected as isize + delta).rem_euclid(count as isize) as usize;
    }

    /// Highlight a row (a click), clamped to the filtered rows.
    pub fn select(&mut self, index: usize, entries: &[CatalogEntry], active_repo: Option<&str>) {
        self.selected = index;
        self.clamp(self.rows(entries, active_repo).len());
    }

    /// The highlighted row, if any.
    pub fn selected_row(
        &self,
        entries: &[CatalogEntry],
        active_repo: Option<&str>,
    ) -> Option<QuickTaskRow> {
        self.rows(entries, active_repo)
            .into_iter()
            .nth(self.selected)
    }

    /// The fully-qualified name of the highlighted definition.
    pub fn selected_name(
        &self,
        entries: &[CatalogEntry],
        active_repo: Option<&str>,
    ) -> Option<String> {
        self.selected_row(entries, active_repo).map(|row| row.name)
    }
}

/// `repo:<name> / folder` or `Global`, shown muted only to disambiguate.
fn hint_for(view: &CatalogEntryView) -> String {
    let namespace = namespace_label(&view.namespace);
    if view.folder.is_empty() {
        namespace
    } else {
        format!("{namespace} / {}", view.folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favetto_wire::task_var::TaskVar;

    fn entry(name: &str, repo: Option<&str>) -> CatalogEntry {
        CatalogEntry {
            name: name.to_string(),
            agent: Some("opencode".to_string()),
            provider: None,
            model: None,
            cwd: None,
            schedule: None,
            kind: "agent".to_string(),
            needs: None,
            mcp: None,
            vars: Vec::<TaskVar>::new(),
            prompt: String::new(),
            repo: repo.map(str::to_string),
        }
    }

    fn picker(query: &str) -> QuickTaskPicker {
        let mut picker = QuickTaskPicker::default();
        picker.open();
        picker.input_mut().set_value(query.to_string());
        picker
    }

    fn catalog() -> Vec<CatalogEntry> {
        vec![
            entry("repo:favetto/triage", Some("favetto")),
            entry("repo:favetto/gpui/release", Some("favetto")),
            entry("repo:web/deploy", Some("web")),
            entry("global/hello", None),
        ]
    }

    #[test]
    fn scope_is_the_active_repo_plus_globals_and_never_another_repo() {
        let entries = catalog();
        let picker = picker("");
        let names: Vec<_> = picker
            .rows(&entries, Some("favetto"))
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(
            names,
            vec![
                "global/hello",
                "repo:favetto/gpui/release",
                "repo:favetto/triage"
            ]
        );

        // With no active repo the picker follows the Catalog visibility rule.
        let names: Vec<_> = picker
            .rows(&entries, None)
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(names.len(), 4);
    }

    #[test]
    fn filtering_is_case_insensitive_fuzzy_and_multi_term() {
        let entries = vec![
            entry("repo:favetto/triage", Some("favetto")),
            entry("repo:favetto/release-notes", Some("favetto")),
            entry("repo:favetto/gpui/release", Some("favetto")),
        ];
        let release = picker("RELES");
        assert_eq!(
            release
                .rows(&entries, Some("favetto"))
                .first()
                .map(|row| row.name.as_str()),
            Some("repo:favetto/gpui/release")
        );

        // Every whitespace-separated term is required and must land on the
        // same task name.
        assert!(!picker("release notes")
            .rows(&entries, Some("favetto"))
            .is_empty());
        assert!(picker("triage notes")
            .rows(&entries, Some("favetto"))
            .is_empty());

        // The prompt and metadata are not searched: only the display name is.
        assert_eq!(picker("").rows(&entries, Some("favetto")).len(), 3);
    }

    #[test]
    fn prompts_and_metadata_are_not_searchable() {
        let mut entries = catalog();
        entries[0].prompt = "sort the inbox".to_string();
        entries[0].agent = Some("claude".to_string());
        for query in ["inbox", "claude", "agent"] {
            assert!(
                picker(query).rows(&entries, Some("favetto")).is_empty(),
                "{query} is not a task name"
            );
        }
    }

    #[test]
    fn rows_disambiguate_duplicate_names() {
        let entries = vec![
            entry("repo:favetto/release", Some("favetto")),
            entry("repo:web/release", Some("web")),
            entry("global/hello", None),
        ];
        // Both repos are visible only without an active repo.
        let rows = picker("").rows(&entries, None);
        let releases: Vec<_> = rows.iter().filter(|row| row.label == "release").collect();
        assert_eq!(releases.len(), 2);
        assert!(releases.iter().all(|row| row
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("repo:"))));

        let hello = rows.iter().find(|row| row.label == "hello").unwrap();
        assert_eq!(hello.hint, None, "a unique name needs no hint");
    }

    #[test]
    fn the_highlight_clamps_after_filter_edits_and_empty_results_clear_it() {
        let entries = catalog();
        let mut picker = picker("");
        picker.select(2, &entries, Some("favetto"));
        assert_eq!(picker.selected(), 2);

        picker.input_mut().set_value("triage".to_string());
        picker.after_edit(&entries, Some("favetto"));
        assert_eq!(picker.selected(), 0);
        assert_eq!(
            picker.selected_name(&entries, Some("favetto")).as_deref(),
            Some("repo:favetto/triage")
        );

        picker.input_mut().set_value("zzzz".to_string());
        picker.after_edit(&entries, Some("favetto"));
        assert_eq!(picker.selected(), 0);
        assert_eq!(picker.selected_name(&entries, Some("favetto")), None);
    }

    #[test]
    fn selection_wraps_and_reopening_starts_fresh() {
        let entries = catalog();
        let mut picker = picker("");
        picker.move_selection(-1, &entries, Some("favetto"));
        assert_eq!(picker.selected(), 2, "wraps to the last row");
        picker.move_selection(1, &entries, Some("favetto"));
        assert_eq!(picker.selected(), 0);

        picker.input_mut().set_value("release".to_string());
        picker.select(0, &entries, Some("favetto"));
        picker.open();
        assert_eq!(picker.query(), "");
        assert_eq!(picker.selected(), 0);
        picker.close();
        assert!(!picker.is_open());
        assert_eq!(picker.query(), "");
    }
}
