//! The Changes diff review surface.
//!
//! The pure model (target grouping/filtering, defaults, stale replies, file
//! selection and hunk rows) lives in [`crate::diff`]; this file only paints it.
//! The surface is read-only: the only actions are Refresh, Swap, Copy path,
//! Copy patch and the target/file selection controls required to review.
//!
//! The diff body is the shared [`DocumentView`](crate::views::document), so the
//! monospace text, line-number gutter, horizontal scrolling and copy behaviour
//! are identical to a future read-only file preview.

use favetto_wire::rpc::{DiffFileSummary, DiffStatus, DiffTarget, DiffTargetKind};
use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, Context, Div, Entity, FocusHandle, Hsla,
    IntoElement, Render, ScrollHandle, ScrollStrategy, Stateful, UniformListScrollHandle, Window,
};

use crate::components;
use crate::diff::{
    status_glyph, status_tone, status_word, DiffFileBody, DiffGroup, DiffSide, DiffState, DiffTone,
};
use crate::layout::{container_query, LayoutMode};
use crate::routes::Route;
use crate::state::ClientState;
use crate::text_element::state_text_element;
use crate::text_input::TextTarget;
use crate::theme::Theme;
use crate::views::document::DocumentView;
use crate::views::split_diff::SplitDiffView;

/// The file list's fixed row height.
const FILE_ROW_HEIGHT: f32 = 34.0;

/// The wide layout's file pane width.
const FILE_PANE_WIDTH: f32 = 320.0;

/// The narrow layout's file list height.
const NARROW_FILE_LIST_HEIGHT: f32 = 176.0;

/// Rows scrolled by PageUp/PageDown in the diff body.
const PAGE_ROWS: f32 = 10.0;

/// One target side, flattened for painting.
#[derive(Clone, Debug)]
struct TargetView {
    label: String,
    short_commit: String,
    dirty: bool,
    unavailable: bool,
    kind: DiffTargetKind,
    branch: Option<String>,
}

impl TargetView {
    fn of(target: &DiffTarget) -> Self {
        Self {
            label: target.label.clone(),
            short_commit: target.short_commit.clone(),
            dirty: target.dirty,
            unavailable: target.unavailable,
            kind: target.kind,
            branch: target.branch.clone(),
        }
    }

    fn meta(&self) -> String {
        let mut parts = Vec::new();
        if !self.short_commit.is_empty() {
            parts.push(self.short_commit.clone());
        }
        if self.dirty {
            parts.push("dirty".to_string());
        }
        if self.kind == DiffTargetKind::Worktree {
            if let Some(branch) = &self.branch {
                parts.push(branch.clone());
            }
        }
        parts.join(" · ")
    }

    fn kind_label(&self) -> &'static str {
        match self.kind {
            DiffTargetKind::Worktree => "worktree",
            DiffTargetKind::Branch => "branch",
            DiffTargetKind::RemoteBranch => "remote",
            DiffTargetKind::Tag => "tag",
        }
    }
}

/// The file-row data the virtualized list needs.
#[derive(Clone, Debug)]
struct FileRow {
    path: String,
    old_path: Option<String>,
    status: DiffStatus,
    additions: u64,
    deletions: u64,
    binary: bool,
    truncated: bool,
}

impl FileRow {
    fn of(file: &DiffFileSummary) -> Self {
        Self {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            status: file.status,
            additions: file.additions,
            deletions: file.deletions,
            binary: file.binary,
            truncated: file.truncated,
        }
    }

    fn path_label(&self) -> String {
        match &self.old_path {
            Some(old) if old != &self.path => format!("{old} → {}", self.path),
            _ => self.path.clone(),
        }
    }
}

/// Whether the Changes body paints the split or unified diff layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DiffLayout {
    /// Side-by-side base/compare columns (the default).
    #[default]
    Split,
    /// The shared single-column unified document.
    Unified,
}

/// The Changes surface.
pub struct DiffView {
    state: Entity<ClientState>,
    document: Entity<DocumentView>,
    split_view: Entity<SplitDiffView>,
    layout: DiffLayout,
    file_scroll: UniformListScrollHandle,
    target_scroll: ScrollHandle,
    refresh_focus: FocusHandle,
    base_focus: FocusHandle,
    compare_focus: FocusHandle,
    swap_focus: FocusHandle,
    choose_repo_focus: FocusHandle,
    retry_focus: FocusHandle,
    copy_path_focus: FocusHandle,
    copy_patch_focus: FocusHandle,
    layout_focus: FocusHandle,
    synced_generation: Option<u64>,
    scrolled_path: Option<String>,
}

impl DiffView {
    /// Create the view and keep the shared document entity in sync with the
    /// model's accepted file replies.
    pub fn new(state: Entity<ClientState>, cx: &mut Context<Self>) -> Self {
        let document = cx.new(|cx| DocumentView::new(state.clone(), cx));
        let split_view = cx.new(|cx| SplitDiffView::new(state.clone(), cx));
        cx.observe(&state, |this, _state, cx| {
            this.sync_document(cx);
            cx.notify();
        })
        .detach();
        let mut view = Self {
            state,
            document,
            split_view,
            layout: DiffLayout::default(),
            file_scroll: UniformListScrollHandle::new(),
            target_scroll: ScrollHandle::new(),
            refresh_focus: cx.focus_handle().tab_index(21).tab_stop(true),
            base_focus: cx.focus_handle().tab_index(22).tab_stop(true),
            compare_focus: cx.focus_handle().tab_index(23).tab_stop(true),
            swap_focus: cx.focus_handle().tab_index(24).tab_stop(true),
            choose_repo_focus: cx.focus_handle().tab_index(26).tab_stop(true),
            retry_focus: cx.focus_handle().tab_index(27).tab_stop(true),
            copy_path_focus: cx.focus_handle().tab_index(28).tab_stop(true),
            copy_patch_focus: cx.focus_handle().tab_index(29).tab_stop(true),
            layout_focus: cx.focus_handle().tab_index(30).tab_stop(true),
            synced_generation: None,
            scrolled_path: None,
        };
        view.sync_document(cx);
        view
    }

    /// The shared document entity (the view tests assert its numbered rows).
    #[cfg(test)]
    pub fn document_view(&self) -> &Entity<DocumentView> {
        &self.document
    }

    /// The side-by-side split entity painted by default.
    #[cfg(test)]
    pub fn split_diff_view(&self) -> &Entity<SplitDiffView> {
        &self.split_view
    }

    /// Scroll the active diff body by a pixel delta.
    pub fn scroll_body(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) -> bool {
        match self.layout {
            DiffLayout::Split => self.split_view.update(cx, |view, cx| {
                let moved = view.scroll_by(dx, dy);
                if moved {
                    cx.notify();
                }
                moved
            }),
            DiffLayout::Unified => self.document.update(cx, |document, cx| {
                let moved = document.scroll_by(dx, dy);
                if moved {
                    cx.notify();
                }
                moved
            }),
        }
    }

