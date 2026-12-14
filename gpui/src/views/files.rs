//! The left-docked Files navigator.
//!
//! This view is the only GPUI surface for the repository tree. The data comes
//! from `repos.files` (resolved by the daemon) and the pure model in
//! [`crate::files`]; this file renders rows, the filter, the states and the
//! resize handle. It is a navigator: activating a file copies its
//! repo-relative path and shows the standard toast, and nothing reads the
//! client filesystem or opens an editor (docs/design/workspace-ui.md §4-§5).

use gpui::{
    div, prelude::*, px, transparent_black, uniform_list, AnyElement, Context, Div, Entity,
    FocusHandle, Hsla, IntoElement, MouseButton, Render, ScrollStrategy, UniformListScrollHandle,
    Window,
};

use crate::actions::{
    FilesActivate, FilesCollapse, FilesCollapseAll, FilesCopyPath, FilesDown, FilesEnd,
    FilesExpand, FilesExpandAll, FilesHome, FilesPageDown, FilesPageUp, FilesRefresh, FilesSearch,
    FilesUp, SwitchRepository, ToggleFilesPanel,
};
use crate::components::{self, disclosure_glyph};
use crate::files::{FileRow, FILES_INDENT, FILES_MAX_INDENT_DEPTH, FILES_ROW_HEIGHT};
use crate::resize::{ResizeDrag, ResizePreview, ResizeStart};
use crate::state::ClientState;
use crate::text_element::state_text_element;
use crate::text_input::TextTarget;
use crate::theme::{Theme, RESIZE_HANDLE};
use crate::workspace::WorkspaceGeometry;

/// The Files navigator entity.
pub struct FilesView {
    state: Entity<ClientState>,
    tree_focus: FocusHandle,
    refresh_focus: FocusHandle,
    collapse_focus: FocusHandle,
    close_focus: FocusHandle,
    switch_repo_focus: FocusHandle,
    retry_focus: FocusHandle,
    error_copy_focus: FocusHandle,
    clear_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    scrolled_to: Option<String>,
    resize: Option<ResizeStart>,
    focus_hooked: bool,
}

/// Neutral greyed background for the active file row, kept in both focus
/// states so the current file stays marked when the tree is unfocused.
fn selected_row_background(theme: &Theme) -> Hsla {
    Hsla::from(theme.colors.border).opacity(0.5)
}

/// The accent focus ring on the active file row. It is transparent whenever
/// the tree does not own keyboard focus.
fn selected_row_border(theme: &Theme, focused: bool) -> Hsla {
    if focused {
        Hsla::from(theme.colors.accent)
    } else {
        transparent_black()
    }
}