    /// Scroll one page of rows.
    pub fn scroll_page(&mut self, pages: f32, cx: &mut Context<Self>) -> bool {
        let line_height = self.document.read(cx).line_height();
        self.scroll_body(0.0, pages * PAGE_ROWS * line_height, cx)
    }

    fn sync_document(&mut self, cx: &mut Context<Self>) {
        let (generation, document, split) = {
            let diff = self.state.read(cx).diff();
            (
                diff.file_generation(),
                diff.file_document(),
                diff.file_split_diff(),
            )
        };
        if self.synced_generation == Some(generation) {
            return;
        }
        self.synced_generation = Some(generation);
        self.document.update(cx, |view, cx| {
            match document {
                Some(document) => view.set_document(document),
                None => view.set_empty(),
            }
            cx.notify();
        });
        self.split_view.update(cx, |view, cx| {
            match split {
                Some(diff) => view.set_diff(diff),
                None => view.set_empty(),
            }
            cx.notify();
        });
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.refresh_diff();
            cx.notify();
        });
    }

    fn header(&self, theme: &Theme, snapshot: &DiffSnapshot, cx: &mut Context<Self>) -> Div {
        let refresh = components::with_focus(
            div()
                .id("diff-refresh")
                .h(px(32.0))
                .px(px(theme.spacing.s3))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.refresh_focus)
                .hover(|style| style.bg(theme.colors.surface))
                .child("Refresh")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.refresh(cx);
                })),
            theme,
        );

        let repo = snapshot.repo.as_deref().unwrap_or("repository");
        let mut summary = div()
            .flex()
            .items_center()
            .gap(px(theme.spacing.s2))
            .child(
                div()
                    .text_size(px(theme.font.lg))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.colors.text)
                    .child(repo.to_string()),
            )
            .child(hint(theme, &snapshot.kind_summary()));

        if let Some(counts) = &snapshot.counts {
            summary = summary.child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(counts.clone()),
            );
        }
        if snapshot.summary_truncated {
            summary = summary.child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.warning)
                    .child("file list truncated"),
            );
        }
        if snapshot.targets_refreshing || snapshot.summary_refreshing {
            summary = summary.child(hint(theme, "refreshing…"));
        }

        let header_band = components::header_band(theme)
            .justify_between()
            .debug_selector(|| "diff-header".to_string())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .min_w_0()
                    .child(summary)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme.spacing.s2))
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(self.endpoint_summary(theme, snapshot.base.as_ref(), "base"))
                            .child("→")
                            .child(self.endpoint_summary(
                                theme,
                                snapshot.compare.as_ref(),
                                "compare",
                            )),
                    ),
            )
            .child(refresh);

        div().flex().flex_col().child(header_band).child(
            components::subheader_band(theme)
                .debug_selector(|| "diff-controls".to_string())
                .child(self.selectors(theme, snapshot, cx)),
        )
    }

    fn selectors(&self, theme: &Theme, snapshot: &DiffSnapshot, cx: &mut Context<Self>) -> Div {
        let base = self.selector(
            "diff-base-selector",
            DiffSide::Base,
            snapshot.base.as_ref(),
            &self.base_focus,
            theme,
            cx,
        );
        let compare = self.selector(
            "diff-compare-selector",
            DiffSide::Compare,
            snapshot.compare.as_ref(),
            &self.compare_focus,
            theme,
            cx,
        );
        let swap = components::with_focus(
            div()
                .id("diff-swap")
                .h(px(32.0))
                .px(px(theme.spacing.s2))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.swap_focus)
                .hover(|style| style.bg(theme.colors.surface))
                .child("⇄")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.swap_diff_targets();
                        cx.notify();
                    });
                })),
            theme,
        );

        div()
            .flex()
            .items_center()
            .gap(px(theme.spacing.s2))
            .child(base)
            .child(div().text_color(theme.colors.muted).child("→"))
            .child(compare)
            .child(swap)
    }

    fn selector(
        &self,
        id: &'static str,
        side: DiffSide,
        target: Option<&TargetView>,
        focus: &FocusHandle,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (label, meta, unavailable) = match target {
            Some(target) => (target.label.clone(), target.meta(), target.unavailable),
            None => ("Select a target…".to_string(), String::new(), false),
        };
        components::with_focus(
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .flex_1()
                .min_w_0()
                .h(px(38.0))
                .px(px(theme.spacing.s3))
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.surface)
                .cursor_pointer()
                .track_focus(focus)
                .child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child(side.label()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme.font.sm))
                        .text_color(if unavailable {
                            theme.colors.danger
                        } else {
                            theme.colors.text
                        })
                        .child(label),
                )
                .child(hint(theme, &meta))
                .child(div().text_color(theme.colors.muted).child("▾"))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.open_diff_picker(side);
                        cx.notify();
                    });
                })),
            theme,
        )
    }

    fn endpoint_summary(
        &self,
        theme: &Theme,
        target: Option<&TargetView>,
        role: &'static str,
    ) -> Div {
        let Some(target) = target else {
            return hint(theme, role);
        };
        div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(div().text_color(theme.colors.muted).child(role))
            .child(
                div()
                    .text_color(theme.colors.text)
                    .child(target.short_commit.clone()),
            )
            .when(target.dirty, |row| {
                row.child(div().text_color(theme.colors.warning).child("●"))
                    .child(div().text_color(theme.colors.warning).child("dirty"))
            })
            .child(
                div()
                    .text_color(theme.colors.muted)
                    .child(format!("({})", target.kind_label())),
            )
    }

    fn body(
        &self,
        theme: &Theme,
        snapshot: &DiffSnapshot,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if snapshot.targets_available == Some(false) {
            return self.unavailable_state(theme, snapshot, cx);
        }
        if snapshot.targets_error.is_some() && snapshot.targets_available.is_none() {
            return self.targets_error_state(theme, snapshot, cx);
        }
        if snapshot.targets_available.is_none() {
            return self.loading_state(theme, "Reading the repository's refs and worktrees…");
        }
        if snapshot.base.is_none() || snapshot.compare.is_none() {
            return components::empty_state(
                theme,
                Route::Changes.icon(),
                "CHANGES",
                "Choose two targets",
                "Pick a base and a compare endpoint above. Worktrees include uncommitted and untracked, non-ignored files; refs compare their committed trees.",
                "Select a base and a compare",
            )
            .into_any_element();
        }

        if snapshot.counts.is_none() {
            if let Some(error) = &snapshot.summary_error {
                return self.summary_error_state(theme, error, cx);
            }
            return self.loading_state(theme, "Comparing the selected targets…");
        }

        if snapshot.summary_available == Some(false) {
            return self.summary_unavailable_state(theme, snapshot, cx);
        }

        if snapshot.files.is_empty() {
            return self.no_changes_state(theme, snapshot, cx);
        }

        let file_pane = self.file_pane(theme, snapshot, cx);
        let body = self.diff_body(theme, snapshot, cx);
        let content = if narrow {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(NARROW_FILE_LIST_HEIGHT))
                        .flex_shrink_0()
                        .child(file_pane),
                )
                .child(components::separator(theme))
                .child(body)
        } else {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(
                    div()
                        .w(px(FILE_PANE_WIDTH))
                        .flex_shrink_0()
                        .border_r_1()
                        .border_color(theme.colors.border)
                        .child(file_pane),
                )
                .child(body)
        };

        // A failed refresh keeps the last good snapshot visible (Doherty), but
        // names the failure above it so the user never mistakes it for fresh.
        if let Some(error) = snapshot
            .summary_error
            .as_deref()
            .or(snapshot.targets_error.as_deref())
        {
            let message = error.to_string();
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(error_banner(
                    theme,
                    &message,
                    cx,
                    &self.retry_focus,
                    |this, cx| this.refresh(cx),
                ))
                .child(content)
                .into_any_element();
        }
        content.into_any_element()
    }

    fn file_pane(&self, theme: &Theme, snapshot: &DiffSnapshot, cx: &mut Context<Self>) -> Div {
        let filter = components::panel_subheader_band(theme)
            .gap(px(theme.spacing.s2))
            .debug_selector(|| "diff-file-filter".to_string())
            .child(
                div()
                    .text_color(if snapshot.filter_active {
                        theme.colors.accent
                    } else {
                        theme.colors.muted
                    })
                    .child("⌕"),
            )
            .child(
                div().flex_1().min_w_0().text_size(px(theme.font.sm)).child(
                    state_text_element(&self.state, TextTarget::DiffFileFilter, theme, cx)
                        .placeholder("Filter files…"),
                ),
            )
            .child(components::keycap(theme, "f"));

        let rows = snapshot.files.clone();
        let selected = snapshot.selected_path.clone();
        let view = cx.entity();
        let list_theme = *theme;
        let list = uniform_list("diff-file-list", rows.len(), move |range, _window, _cx| {
            range
                .filter_map(|index| {
                    let row = rows.get(index)?;
                    let selected = selected.as_deref() == Some(row.path.as_str());
                    let view = view.clone();
                    let path = row.path.clone();
                    Some(
                        div()
                            .id(("diff-file", index))
                            .h(px(FILE_ROW_HEIGHT))
                            .px(px(list_theme.spacing.s2))
                            .flex()
                            .items_center()
                            .gap(px(list_theme.spacing.s2))
                            .rounded(px(list_theme.radii.r4))
                            .when(selected, |row| row.bg(list_theme.colors.surface))
                            .cursor_pointer()
                            .debug_selector(move || format!("diff-file-{index}"))
                            .child(file_status(&list_theme, row))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(list_theme.font.sm))
                                    .text_color(if selected {
                                        list_theme.colors.text
                                    } else {
                                        list_theme.colors.muted
                                    })
                                    .child(row.path_label()),
                            )
                            .child(file_counts(&list_theme, row))
                            .on_click(move |_event, _window, cx| {
                                view.update(cx, |this, cx| {
                                    this.state.update(cx, |state, cx| {
                                        state.select_diff_file(path.clone());
                                        cx.notify();
                                    });
                                    cx.notify();
                                });
                            })
                            .into_any_element(),
                    )
                })
                .collect()
        })
        .track_scroll(self.file_scroll.clone())
        .flex_1()
        .min_h_0();

        div().size_full().flex().flex_col().child(filter).child(
            div()
                .flex_1()
                .min_h_0()
                .debug_selector(|| "diff-file-list".to_string())
                .child(list),
        )
    }

    fn diff_body(
        &self,
        theme: &Theme,
        snapshot: &DiffSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(body) = &snapshot.file_body else {
            if let Some(error) = &snapshot.file_error {
                return self.file_error_state(theme, error, cx);
            }
            if snapshot.file_refreshing {
                return self.loading_state(theme, "Loading the selected file…");
            }
            return components::empty_state(
                theme,
                "▤",
                "DIFF",
                "Select a file",
                "Choose a file on the left to load its hunks. The previous file stays visible while the next one loads.",
                "Read-only · select and copy",
            )
            .into_any_element();
        };

        let (message, tone) = match body {
            DiffFileBody::Hunks => {
                let mut wrapper = div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .debug_selector(|| "diff-document".to_string())
                    .child(self.file_header(theme, snapshot, cx));
                if snapshot.file_refreshing {
                    wrapper = wrapper.child(hint(theme, "Loading the selected file…"));
                }
                if let Some(error) = &snapshot.file_error {
                    wrapper = wrapper.child(error_banner(
                        theme,
                        error,
                        cx,
                        &self.retry_focus,
                        |this, cx| {
                            this.state.update(cx, |state, cx| {
                                if let Some(path) = state.diff().selected_path().map(str::to_string)
                                {
                                    state.select_diff_file(path);
                                }
                                cx.notify();
                            });
                        },
                    ));
                }
                let document = match self.layout {
                    DiffLayout::Split => self.split_view.clone().into_any_element(),
                    DiffLayout::Unified => self.document.clone().into_any_element(),
                };
                return wrapper.child(document).into_any_element();
            }
            DiffFileBody::Binary => (
                "Binary file — git reports no text hunks for this change.",
                DiffTone::Muted,
            ),
            DiffFileBody::NoTextChanges => (
                "No text changes — this file changed only in mode or metadata.",
                DiffTone::Muted,
            ),
            DiffFileBody::Unavailable { reason } => (reason.as_str(), DiffTone::Removed),
            DiffFileBody::Stale { reason } => (reason.as_str(), DiffTone::Warning),
        };

        self.file_explicit_state(theme, snapshot, body, message, tone, cx)
    }

    fn file_header(&self, theme: &Theme, snapshot: &DiffSnapshot, cx: &mut Context<Self>) -> Div {
        let Some(file) = &snapshot.selected else {
            return div();
        };
        let copy_path = components::with_focus(
            div()
                .id("diff-copy-path")
                .h(px(28.0))
                .px(px(theme.spacing.s2))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.copy_path_focus)
                .child("Copy path")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.copy_diff_path(cx);
                        cx.notify();
                    });
                })),
            theme,
        );
        let can_copy_patch = snapshot.file_body == Some(DiffFileBody::Hunks);
        let copy_patch = components::with_focus(
            div()
                .id("diff-copy-patch")
                .h(px(28.0))
                .px(px(theme.spacing.s2))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.xs))
                .text_color(if can_copy_patch {
                    theme.colors.text
                } else {
                    theme.colors.muted
                })
                .cursor_pointer()
                .track_focus(&self.copy_patch_focus)
                .child("Copy patch")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.copy_diff_patch(cx);
                        cx.notify();
                    });
                })),
            theme,
        );

        let mut header = components::panel_subheader_band(theme)
            .gap(px(theme.spacing.s2))
            .debug_selector(|| "diff-file-header".to_string())
            .child(file_status(theme, file))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.text)
                    .child(file.path_label()),
            )
            .child(file_counts(theme, file));
        if let Some(body) = &snapshot.file_body {
            if matches!(body, DiffFileBody::Stale { .. }) {
                header = header.child(hint(theme, "diff changed"));
            }
        }
        let layout_label = match self.layout {
            DiffLayout::Split => "Unified",
            DiffLayout::Unified => "Split",
        };
        let layout_toggle = components::with_focus(
            div()
                .id("diff-layout-toggle")
                .debug_selector(|| "diff-layout-toggle".to_string())
                .h(px(28.0))
                .px(px(theme.spacing.s2))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.layout_focus)
                .child(layout_label)
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.layout = match this.layout {
                        DiffLayout::Split => DiffLayout::Unified,
                        DiffLayout::Unified => DiffLayout::Split,
                    };
                    cx.notify();
                })),
            theme,
        );
        header
            .child(layout_toggle)
            .child(copy_path)
            .child(copy_patch)
    }

    fn file_explicit_state(
        &self,
        theme: &Theme,
        snapshot: &DiffSnapshot,
        body: &DiffFileBody,
        message: &str,
        tone: DiffTone,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (selector, title, eyebrow) = match body {
            DiffFileBody::Binary => ("diff-binary", "Binary file", "BINARY"),
            DiffFileBody::NoTextChanges => ("diff-no-text", "No text changes", "DIFF"),
            DiffFileBody::Unavailable { .. } => {
                ("diff-unavailable-file", "File unavailable", "DIFF")
            }
            DiffFileBody::Stale { .. } => ("diff-stale", "The diff changed", "REFRESH"),
            DiffFileBody::Hunks => ("diff-document", "Diff", "DIFF"),
        };
        let retry = components::with_focus(
            div()
                .id("diff-refresh-stale")
                .h(px(36.0))
                .px(px(theme.spacing.s3))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.retry_focus)
                .child(if matches!(body, DiffFileBody::Stale { .. }) {
                    "Refresh"
                } else {
                    "Retry"
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.refresh(cx);
                })),
            theme,
        );
        let icon = match tone {
            DiffTone::Added => "＋",
            DiffTone::Removed => "−",
            DiffTone::Changed => "±",
            DiffTone::Warning => "!",
            DiffTone::Muted => "▤",
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .debug_selector(move || selector.to_string())
            .child(self.file_header(theme, snapshot, cx))
            .child(
                components::empty_state(
                    theme,
                    icon,
                    eyebrow,
                    title,
                    message,
                    "Read-only · refresh or pick another file",
                )
                .child(retry),
            )
            .into_any_element()
    }

    fn no_changes_state(
        &self,
        theme: &Theme,
        snapshot: &DiffSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _ = cx;
        components::empty_state(
            theme,
            "±",
            "CHANGES",
            "No changes",
            "Both endpoints resolve to the same tree. Pick another ref or worktree, or edit a worktree file and Refresh.",
            &format!(
                "base {} · compare {}",
                snapshot
                    .base
                    .as_ref()
                    .map(|target| target.short_commit.as_str())
                    .unwrap_or("—"),
                snapshot
                    .compare
                    .as_ref()
                    .map(|target| target.short_commit.as_str())
                    .unwrap_or("—"),
            ),
        )
        .debug_selector(|| "diff-no-changes".to_string())
        .into_any_element()
    }

    fn loading_state(&self, theme: &Theme, message: &str) -> AnyElement {
        components::animated_empty_state(
            theme,
            "◐",
            true,
            "CHANGES",
            "Loading…",
            message,
            "Read-only diff review",
        )
        .debug_selector(|| "diff-loading".to_string())
        .into_any_element()
    }

    fn no_repo_state(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let choose = components::with_focus(
            div()
                .id("diff-choose-repo")
                .h(px(40.0))
                .px(px(theme.spacing.s4))
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .rounded(px(theme.radii.r8))
                .bg(Hsla::from(theme.colors.accent).opacity(0.18))
                .text_size(px(theme.font.sm))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.colors.accent)
                .cursor_pointer()
                .track_focus(&self.choose_repo_focus)
                .child("Choose a repository")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.open_repo_picker();
                        cx.notify();
                    });
                })),
            theme,
        );
        components::empty_state(
            theme,
            Route::Changes.icon(),
            "CHANGES",
            "Choose a repository",
            "Changes is repo-scoped. Activate a registered repository to review its local refs, branches and worktrees without fetching.",
            "Open the repository picker",
        )
        .child(choose)
        .debug_selector(|| "diff-no-repo".to_string())
        .into_any_element()
    }

    fn unavailable_state(
        &self,
        theme: &Theme,
        snapshot: &DiffSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let retry = components::with_focus(
            div()
                .id("diff-unavailable-retry")
                .h(px(36.0))
                .px(px(theme.spacing.s3))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.retry_focus)
                .child("Retry")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.refresh(cx);
                })),
            theme,
        );
        components::empty_state(
            theme,
            Route::Changes.icon(),
            "CHANGES",
            "This repository is not a readable git checkout",
            snapshot
                .targets_reason
                .as_deref()
                .unwrap_or("The daemon could not read this repository's git metadata."),
            "Missing, bare and non-git paths are expected states, not errors",
        )
        .child(retry)
        .debug_selector(|| "diff-unavailable".to_string())
        .into_any_element()
    }

    fn targets_error_state(
        &self,
        theme: &Theme,
        snapshot: &DiffSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let message = snapshot.targets_error.clone().unwrap_or_default();
        let copy = components::copy_button(
            theme,
            "diff-targets-error-copy",
            "Copy error",
            &self.copy_path_focus,
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.state
                .update(cx, |state, cx| state.copy_text(message.clone(), cx));
        }));
        let retry = components::with_focus(
            div()
                .id("diff-targets-retry")
                .h(px(36.0))
                .px(px(theme.spacing.s3))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.retry_focus)
                .child("Retry")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.refresh(cx);
                })),
            theme,
        );
        components::empty_state(
            theme,
            "!",
            "CHANGES",
            "The diff targets could not be loaded",
            snapshot.targets_error.as_deref().unwrap_or_default(),
            "Retry, or check the daemon connection",
        )
        .child(copy)
        .child(retry)
        .debug_selector(|| "diff-targets-error".to_string())
        .into_any_element()
    }

    fn summary_error_state(
        &self,
        theme: &Theme,
        message: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let message_owned = message.to_string();
        let copy = components::copy_button(
            theme,
            "diff-summary-error-copy",
            "Copy error",
            &self.copy_path_focus,
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.state
                .update(cx, |state, cx| state.copy_text(message_owned.clone(), cx));
        }));
        let retry = components::with_focus(
            div()
                .id("diff-summary-retry")
                .h(px(36.0))
                .px(px(theme.spacing.s3))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.retry_focus)
                .child("Retry")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.refresh(cx);
                })),
            theme,
        );
        components::empty_state(
            theme,
            "!",
            "CHANGES",
            "The comparison could not be loaded",
            message,
            "Retry, or choose another pair of targets",
        )
        .child(copy)
        .child(retry)
        .debug_selector(|| "diff-summary-error".to_string())
        .into_any_element()
    }

    fn summary_unavailable_state(
        &self,
        theme: &Theme,
        snapshot: &DiffSnapshot,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let retry = components::with_focus(
            div()
                .id("diff-summary-unavailable-retry")
                .h(px(36.0))
                .px(px(theme.spacing.s3))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.retry_focus)
                .child("Retry")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.refresh(cx);
                })),
            theme,
        );
        components::empty_state(
            theme,
            Route::Changes.icon(),
            "CHANGES",
            "The comparison is unavailable",
            snapshot
                .summary_reason
                .as_deref()
                .unwrap_or("One of the selected targets is no longer available."),
            "Refresh the target list and choose another pair",
        )
        .child(retry)
        .debug_selector(|| "diff-summary-unavailable".to_string())
        .into_any_element()
    }

    fn file_error_state(&self, theme: &Theme, message: &str, cx: &mut Context<Self>) -> AnyElement {
        let message_owned = message.to_string();
        let copy = components::copy_button(
            theme,
            "diff-file-error-copy",
            "Copy error",
            &self.copy_path_focus,
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.state
                .update(cx, |state, cx| state.copy_text(message_owned.clone(), cx));
        }));
        let retry = components::with_focus(
            div()
                .id("diff-file-retry")
                .h(px(36.0))
                .px(px(theme.spacing.s3))
                .flex()
                .items_center()
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.retry_focus)
                .child("Retry")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        if let Some(path) = state.diff().selected_path().map(str::to_string) {
                            state.select_diff_file(path);
                        }
                        cx.notify();
                    });
                })),
            theme,
        );
        components::empty_state(
            theme,
            "!",
            "DIFF",
            "The file could not be loaded",
            message,
            "Retry, or choose another file",
        )
        .child(copy)
        .child(retry)
        .debug_selector(|| "diff-file-error".to_string())
        .into_any_element()
    }

    fn picker(&self, theme: &Theme, snapshot: &DiffSnapshot, cx: &mut Context<Self>) -> Div {
        let side = snapshot.picker_side.unwrap_or(DiffSide::Base);
        let mut rows = div()
            .id("diff-target-rows")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.target_scroll)
            .flex()
            .flex_col()
            .gap(px(2.0))
            .p(px(theme.spacing.s2));
        let mut index = 0;
        for (group, targets) in &snapshot.picker_groups {
            rows = rows.child(
                div()
                    .px(px(theme.spacing.s2))
                    .pt(px(theme.spacing.s2))
                    .text_size(px(theme.font.xs))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.colors.muted)
                    .child(group.title()),
            );
            for target in targets {
                let row_index = index;
                index += 1;
                let selected = row_index == snapshot.picker_selected;
                let id = target.id.clone();
                let mut row = div()
                    .id(("diff-target", row_index))
                    .h(px(38.0))
                    .px(px(theme.spacing.s2))
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .rounded(px(theme.radii.r4))
                    .debug_selector(move || format!("diff-target-{row_index}"))
                    .when(selected, |row| row.bg(theme.colors.surface))
                    .child(
                        div()
                            .w(px(20.0))
                            .flex_shrink_0()
                            .text_color(if target.unavailable {
                                theme.colors.danger
                            } else {
                                theme.colors.muted
                            })
                            .child(match target.kind {
                                DiffTargetKind::Worktree => "⌂",
                                DiffTargetKind::Branch => "⑂",
                                DiffTargetKind::RemoteBranch => "☁",
                                DiffTargetKind::Tag => "▸",
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(theme.font.sm))
                                    .text_color(if target.unavailable {
                                        theme.colors.muted
                                    } else {
                                        theme.colors.text
                                    })
                                    .child(target.label.clone()),
                            )
                            .child(hint(
                                theme,
                                &match (&target.reason, target.dirty) {
                                    (Some(reason), _) => reason.clone(),
                                    (None, true) => {
                                        let mut meta = target.short_commit.clone();
                                        if !meta.is_empty() {
                                            meta.push_str(" · ");
                                        }
                                        meta.push_str("dirty");
                                        meta
                                    }
                                    _ => target
                                        .path
                                        .clone()
                                        .unwrap_or_else(|| target.short_commit.clone()),
                                },
                            )),
                    )
                    .child(hint(theme, &target.short_commit));
                if !target.unavailable {
                    row = row.cursor_pointer().on_click(cx.listener(
                        move |this, _event, _window, cx| {
                            this.state.update(cx, |state, cx| {
                                state.select_diff_target(side, id.clone());
                                cx.notify();
                            });
                        },
                    ));
                }
                rows = rows.child(row);
            }
        }
        if snapshot.picker_groups.is_empty() {
            rows = rows.child(
                div()
                    .p(px(theme.spacing.s4))
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.muted)
                    .child("No target matches the filter."),
            );
        }

        let panel = div()
            .w(px(620.0))
            .max_h(px(560.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(theme.radii.r12))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .shadow_lg()
            .debug_selector(|| "diff-target-picker".to_string())
            .child(
                components::overlay_header(theme)
                    .child(
                        div()
                            .text_size(px(theme.font.lg))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.colors.text)
                            .child(side.picker_title()),
                    )
                    .child(hint(
                        theme,
                        "Worktrees include staged, unstaged and untracked non-ignored files.",
                    )),
            )
            .child(
                components::panel_subheader_band(theme)
                    .gap(px(theme.spacing.s2))
                    .child(div().text_color(theme.colors.muted).child("⌕"))
                    .child(
                        div().flex_1().min_w_0().text_size(px(theme.font.sm)).child(
                            state_text_element(
                                &self.state,
                                TextTarget::DiffTargetFilter,
                                theme,
                                cx,
                            )
                            .placeholder("Filter targets…"),
                        ),
                    ),
            )
            .child(rows)
            .child(
                components::overlay_footer(theme)
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme.spacing.s1))
                            .child(components::keycap(theme, "↑↓"))
                            .child(hint(theme, "choose"))
                            .child(components::keycap(theme, "↵"))
                            .child(hint(theme, "apply"))
                            .child(components::keycap(theme, "esc"))
                            .child(hint(theme, "close")),
                    )
                    .child(
                        div()
                            .id("diff-target-close")
                            .h(px(32.0))
                            .px(px(theme.spacing.s3))
                            .flex()
                            .items_center()
                            .rounded(px(theme.radii.r4))
                            .border_1()
                            .border_color(theme.colors.border)
                            .text_size(px(theme.font.sm))
                            .text_color(theme.colors.text)
                            .cursor_pointer()
                            .child("Close")
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.update(cx, |state, cx| {
                                    state.close_diff_picker();
                                    cx.notify();
                                });
                            })),
                    ),
            );

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(theme.colors.bg).opacity(0.86))
            .child(panel)
    }
}