impl FilesView {
    /// Build the panel. The entity lives for the whole shell session, so the
    /// filter focus and scroll position survive route changes and closing the
    /// panel.
    pub fn new(state: Entity<ClientState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_this, _state, cx| cx.notify()).detach();
        Self {
            state,
            tree_focus: cx.focus_handle().tab_index(17).tab_stop(true),
            refresh_focus: cx.focus_handle().tab_index(18).tab_stop(true),
            collapse_focus: cx.focus_handle().tab_index(19).tab_stop(true),
            close_focus: cx.focus_handle().tab_index(48).tab_stop(true),
            switch_repo_focus: cx.focus_handle().tab_index(49).tab_stop(true),
            retry_focus: cx.focus_handle().tab_index(50).tab_stop(true),
            error_copy_focus: cx.focus_handle().tab_index(51).tab_stop(true),
            clear_focus: cx.focus_handle().tab_index(52).tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            scrolled_to: None,
            resize: None,
            focus_hooked: false,
        }
    }

    /// Focus the tree (the toggle chord, palette command and reveal action).
    pub fn focus_tree(&self, window: &mut Window) {
        window.focus(&self.tree_focus);
    }

    /// Whether the tree itself owns keyboard focus.
    ///
    /// Header controls are focusable descendants of the panel, so using
    /// `contains_focused` here would keep the row highlight lit after focus
    /// moved to a header button. Only the tree handle itself counts.
    pub fn tree_focused(&self, window: &Window, _cx: &gpui::App) -> bool {
        self.tree_focus.is_focused(window)
    }

    /// Repaint when the tree gains or loses focus so the active-row ring
    /// follows focus immediately.
    fn hook_tree_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_hooked {
            return;
        }
        self.focus_hooked = true;
        let focus = self.tree_focus.clone();
        cx.on_focus(&focus, window, |_this, _window, cx| cx.notify())
            .detach();
        let focus = self.tree_focus.clone();
        cx.on_blur(&focus, window, |_this, _window, cx| cx.notify())
            .detach();
    }

    fn notify_state(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().move_selection(delta);
        });
        self.notify_state(cx);
    }

    fn select_first(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().select_first();
        });
        self.notify_state(cx);
    }

    fn select_last(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().select_last();
        });
        self.notify_state(cx);
    }

    fn page_up(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().page_up();
        });
        self.notify_state(cx);
    }

    fn page_down(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().page_down();
        });
        self.notify_state(cx);
    }

    fn expand(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().expand_selected();
        });
        self.notify_state(cx);
    }

    fn collapse(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().collapse_selected();
        });
        self.notify_state(cx);
    }

    fn expand_all(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().expand_all();
        });
        self.notify_state(cx);
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().collapse_all();
        });
        self.notify_state(cx);
    }

    fn activate(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            if state
                .repo_files_mut()
                .toggle_or_activate_selected()
                .is_some()
            {
                state.activate_repo_files_selection(cx);
            }
        });
        self.notify_state(cx);
    }

    fn copy_path(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.copy_repo_files_selection_path(cx);
        });
        self.notify_state(cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.refresh_repo_files();
            cx.notify();
        });
        self.notify_state(cx);
    }

    fn focus_filter(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.activate_files_filter();
            cx.notify();
        });
        self.notify_state(cx);
    }

    fn toggle_row(&mut self, path: &str, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().toggle_dir(path);
        });
        self.notify_state(cx);
    }

    fn select_row(&mut self, index: usize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.repo_files_mut().select(index);
        });
        self.notify_state(cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn header(
        &self,
        theme: &Theme,
        repo: Option<&str>,
        visible: usize,
        total: usize,
        truncated: bool,
        refreshing: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let label = match repo {
            Some(repo) => format!("FILES · {repo}"),
            None => "FILES".to_string(),
        };
        let count = if truncated {
            format!("{visible}/{total}+")
        } else {
            format!("{visible}/{total}")
        };

        let refresh = components::with_focus(
            div()
                .id("files-refresh")
                .flex()
                .items_center()
                .justify_center()
                .w(px(theme.controls.min))
                .h(px(theme.controls.min))
                .rounded(px(theme.radii.r4))
                .text_color(theme.colors.muted)
                .cursor_pointer()
                .track_focus(&self.refresh_focus)
                .hover(|style| style.bg(theme.colors.bg))
                .child("↻")
                .on_click(cx.listener(|this, _event, _window, cx| this.refresh(cx))),
            theme,
        );
        let collapse = components::with_focus(
            div()
                .id("files-collapse-all")
                .flex()
                .items_center()
                .justify_center()
                .w(px(theme.controls.min))
                .h(px(theme.controls.min))
                .rounded(px(theme.radii.r4))
                .text_color(theme.colors.muted)
                .cursor_pointer()
                .track_focus(&self.collapse_focus)
                .hover(|style| style.bg(theme.colors.bg))
                .child("⊟")
                .on_click(cx.listener(|this, _event, _window, cx| this.collapse_all(cx))),
            theme,
        );
        let close = components::with_focus(
            div()
                .id("files-close")
                .flex()
                .items_center()
                .justify_center()
                .w(px(theme.controls.min))
                .h(px(theme.controls.min))
                .rounded(px(theme.radii.r4))
                .text_color(theme.colors.muted)
                .cursor_pointer()
                .track_focus(&self.close_focus)
                .hover(|style| style.bg(theme.colors.bg))
                .child("×")
                .on_click(cx.listener(|_this, _event, _window, cx| {
                    cx.dispatch_action(&ToggleFilesPanel);
                })),
            theme,
        );

        components::panel_header_band(theme)
            .gap(px(theme.spacing.s1))
            .debug_selector(|| "files-header".to_string())
            .child(components::section_label(theme, &label))
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(if refreshing {
                        theme.colors.accent
                    } else {
                        theme.colors.muted
                    })
                    .child(if refreshing {
                        format!("{count} · refreshing")
                    } else {
                        count
                    }),
            )
            .child(refresh)
            .child(collapse)
            .child(close)
    }

    fn filter_row(
        &self,
        theme: &Theme,
        query: &str,
        active: bool,
        matched: usize,
        filtering: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let clear = (!query.is_empty()).then(|| {
            components::with_focus(
                div()
                    .id("files-filter-clear")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(theme.controls.min))
                    .px(px(theme.spacing.s2))
                    .rounded(px(theme.radii.r4))
                    .text_color(theme.colors.muted)
                    .cursor_pointer()
                    .track_focus(&self.clear_focus)
                    .hover(|style| style.bg(theme.colors.bg))
                    .child("Clear")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.update(cx, |state, cx| {
                            state.clear_files_filter();
                            cx.notify();
                        });
                        this.notify_state(cx);
                    })),
                theme,
            )
        });

        let count = filtering.then(|| {
            div()
                .text_size(px(theme.font.xs))
                .text_color(if matched == 0 {
                    theme.colors.warning
                } else {
                    theme.colors.muted
                })
                .child(if matched == 1 {
                    "1 match".to_string()
                } else {
                    format!("{matched} matches")
                })
        });

        components::panel_subheader_band(theme)
            .gap(px(theme.spacing.s2))
            .debug_selector(|| "files-filter".to_string())
            .child(
                div()
                    .id("files-filter")
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s1))
                    .flex_1()
                    .min_w_0()
                    .h(px(32.0))
                    .px(px(theme.spacing.s2))
                    .rounded(px(theme.radii.r4))
                    .border_1()
                    .border_color(if active {
                        theme.colors.accent
                    } else {
                        theme.colors.border
                    })
                    .bg(theme.colors.bg)
                    .cursor_text()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.focus_filter(cx);
                    }))
                    .child(
                        div()
                            .text_color(if active {
                                theme.colors.accent
                            } else {
                                theme.colors.muted
                            })
                            .text_size(px(theme.font.sm))
                            .child("⌕"),
                    )
                    .child(
                        div().flex_1().min_w_0().text_size(px(theme.font.sm)).child(
                            state_text_element(&self.state, TextTarget::FilesFilter, theme, cx)
                                .placeholder("Filter files…"),
                        ),
                    )
                    .when_some(clear, |field, clear| field.child(clear))
                    .child(components::keycap(
                        theme,
                        if active || !query.is_empty() {
                            "esc"
                        } else {
                            "/"
                        },
                    )),
            )
            .when_some(count, |row, count| row.child(count))
    }

    fn state_view(
        theme: &Theme,
        glyph: &str,
        eyebrow: &str,
        title: &str,
        body: &str,
        action: Option<AnyElement>,
    ) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(theme.spacing.s3))
            .p(px(theme.spacing.s6))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(48.0))
                    .h(px(48.0))
                    .rounded(px(theme.radii.r12))
                    .border_1()
                    .border_color(Hsla::from(theme.colors.accent).opacity(0.35))
                    .bg(Hsla::from(theme.colors.accent).opacity(0.12))
                    .text_color(theme.colors.accent)
                    .text_size(px(theme.font.xl))
                    .child(glyph.to_string()),
            )
            .child(components::section_label(theme, eyebrow))
            .child(
                div()
                    .text_size(px(theme.font.lg))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.colors.text)
                    .text_align(gpui::TextAlign::Center)
                    .child(title.to_string()),
            )
            .child(
                div()
                    .max_w(px(320.0))
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.muted)
                    .text_align(gpui::TextAlign::Center)
                    .child(body.to_string()),
            )
            .when_some(action, |state, action| state.child(action))
    }

    fn retry_button(
        &self,
        theme: &Theme,
        id: &'static str,
        label: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        components::with_focus(
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .h(px(theme.controls.primary))
                .px(px(theme.spacing.s3))
                .rounded(px(theme.radii.r4))
                .bg(theme.colors.accent)
                .text_color(theme.colors.bg)
                .text_size(px(theme.font.sm))
                .cursor_pointer()
                .track_focus(&self.retry_focus)
                .child(label.to_string())
                .on_click(cx.listener(|this, _event, _window, cx| this.refresh(cx))),
            theme,
        )
        .into_any_element()
    }

    fn error_banner(&self, theme: &Theme, message: &str, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(theme.spacing.s2))
            .px(px(theme.spacing.s2))
            .py(px(theme.spacing.s1))
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(Hsla::from(theme.colors.danger).opacity(0.08))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.danger)
                    .child(message.to_string()),
            )
            .child(
                div()
                    .id("files-error-copy")
                    .px(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .cursor_pointer()
                    .track_focus(&self.error_copy_focus)
                    .child("Copy error")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.update(cx, |state, cx| {
                            state.copy_repo_files_error(cx);
                        });
                    })),
            )
            .child(
                div()
                    .id("files-retry")
                    .px(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.text)
                    .cursor_pointer()
                    .track_focus(&self.retry_focus)
                    .child("Retry")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.update(cx, |state, cx| {
                            state.retry_repo_files();
                            cx.notify();
                        });
                    })),
            )
    }

    fn rows(
        &self,
        theme: &Theme,
        rows: Vec<FileRow>,
        selected: usize,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        let tree_focus = self.tree_focus.clone();
        let list_theme = *theme;
        uniform_list("files-tree", rows.len(), move |range, _window, _cx| {
            range
                .filter_map(|index| {
                    let row = rows.get(index)?.clone();
                    let is_selected = index == selected;
                    let click_view = view.clone();
                    let focus = tree_focus.clone();
                    let indent = FILES_INDENT * row.depth.min(FILES_MAX_INDENT_DEPTH) as f32;
                    let disclosure = if row.is_dir {
                        disclosure_glyph(!row.expanded).to_string()
                    } else {
                        String::new()
                    };
                    let icon_color = if row.is_dir {
                        list_theme.colors.text
                    } else {
                        list_theme.colors.muted
                    };
                    let border = if is_selected {
                        selected_row_border(&list_theme, focused)
                    } else {
                        transparent_black()
                    };
                    Some(
                        div()
                            .id(("files-row", index))
                            .debug_selector(move || format!("files-row-{index}"))
                            .flex()
                            .items_center()
                            .gap(px(list_theme.spacing.s1))
                            .h(px(FILES_ROW_HEIGHT))
                            .pl(px(list_theme.spacing.s2 + indent))
                            .pr(px(list_theme.spacing.s2))
                            .rounded(px(list_theme.radii.r4))
                            .border_1()
                            .border_color(border)
                            .cursor_pointer()
                            .when(is_selected, |row| {
                                row.bg(selected_row_background(&list_theme))
                            })
                            .when(!is_selected, |row| {
                                row.hover(|style| style.bg(list_theme.colors.bg))
                            })
                            .child(
                                div()
                                    .w(px(12.0))
                                    .text_size(px(list_theme.font.xs))
                                    .text_color(list_theme.colors.muted)
                                    .child(disclosure),
                            )
                            .child(components::file_icon(row.icon, icon_color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(list_theme.font.sm))
                                    .text_color(list_theme.colors.text)
                                    .child(row.name.clone()),
                            )
                            .on_click(move |event, window, cx| {
                                window.focus(&focus);
                                let path = row.path.clone();
                                let is_dir = row.is_dir;
                                let double = event.click_count() >= 2;
                                click_view.update(cx, |this, cx| {
                                    this.select_row(index, cx);
                                    if is_dir {
                                        this.toggle_row(&path, cx);
                                    } else if double {
                                        this.activate(cx);
                                    }
                                });
                            })
                            .into_any_element(),
                    )
                })
                .collect()
        })
        .debug_selector(|| "files-tree".to_string())
        .track_scroll(self.scroll.clone())
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    fn panel_resize_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("files-resize")
            .absolute()
            .right(px(-(RESIZE_HANDLE / 2.0)))
            .top_0()
            .h_full()
            .w(px(RESIZE_HANDLE))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _window, cx| {
                    let width = this.state.read(cx).files_panel_width().width();
                    this.resize = Some(ResizeStart::new_left_docked(
                        f32::from(event.position.x),
                        width,
                    ));
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.resize = None;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.resize = None;
                }),
            )
            .on_drag(ResizeDrag, |_drag, _offset, _window, cx| {
                cx.new(|_| ResizePreview)
            })
            .on_drag_move::<ResizeDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<ResizeDrag>, window, cx| {
                    let Some(start) = this.resize else {
                        return;
                    };
                    let pointer_x = f32::from(event.event.position.x);
                    let available = WorkspaceGeometry::new(window.viewport_size().into())
                        .content_rect()
                        .width;
                    let current = this.state.read(cx).files_panel_width();
                    let next = current
                        .dragged_content(start.requested_width_left_docked(pointer_x), available);
                    if next != current {
                        this.state.update(cx, |state, cx| {
                            state.set_files_panel_width(next);
                            cx.notify();
                        });
                        cx.notify();
                    }
                },
            ))
            .into_any_element()
    }
}