impl Render for DiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.state.read(cx).theme(window.appearance());
        let narrow = container_query(window.viewport_size().width) == LayoutMode::Narrow;
        let snapshot = DiffSnapshot::read(cx, &self.state);
        if snapshot.selected_path != self.scrolled_path {
            if let Some(index) = snapshot
                .selected_path
                .as_ref()
                .and_then(|path| snapshot.files.iter().position(|file| &file.path == path))
            {
                self.file_scroll
                    .scroll_to_item(index, ScrollStrategy::Center);
            }
            self.scrolled_path = snapshot.selected_path.clone();
        }

        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.bg)
            .debug_selector(|| "diff-surface".to_string());

        if snapshot.repo.is_none() {
            root = root.child(self.no_repo_state(theme, cx));
        } else {
            root = root
                .child(self.header(theme, &snapshot, cx))
                .child(self.body(theme, &snapshot, narrow, cx));
        }

        if snapshot.picker_open {
            root = root.child(self.picker(theme, &snapshot, cx));
        }
        root
    }
}

/// An owned snapshot of the model, taken once per frame so the paint helpers do
/// not hold a borrow of the state entity across click listeners.
struct DiffSnapshot {
    repo: Option<String>,
    targets_available: Option<bool>,
    targets_reason: Option<String>,
    targets_error: Option<String>,
    targets_refreshing: bool,
    base: Option<TargetView>,
    compare: Option<TargetView>,
    counts: Option<String>,
    summary_available: Option<bool>,
    summary_reason: Option<String>,
    summary_error: Option<String>,
    summary_refreshing: bool,
    summary_truncated: bool,
    files: Vec<FileRow>,
    selected: Option<FileRow>,
    selected_path: Option<String>,
    file_body: Option<DiffFileBody>,
    file_refreshing: bool,
    file_error: Option<String>,
    filter_active: bool,
    picker_open: bool,
    picker_side: Option<DiffSide>,
    picker_groups: Vec<(DiffGroup, Vec<DiffTarget>)>,
    picker_selected: usize,
}