impl Render for FilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.hook_tree_focus(window, cx);
        let theme = *self.state.read(cx).theme(window.appearance());
        let (open, active_repo, filter_active) = {
            let state = self.state.read(cx);
            (
                state.files_panel_open(),
                state.active_repo().map(str::to_string),
                state.files_filter_active(),
            )
        };
        let (repo, snapshot_available, unavailable_reason, truncated) = {
            let files = self.state.read(cx).repo_files();
            (
                files.repo().map(str::to_string),
                files.available(),
                files.unavailable_reason().map(str::to_string),
                files.truncated(),
            )
        };
        let (rows, selected, query, matched, visible, total) = {
            let files = self.state.read(cx).repo_files();
            (
                files.rows().to_vec(),
                files.selected(),
                files.query().to_string(),
                files.matched_files(),
                files.visible_files(),
                files.total_files(),
            )
        };
        let (loading, refreshing, load_error, has_data) = {
            let load = self.state.read(cx).repo_files_load();
            (
                load.is_loading(),
                load.is_refreshing(),
                load.error().map(str::to_string),
                load.data().is_some(),
            )
        };
        let focused = self.tree_focused(window, cx);

        if !open {
            return div().into_any_element();
        }

        let Some(active_repo) = active_repo else {
            let switch = components::with_focus(
                div()
                    .id("files-switch-repo")
                    .debug_selector(|| "files-switch-repo".to_string())
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(theme.controls.primary))
                    .px(px(theme.spacing.s3))
                    .rounded(px(theme.radii.r4))
                    .bg(theme.colors.accent)
                    .text_color(theme.colors.bg)
                    .text_size(px(theme.font.sm))
                    .cursor_pointer()
                    .track_focus(&self.switch_repo_focus)
                    .child("Switch repository")
                    .on_click(cx.listener(|_this, _event, _window, cx| {
                        cx.dispatch_action(&SwitchRepository);
                    })),
                &theme,
            );
            return div()
                .id("files-panel")
                .debug_selector(|| "files-panel".to_string())
                .size_full()
                .flex()
                .flex_col()
                .bg(theme.colors.surface)
                .child(self.header(&theme, None, 0, 0, false, false, cx))
                .child(Self::state_view(
                    &theme,
                    "▣",
                    "FILES",
                    "Select a repository",
                    "The Files panel browses the active repository's checkout. Choose one in the top bar to list its discoverable files; the daemon cwd and task worktrees are never used.",
                    Some(switch.into_any_element()),
                ))
                .into_any_element();
        };

        let repo_matches = repo.as_deref() == Some(active_repo.as_str());
        let state_repo = repo.as_deref().unwrap_or(active_repo.as_str());

        // Keep the keyboard highlight in view without fighting a manual scroll.
        if let Some(path) = rows.get(selected).map(|row| row.path.clone()) {
            if self.scrolled_to.as_deref() != Some(path.as_str()) {
                self.scroll.scroll_to_item(selected, ScrollStrategy::Center);
                self.scrolled_to = Some(path);
            }
        } else {
            self.scrolled_to = None;
        }

        let header = self.header(
            &theme,
            Some(state_repo),
            visible,
            total,
            truncated,
            refreshing,
            cx,
        );
        let filter = self.filter_row(
            &theme,
            &query,
            filter_active,
            matched,
            !query.trim().is_empty(),
            cx,
        );

        let body: AnyElement = if repo_matches && has_data && snapshot_available {
            if total == 0 {
                Self::state_view(
                    &theme,
                    "▣",
                    "FILES",
                    "This repository has no discoverable files",
                    "Ignored files (.gitignore, target/, node_modules/) and empty directories are not listed.",
                    None,
                )
                .into_any_element()
            } else if rows.is_empty() && !query.trim().is_empty() {
                let clear = components::with_focus(
                    div()
                        .id("files-clear-search")
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(px(theme.controls.primary))
                        .px(px(theme.spacing.s3))
                        .rounded(px(theme.radii.r4))
                        .bg(theme.colors.accent)
                        .text_color(theme.colors.bg)
                        .text_size(px(theme.font.sm))
                        .cursor_pointer()
                        .track_focus(&self.clear_focus)
                        .child("Clear search")
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.state.update(cx, |state, cx| {
                                state.clear_files_filter();
                                cx.notify();
                            });
                            this.focus_filter(cx);
                        })),
                    &theme,
                );
                Self::state_view(
                    &theme,
                    "⌕",
                    "FILES",
                    &format!("No files match “{query}”"),
                    "The filter is a case-insensitive substring of the full repository-relative path.",
                    Some(clear.into_any_element()),
                )
                .into_any_element()
            } else {
                self.rows(&theme, rows, selected, focused, cx)
            }
        } else if !repo_matches || (loading && !has_data) {
            Self::state_view(
                &theme,
                "◐",
                "FILES",
                "Loading files…",
                "The daemon is scanning the active repository's checkout.",
                None,
            )
            .into_any_element()
        } else if let Some(error) = load_error.clone() {
            let retry = self.retry_button(&theme, "files-error-retry", "Retry", cx);
            Self::state_view(
                &theme,
                "!",
                "FILES",
                "Could not load files",
                &error,
                Some(retry),
            )
            .into_any_element()
        } else if !snapshot_available {
            let reason = unavailable_reason
                .unwrap_or_else(|| "The checkout is not on the daemon host.".to_string());
            let retry = self.retry_button(&theme, "files-unavailable-retry", "Retry", cx);
            Self::state_view(
                &theme,
                "▣",
                "FILES",
                &format!("The checkout for “{active_repo}” is unavailable"),
                &format!("{} · {}", self.state.read(cx).repo_files().cwd(), reason),
                Some(retry),
            )
            .into_any_element()
        } else {
            Self::state_view(
                &theme,
                "◐",
                "FILES",
                "Loading files…",
                "The daemon is scanning the active repository's checkout.",
                None,
            )
            .into_any_element()
        };

        let footer = {
            let files = self.state.read(cx).repo_files();
            let selected_path = files.selection_path().unwrap_or("—").to_string();
            components::panel_footer_band(&theme)
                .flex_col()
                .items_start()
                .gap(px(theme.spacing.s1))
                .py(px(theme.spacing.s2))
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child(selected_path),
                )
                .when(truncated, |footer| {
                    footer.child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.warning)
                            .child("Showing the first 20,000 files; refine the filter."),
                    )
                })
        };

        let actions = div()
            .on_action(cx.listener(|this, _: &FilesUp, _window, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &FilesDown, _window, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &FilesHome, _window, cx| this.select_first(cx)))
            .on_action(cx.listener(|this, _: &FilesEnd, _window, cx| this.select_last(cx)))
            .on_action(cx.listener(|this, _: &FilesPageUp, _window, cx| this.page_up(cx)))
            .on_action(cx.listener(|this, _: &FilesPageDown, _window, cx| this.page_down(cx)))
            .on_action(cx.listener(|this, _: &FilesExpand, _window, cx| this.expand(cx)))
            .on_action(cx.listener(|this, _: &FilesCollapse, _window, cx| this.collapse(cx)))
            .on_action(cx.listener(|this, _: &FilesExpandAll, _window, cx| this.expand_all(cx)))
            .on_action(cx.listener(|this, _: &FilesCollapseAll, _window, cx| this.collapse_all(cx)))
            .on_action(cx.listener(|this, _: &FilesActivate, _window, cx| this.activate(cx)))
            .on_action(cx.listener(|this, _: &FilesCopyPath, _window, cx| this.copy_path(cx)))
            .on_action(cx.listener(|this, _: &FilesRefresh, _window, cx| this.refresh(cx)))
            .on_action(cx.listener(|this, _: &FilesSearch, _window, cx| this.focus_filter(cx)));

        actions
            .id("files-panel")
            .debug_selector(|| "files-panel".to_string())
            .key_context("Files")
            .track_focus(&self.tree_focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(theme.colors.surface)
            .child(header)
            .child(filter)
            .when_some(load_error, |panel, error| {
                panel.child(self.error_banner(&theme, &error, cx))
            })
            .child(body)
            .child(footer)
            .child(self.panel_resize_handle(cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        div, point, px, size, AppContext, Bounds, Render, TestAppContext, VisualTestContext,
        Window, WindowBounds, WindowOptions,
    };

    use crate::files::RepoFilesSnapshot;

    struct Probe {
        view: Entity<FilesView>,
    }

    impl Render for Probe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.view.clone())
        }
    }

    fn open_view(cx: &mut TestAppContext) -> (Entity<FilesView>, VisualTestContext) {
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));
        let view = cx.update(|cx| cx.new(|cx| FilesView::new(state.clone(), cx)));
        let probe = cx.update(|cx| {
            let view = view.clone();
            cx.new(|_| Probe { view })
        });
        let window = cx.update(|cx| {
            let probe = probe.clone();
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(280.0), px(640.0)),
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

    #[test]
    fn selected_row_style_keeps_a_neutral_background_and_gates_the_accent_border_on_focus() {
        for appearance in [gpui::WindowAppearance::Dark, gpui::WindowAppearance::Light] {
            let theme = Theme::for_appearance(appearance);
            let background = selected_row_background(theme);
            assert_eq!(background, Hsla::from(theme.colors.border).opacity(0.5));
            assert!(background.a > 0.0 && background.a < 1.0);
            assert!(
                background.s < 0.2,
                "the selected row background must stay neutral grey"
            );
            let focused = selected_row_border(theme, true);
            let unfocused = selected_row_border(theme, false);
            assert_eq!(focused, Hsla::from(theme.colors.accent));
            assert!(focused.s > 0.5);
            assert!(unfocused.is_transparent());
        }
    }

    #[gpui::test]
    fn no_repository_renders_the_select_a_repository_state(cx: &mut TestAppContext) {
        let (view, mut cx) = open_view(cx);
        cx.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.state
                    .update(cx, |state, _cx| state.open_files_panel(true));
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.update(|_window, cx| view.read(cx).state.read(cx).files_panel_open()));
        assert!(cx.debug_bounds("files-panel").is_some());
        assert!(cx.debug_bounds("files-switch-repo").is_some());
        let header = cx
            .debug_bounds("files-header")
            .expect("files header renders");
        assert_eq!(header.size.height, px(crate::theme::PANEL_HEADER_HEIGHT));
    }

    #[gpui::test]
    fn a_loaded_tree_renders_rows_and_the_selected_path(cx: &mut TestAppContext) {
        let (view, mut cx) = open_view(cx);
        cx.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.state.update(cx, |state, cx| {
                    state.set_repo_files_for_test(RepoFilesSnapshot::new(
                        "favetto",
                        "/code/favetto",
                        vec!["README.md".into(), "src/lib.rs".into()],
                        true,
                    ));
                    cx.notify();
                });
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("files-panel").is_some());
        assert!(
            cx.update(|_window, cx| view.read(cx).state.read(cx).repo_files().total_files()) == 2
        );
        let header = cx
            .debug_bounds("files-header")
            .expect("files header renders");
        let filter = cx
            .debug_bounds("files-filter")
            .expect("files filter renders");
        assert_eq!(header.size.height, px(crate::theme::PANEL_HEADER_HEIGHT));
        assert_eq!(filter.size.height, px(crate::theme::PANEL_SUBHEADER_HEIGHT));
    }

    #[gpui::test]
    fn the_tree_has_no_list_border_and_the_active_row_is_stable_across_focus(
        cx: &mut TestAppContext,
    ) {
        let (view, mut cx) = open_view(cx);
        cx.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.state.update(cx, |state, cx| {
                    state.set_repo_files_for_test(RepoFilesSnapshot::new(
                        "favetto",
                        "/code/favetto",
                        vec!["README.md".into(), "src/lib.rs".into()],
                        false,
                    ));
                    cx.notify();
                });
                cx.notify();
            });
        });
        cx.run_until_parked();

        let tree = cx.debug_bounds("files-tree").expect("files tree renders");
        let row = cx
            .debug_bounds("files-row-0")
            .expect("selected row renders");
        assert_eq!(row.size.height, px(FILES_ROW_HEIGHT));
        assert_eq!(
            row.origin.x, tree.origin.x,
            "the tree must not inset its rows with a focus border"
        );
        assert_eq!(
            row.origin.y, tree.origin.y,
            "the tree must not draw a border above its rows"
        );
        assert!(row.size.width <= tree.size.width);

        cx.update(|window, cx| {
            view.read(cx).focus_tree(window);
        });
        cx.run_until_parked();
        assert!(cx.update(|window, cx| view.read(cx).tree_focused(window, cx)));
        let focused_row = cx.debug_bounds("files-row-0").expect("focused row renders");
        assert_eq!(focused_row, row, "focus must not shift the active row");

        cx.update(|window, cx| {
            let refresh = view.read(cx).refresh_focus.clone();
            window.focus(&refresh);
        });
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| view.read(cx).tree_focused(window, cx)));
        let unfocused_row = cx
            .debug_bounds("files-row-0")
            .expect("unfocused row renders");
        assert_eq!(unfocused_row, row, "blur must not shift the active row");
    }
}