impl DiffSnapshot {
    fn read(cx: &mut Context<DiffView>, state: &Entity<ClientState>) -> Self {
        let state = state.read(cx);
        let diff: &DiffState = state.diff();
        let counts = diff.summary_data().map(|_| diff.summary_counts().label());
        let files: Vec<FileRow> = diff.filtered_files().into_iter().map(FileRow::of).collect();
        let selected_path = diff.selected_path().map(str::to_string);
        let selected = diff
            .summary_files()
            .iter()
            .find(|file| selected_path.as_deref() == Some(file.path.as_str()))
            .map(FileRow::of)
            .or_else(|| {
                diff.file_data()
                    .and_then(|file| file.file.as_ref())
                    .map(FileRow::of)
            });
        let base = diff
            .resolved_base()
            .map(TargetView::of)
            .or_else(|| diff.base_target().map(TargetView::of));
        let compare = diff
            .resolved_compare()
            .map(TargetView::of)
            .or_else(|| diff.compare_target().map(TargetView::of));
        let picker_groups = diff
            .picker_groups()
            .into_iter()
            .map(|(group, rows)| (group, rows.into_iter().cloned().collect()))
            .collect();

        Self {
            repo: diff.repo().map(str::to_string),
            targets_available: diff.targets_data().map(|targets| targets.available),
            targets_reason: diff
                .targets_data()
                .and_then(|targets| targets.reason.clone()),
            targets_error: diff.targets().error().map(str::to_string),
            targets_refreshing: diff.targets().is_refreshing(),
            base,
            compare,
            counts,
            summary_available: diff.summary_data().map(|summary| summary.available),
            summary_reason: diff
                .summary_data()
                .and_then(|summary| summary.reason.clone()),
            summary_error: diff.summary().error().map(str::to_string),
            summary_refreshing: diff.summary().is_refreshing(),
            summary_truncated: diff.summary_data().is_some_and(|summary| summary.truncated),
            files,
            selected,
            selected_path,
            file_body: diff.file_body(),
            file_refreshing: diff.file().is_refreshing() || diff.file().is_loading(),
            file_error: diff.file().error().map(str::to_string),
            filter_active: diff.is_filter_active(),
            picker_open: diff.is_picker_open(),
            picker_side: diff.picker_side(),
            picker_groups,
            picker_selected: diff.picker_selected(),
        }
    }

    fn kind_summary(&self) -> String {
        if self.targets_available == Some(false) {
            return "not a git checkout".to_string();
        }
        if self.base.is_some() && self.compare.is_some() {
            return "read-only diff".to_string();
        }
        "select targets".to_string()
    }
}

fn file_status(theme: &Theme, row: &FileRow) -> Div {
    let color = match status_tone(row.status) {
        DiffTone::Added => theme.colors.success,
        DiffTone::Removed => theme.colors.danger,
        DiffTone::Changed => theme.colors.accent,
        DiffTone::Warning => theme.colors.warning,
        DiffTone::Muted => theme.colors.muted,
    };
    div()
        .flex()
        .items_center()
        .gap(px(theme.spacing.s1))
        .child(
            div()
                .w(px(18.0))
                .flex_shrink_0()
                .text_size(px(theme.font.xs))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(color)
                .child(status_glyph(row.status)),
        )
        .child(
            div()
                .text_size(px(theme.font.xs))
                .text_color(color)
                .child(status_word(row.status)),
        )
}

fn file_counts(theme: &Theme, row: &FileRow) -> Div {
    if row.binary {
        return hint(theme, "binary");
    }
    div()
        .flex()
        .items_center()
        .gap(px(theme.spacing.s1))
        .text_size(px(theme.font.xs))
        .child(
            div()
                .text_color(theme.colors.success)
                .child(format!("+{}", row.additions)),
        )
        .child(
            div()
                .text_color(theme.colors.danger)
                .child(format!("-{}", row.deletions)),
        )
        .when(row.truncated, |row| {
            row.child(div().text_color(theme.colors.warning).child("…"))
        })
}

fn hint(theme: &Theme, text: &str) -> Div {
    div()
        .text_size(px(theme.font.xs))
        .text_color(theme.colors.muted)
        .child(text.to_string())
}

fn error_banner(
    theme: &Theme,
    message: &str,
    cx: &mut Context<DiffView>,
    focus: &FocusHandle,
    retry: impl Fn(&mut DiffView, &mut Context<DiffView>) + 'static,
) -> Div {
    let message_owned = message.to_string();
    let retry_button = components::with_focus(
        div()
            .id("diff-file-banner-retry")
            .h(px(28.0))
            .px(px(theme.spacing.s2))
            .flex()
            .items_center()
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(theme.colors.border)
            .text_size(px(theme.font.xs))
            .text_color(theme.colors.text)
            .cursor_pointer()
            .track_focus(focus)
            .child("Retry")
            .on_click(cx.listener(move |this, _event, _window, cx| {
                retry(this, cx);
            })),
        theme,
    );
    let copy = components::copy_button(theme, "diff-file-banner-copy", "Copy error", focus)
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.state
                .update(cx, |state, cx| state.copy_text(message_owned.clone(), cx));
        }));
    div()
        .flex()
        .items_center()
        .gap(px(theme.spacing.s2))
        .px(px(theme.spacing.s3))
        .py(px(theme.spacing.s2))
        .border_b_1()
        .border_color(Hsla::from(theme.colors.danger).opacity(0.35))
        .bg(Hsla::from(theme.colors.danger).opacity(0.10))
        .child(div().text_color(theme.colors.danger).child("⚠"))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.text)
                .child(message.to_string()),
        )
        .child(copy)
        .child(retry_button)
}

#[cfg(test)]
mod tests {
    use super::*;
    use favetto_wire::rpc::{
        DiffFileSummary, DiffHunk, DiffLine, DiffLineKind, DiffStatus, DiffTarget, DiffTargetKind,
        ReposDiffFileResult, ReposDiffResult, ReposDiffTargetsResult,
    };
    use gpui::{
        point, px, size, AppContext, Bounds, Modifiers, MouseButton, Render, TestAppContext,
        VisualTestContext, Window, WindowBounds, WindowOptions,
    };

    use crate::routes::Route;

    struct Probe {
        view: Entity<DiffView>,
    }

    impl Render for Probe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.view.clone())
        }
    }

    fn target(kind: DiffTargetKind, name: &str, label: &str, unavailable: bool) -> DiffTarget {
        let id = match kind {
            DiffTargetKind::Worktree => favetto_wire::rpc::DiffTargetId::Worktree {
                path: format!("/code/{name}"),
            },
            _ => favetto_wire::rpc::DiffTargetId::Ref {
                name: format!("refs/{name}"),
            },
        };
        DiffTarget {
            id,
            kind,
            label: label.to_string(),
            commit: name.to_string(),
            short_commit: name.chars().take(7).collect(),
            branch: (kind == DiffTargetKind::Worktree).then(|| "main".to_string()),
            path: (kind == DiffTargetKind::Worktree).then(|| format!("/code/{name}")),
            dirty: kind == DiffTargetKind::Worktree,
            unavailable,
            reason: unavailable.then(|| "missing from disk".to_string()),
        }
    }

    fn targets() -> ReposDiffTargetsResult {
        ReposDiffTargetsResult {
            repo: "favetto".to_string(),
            path: "/code/favetto".to_string(),
            available: true,
            reason: None,
            head: Some("1234567".to_string()),
            branch: Some("main".to_string()),
            targets: vec![
                target(DiffTargetKind::Worktree, "main", "main", false),
                target(DiffTargetKind::Branch, "heads/main", "main", false),
                target(DiffTargetKind::Tag, "tags/v1", "v1", true),
            ],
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
                    no_newline: false,
                },
            ],
        }
    }

    fn summary(revision: &str) -> ReposDiffResult {
        ReposDiffResult {
            repo: "favetto".to_string(),
            available: true,
            reason: None,
            revision: revision.to_string(),
            base: Some(target(DiffTargetKind::Branch, "heads/main", "main", false)),
            compare: Some(target(DiffTargetKind::Worktree, "main", "main", false)),
            files: vec![DiffFileSummary {
                path: "src/main.rs".to_string(),
                old_path: None,
                status: DiffStatus::Modified,
                binary: false,
                additions: 2,
                deletions: 1,
                mode_changed: false,
                non_utf8: false,
                symlink: false,
                submodule: false,
                truncated: false,
            }],
            additions: 2,
            deletions: 1,
            truncated: false,
        }
    }

    fn file(revision: &str) -> ReposDiffFileResult {
        ReposDiffFileResult {
            repo: "favetto".to_string(),
            revision: revision.to_string(),
            path: "src/main.rs".to_string(),
            available: true,
            stale: false,
            reason: None,
            file: Some(DiffFileSummary {
                path: "src/main.rs".to_string(),
                old_path: None,
                status: DiffStatus::Modified,
                binary: false,
                additions: 2,
                deletions: 1,
                mode_changed: false,
                non_utf8: false,
                symlink: false,
                submodule: false,
                truncated: false,
            }),
            hunks: vec![hunk()],
            crlf: false,
            truncated: false,
        }
    }

    fn seeded_state(
        cx: &mut TestAppContext,
        summary_result: ReposDiffResult,
        file_result: Option<ReposDiffFileResult>,
    ) -> Entity<ClientState> {
        cx.update(|cx| {
            cx.new(|_| {
                let mut state = ClientState::test_instance();
                state.set_active_route_for_test(Route::Changes);
                let diff = state.diff_mut();
                diff.set_repo(Some("favetto".to_string()));
                let request = diff.begin_targets().expect("target request");
                assert!(diff.accept_targets(&request, targets()));
                let request = diff.begin_summary().expect("summary request");
                assert!(diff.accept_summary(&request, summary_result));
                if let Some(file_result) = file_result {
                    let request = diff.begin_file().expect("file request");
                    assert!(diff.accept_file(&request, file_result));
                }
                state
            })
        })
    }

    fn state_with_diff(cx: &mut TestAppContext, seed_file: bool) -> Entity<ClientState> {
        seeded_state(cx, summary("r1"), seed_file.then(|| file("r1")))
    }

    fn open_view(
        cx: &mut TestAppContext,
        state: Entity<ClientState>,
        window_size: (f32, f32),
    ) -> (Entity<DiffView>, VisualTestContext) {
        let view = cx.update(|cx| cx.new(|cx| DiffView::new(state, cx)));
        let probe = cx.update(|cx| {
            let view = view.clone();
            cx.new(|_| Probe { view })
        });
        let window = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(window_size.0), px(window_size.1)),
                    ))),
                    ..Default::default()
                },
                |_window, _cx| probe,
            )
            .expect("opening the test window")
        });
        let cx = VisualTestContext::from_window(*window, cx);
        for _ in 0..3 {
            cx.run_until_parked();
        }
        (view, cx)
    }

    fn state(cx: &mut TestAppContext, seed_file: bool) -> Entity<ClientState> {
        state_with_diff(cx, seed_file)
    }

    #[gpui::test]
    fn the_surface_renders_its_file_list_and_numbered_hunks(cx: &mut TestAppContext) {
        let state = state(cx, true);
        let (view, mut cx) = open_view(cx, state, (1200.0, 700.0));
        assert!(cx.debug_bounds("diff-surface").is_some());
        assert!(cx.debug_bounds("diff-base-selector").is_some());
        assert!(cx.debug_bounds("diff-compare-selector").is_some());
        assert!(cx.debug_bounds("diff-file-list").is_some());
        assert!(cx.debug_bounds("diff-document").is_some());
        assert!(cx.debug_bounds("diff-split-old").is_some());
        assert!(cx.debug_bounds("diff-split-new").is_some());
        assert!(cx.debug_bounds("split-diff-view").is_some());
        let split_rows =
            cx.update(|_window, cx| view.read(cx).split_diff_view().read(cx).diff().row_count());
        assert_eq!(split_rows, 3);
        let document =
            cx.update(|_window, cx| view.read(cx).document_view().read(cx).document().clone());
        let numbers: Vec<_> = document
            .lines
            .iter()
            .filter_map(|line| line.number)
            .collect();
        assert_eq!(numbers, vec![10, 11, 11]);
    }

    #[gpui::test]
    fn configured_editor_font_applies_live_to_the_diff_document(cx: &mut TestAppContext) {
        let state = state(cx, true);
        let (view, mut cx) = open_view(cx, state.clone(), (1200.0, 700.0));
        let before = cx.update(|_window, cx| {
            let document = view.read(cx).document_view().read(cx);
            (document.font_family().to_string(), document.font_size())
        });
        assert_eq!(before.1, crate::config::DEFAULT_EDITOR_FONT_SIZE);

        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.set_editor_config_for_test(crate::config::EditorConfig {
                    font_family: "DejaVu Sans Mono".to_string(),
                    font_size: 17.0,
                });
                cx.notify();
            });
        });
        cx.run_until_parked();

        let (family, size, line_height, char_width) = cx.update(|_window, cx| {
            let document = view.read(cx).document_view().read(cx);
            (
                document.font_family().to_string(),
                document.font_size(),
                document.line_height(),
                document.char_width(),
            )
        });
        assert_eq!(family, "DejaVu Sans Mono");
        assert_eq!(size, 17.0);
        assert_eq!(line_height, 24.0);
        assert!((char_width - 10.2).abs() < 0.001);
    }

    #[gpui::test]
    fn split_is_the_default_and_the_toggle_shows_the_unified_document(cx: &mut TestAppContext) {
        let state = state(cx, true);
        let (view, mut cx) = open_view(cx, state, (1200.0, 700.0));
        assert!(cx.debug_bounds("split-diff-view").is_some());
        assert!(cx.debug_bounds("diff-layout-toggle").is_some());
        assert!(
            cx.debug_bounds("document-view").is_none(),
            "the unified document is not painted by default"
        );

        let toggle = cx
            .debug_bounds("diff-layout-toggle")
            .expect("the layout toggle is laid out");
        let click = point(toggle.left() + px(8.0), toggle.top() + px(8.0));
        cx.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();

        assert_eq!(
            cx.update(|_window, cx| view.read(cx).layout),
            DiffLayout::Unified
        );
        assert!(cx.debug_bounds("document-view").is_some());
        let _ = view;
    }

    #[gpui::test]
    fn selecting_a_file_loads_it_and_keeps_the_document_read_only(cx: &mut TestAppContext) {
        let state = state(cx, false);
        let (view, mut cx) = open_view(cx, state.clone(), (1200.0, 700.0));
        let bounds = cx
            .debug_bounds("diff-file-list")
            .expect("the file list is laid out");
        let row = point(bounds.left() + px(20.0), bounds.top() + px(12.0));
        cx.simulate_mouse_down(row, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(row, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, cx| state.read(cx).diff().selected_path().map(str::to_string)),
            Some("src/main.rs".to_string())
        );
        let _ = view;
    }

    #[gpui::test]
    fn copying_the_selected_path_and_patch_use_the_standard_clipboard(cx: &mut TestAppContext) {
        let state = state(cx, true);
        let (_view, mut cx) = open_view(cx, state.clone(), (1200.0, 700.0));
        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.copy_diff_path(cx);
                cx.notify();
            })
        });
        assert_eq!(
            cx.update(|_window, cx| cx.read_from_clipboard().and_then(|item| item.text())),
            Some("src/main.rs".to_string())
        );

        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.copy_diff_patch(cx);
                cx.notify();
            })
        });
        let patch = cx
            .update(|_window, cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .expect("patch on clipboard");
        assert!(patch.starts_with("diff --git a/src/main.rs b/src/main.rs"));
        assert!(patch.contains("+    new();"));
    }

    #[gpui::test]
    fn the_no_repository_state_renders(cx: &mut TestAppContext) {
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));
        let (_view, mut cx) = open_view(cx, state, (800.0, 600.0));
        assert!(cx.debug_bounds("diff-no-repo").is_some());
    }

    #[gpui::test]
    fn a_failed_target_read_renders_its_error_and_retry(cx: &mut TestAppContext) {
        let state = cx.update(|cx| {
            cx.new(|_| {
                let mut state = ClientState::test_instance();
                state.set_active_route_for_test(Route::Changes);
                state.diff_mut().set_repo(Some("favetto".to_string()));
                let request = state.diff_mut().begin_targets().expect("request");
                state
                    .diff_mut()
                    .fail_targets(&request, "the daemon went away");
                state
            })
        });
        let (_view, mut cx) = open_view(cx, state, (800.0, 600.0));
        assert!(cx.debug_bounds("diff-targets-error").is_some());
    }

    #[gpui::test]
    fn the_target_picker_lists_grouped_rows_and_unavailable_reasons(cx: &mut TestAppContext) {
        let state = state(cx, false);
        state.update(cx, |state, _| {
            state.open_diff_picker(DiffSide::Base);
        });
        let (_view, mut cx) = open_view(cx, state, (900.0, 700.0));
        assert!(cx.debug_bounds("diff-target-picker").is_some());
        assert!(cx.debug_bounds("diff-target-0").is_some());
        assert!(
            cx.debug_bounds("diff-target-2").is_some(),
            "the unavailable tag is visible"
        );
    }

    #[gpui::test]
    fn identical_trees_render_the_no_changes_state(cx: &mut TestAppContext) {
        let mut empty = summary("r1");
        empty.files.clear();
        empty.additions = 0;
        empty.deletions = 0;
        let state = seeded_state(cx, empty, None);
        let (_view, mut cx) = open_view(cx, state, (1000.0, 700.0));
        assert!(cx.debug_bounds("diff-no-changes").is_some());
    }

    #[gpui::test]
    fn a_binary_file_renders_its_explicit_state(cx: &mut TestAppContext) {
        let mut binary = file("r1");
        binary.hunks.clear();
        binary.file.as_mut().expect("summary").binary = true;
        binary.file.as_mut().expect("summary").additions = 0;
        binary.file.as_mut().expect("summary").deletions = 0;
        let state = seeded_state(cx, summary("r1"), Some(binary));
        let (_view, mut cx) = open_view(cx, state, (1000.0, 700.0));
        assert!(cx.debug_bounds("diff-binary").is_some());
    }
}
