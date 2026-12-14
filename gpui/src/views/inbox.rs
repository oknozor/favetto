//! Inbox: what needs you now, and every run.
//!
//! The merged surface keeps the urgency queue pinned above the full run
//! history. `Needs you` stays oldest-first (a fair queue), while the history is
//! the complete `tasks.list` window, newest first, with fuzzy search, the five
//! status segments and cancel/retry/dismiss actions. A task that is already in
//! the queue is omitted from the history below it, so a run is rendered once.
//!
//! The aggregation lives in [`crate::inbox`] and [`crate::tasks`] (pure and
//! unit-tested); this file only renders it. The scroll handle is owned by the
//! view and persists across refreshes, so a live update never yanks the reader
//! back to the top (docs §2, Working Memory).
//!
//! Keyboard is owned by the shell (`↑`/`↓`, Home/End, PageUp/PageDown, `Enter`,
//! `c`, `r`, `/`, `[`, `]`, `d`); rows, segments and the Needs you lens are
//! clickable for the same actions (docs §1, Fitts's Law).

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, Context, Div, Entity, FocusHandle, Hsla,
    IntoElement, Render, ScrollHandle, ScrollStrategy, Stateful, UniformListScrollHandle, Window,
};
use uuid::Uuid;

use crate::components;
use crate::inbox::{self, InboxKey, NeedsRow, StatusKind};
use crate::launch::{self, LaunchFailure};
use crate::routes::Route;
use crate::state::{ClientState, SnapshotStatus};
use crate::tasks::{TaskFilter, TaskList, TaskRow};
use crate::text_element::state_text_element;
use crate::text_input::TextTarget;
use crate::theme::Theme;

/// Fixed height of one virtualized history row (36 px target + 2 px separator).
const TASK_ROW_HEIGHT: f32 = 38.0;

/// The live values the toolbar renders, bundled to keep the render helper small.
#[derive(Clone, Copy)]
struct Controls<'a> {
    list: &'a TaskList,
    needs_count: usize,
    query: &'a str,
    active: bool,
    filter: TaskFilter,
    lens: bool,
}

/// The merged Inbox surface.
pub struct InboxView {
    state: Entity<ClientState>,
    /// Persisted across renders so live updates keep the history scroll.
    scroll: UniformListScrollHandle,
    /// Kept while the Needs you queue has its own bounded scroll area.
    needs_scroll: ScrollHandle,
    /// The row that was last scrolled into view, so keyboard navigation keeps
    /// the highlight visible without fighting a manual scroll.
    scrolled_to: Option<Uuid>,
    retry_focus: FocusHandle,
    reset_focus: FocusHandle,
    error_copy_focus: FocusHandle,
    search_clear_focus: FocusHandle,
    launch_dismiss_focus: FocusHandle,
    lens_focus: FocusHandle,
}

impl InboxView {
    pub fn new(state: Entity<ClientState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_this, _state, cx| cx.notify()).detach();
        Self {
            state,
            scroll: UniformListScrollHandle::new(),
            needs_scroll: ScrollHandle::new(),
            scrolled_to: None,
            retry_focus: cx.focus_handle().tab_index(20).tab_stop(true),
            reset_focus: cx.focus_handle().tab_index(21).tab_stop(true),
            error_copy_focus: cx.focus_handle().tab_index(22).tab_stop(true),
            search_clear_focus: cx.focus_handle().tab_index(23).tab_stop(true),
            launch_dismiss_focus: cx.focus_handle().tab_index(24).tab_stop(true),
            lens_focus: cx.focus_handle().tab_index(25).tab_stop(true),
        }
    }

    fn header(&self, theme: &Theme) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme.spacing.s3))
            .px(px(theme.spacing.s4))
            .py(px(theme.spacing.s3))
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(components::section_label(theme, "INBOX"))
                    .child(
                        div()
                            .text_size(px(theme.font.lg))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.colors.text)
                            .child("What needs you now, and every run"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(components::keycap(theme, "↑↓"))
                    .child(hint(theme, "move"))
                    .child(components::keycap(theme, "↵"))
                    .child(hint(theme, "open"))
                    .child(components::keycap(theme, "c"))
                    .child(hint(theme, "cancel"))
                    .child(components::keycap(theme, "r"))
                    .child(hint(theme, "retry"))
                    .child(components::keycap(theme, "d"))
                    .child(hint(theme, "dismiss")),
            )
    }

    /// The search field is a real text element: the shell keeps keyboard focus
    /// so list shortcuts stay live, `/` activates search, and the shared
    /// `TextInput` buffer paints the caret/selection and handles IME.
    fn search_field(
        &self,
        theme: &Theme,
        query: &str,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let clear = (!query.is_empty()).then(|| {
            let state = self.state.clone();
            components::with_focus(
                div()
                    .id("inbox-search-clear")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(theme.controls.min))
                    .px(px(theme.spacing.s2))
                    .rounded(px(theme.radii.r4))
                    .text_color(theme.colors.muted)
                    .cursor_pointer()
                    .track_focus(&self.search_clear_focus)
                    .hover(|style| style.bg(theme.colors.bg))
                    .child("Clear")
                    .on_click(cx.listener(move |_this, _event, _window, cx| {
                        state.update(cx, |state, cx| {
                            state.clear_tasks_search();
                            cx.notify();
                        });
                        cx.stop_propagation();
                    })),
                theme,
            )
        });

        div()
            .id("inbox-search")
            .flex()
            .items_center()
            .gap(px(theme.spacing.s2))
            .flex_1()
            .min_w_0()
            .h(px(36.0))
            .px(px(theme.spacing.s3))
            .rounded(px(theme.radii.r8))
            .border_1()
            .border_color(if active {
                theme.colors.accent
            } else {
                theme.colors.border
            })
            .bg(theme.colors.surface)
            .cursor_text()
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.activate_tasks_search();
                    cx.notify();
                });
            }))
            .child(
                div()
                    .text_color(if active {
                        theme.colors.accent
                    } else {
                        theme.colors.muted
                    })
                    .text_size(px(theme.font.base))
                    .child("⌕"),
            )
            .child(
                div().flex_1().min_w_0().text_size(px(theme.font.sm)).child(
                    state_text_element(&self.state, TextTarget::TasksSearch, theme, cx)
                        .placeholder("Search task names…"),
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
            ))
    }

    /// The five segments are one bounded control: a single dimension, with a
    /// count per segment, not a filter maze (docs §2, Hick's Law).
    fn filter_control(
        &self,
        theme: &Theme,
        list: &TaskList,
        active: TaskFilter,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut control = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .h(px(32.0))
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(theme.colors.border)
            .overflow_hidden();

        for (index, filter) in TaskFilter::ALL.iter().enumerate() {
            let selected = *filter == active;
            let filter = *filter;
            let count = list.counts[index];
            let state = self.state.clone();
            control = control.child(
                div()
                    .id(("inbox-filter", index))
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s1))
                    .h_full()
                    .px(px(theme.spacing.s2))
                    .when(index > 0, |segment| {
                        segment.border_l_1().border_color(theme.colors.border)
                    })
                    .text_size(px(theme.font.xs))
                    .text_color(if selected {
                        theme.colors.accent
                    } else {
                        theme.colors.muted
                    })
                    .when(selected, |segment| {
                        segment.bg(Hsla::from(theme.colors.accent).opacity(0.16))
                    })
                    .when(!selected, |segment| {
                        segment.hover(|style| style.bg(theme.colors.surface))
                    })
                    .cursor_pointer()
                    .when(selected, |segment| segment.child("✓"))
                    .child(filter.label())
                    .child(
                        div()
                            .min_w(px(14.0))
                            .text_center()
                            .text_color(if selected {
                                theme.colors.accent
                            } else {
                                theme.colors.muted
                            })
                            .child(count.to_string()),
                    )
                    .on_click(cx.listener(move |_this, _event, _window, cx| {
                        state.update(cx, |state, cx| {
                            state.set_tasks_filter(filter);
                            cx.notify();
                        });
                    })),
            );
        }
        control
    }

    /// A lens that isolates the pinned urgency queue without hiding the
    /// history controls. It is a separate control from the five status
    /// segments because "needs a human" is not one of the daemon's statuses.
    fn needs_lens_control(
        &self,
        theme: &Theme,
        count: usize,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = self.state.clone();
        components::with_focus(
            div()
                .id("inbox-needs-lens")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s1))
                .flex_shrink_0()
                .h(px(32.0))
                .px(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(if active {
                    theme.colors.warning
                } else {
                    theme.colors.border
                })
                .text_size(px(theme.font.xs))
                .text_color(if active {
                    theme.colors.warning
                } else {
                    theme.colors.muted
                })
                .when(active, |lens| {
                    lens.bg(Hsla::from(theme.colors.warning).opacity(0.12))
                })
                .when(!active, |lens| {
                    lens.hover(|style| style.bg(theme.colors.surface))
                })
                .cursor_pointer()
                .track_focus(&self.lens_focus)
                .when(active, |lens| lens.child("✓"))
                .child("Needs you")
                .child(div().min_w(px(14.0)).text_center().child(count.to_string()))
                .on_click(cx.listener(move |_this, _event, _window, cx| {
                    state.update(cx, |state, cx| {
                        state.toggle_needs_lens();
                        cx.notify();
                    });
                })),
            theme,
        )
    }

    fn controls(&self, theme: &Theme, controls: Controls<'_>, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(theme.spacing.s3))
            .px(px(theme.spacing.s4))
            .py(px(theme.spacing.s2))
            .border_b_1()
            .border_color(theme.colors.border)
            .child(self.search_field(theme, controls.query, controls.active, cx))
            .child(self.needs_lens_control(theme, controls.needs_count, controls.lens, cx))
            .child(div().flex_shrink_0().child(components::keycap(theme, "[")))
            .child(self.filter_control(theme, controls.list, controls.filter, cx))
            .child(div().flex_shrink_0().child(components::keycap(theme, "]")))
    }

    fn retry_button(&self, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        components::with_focus(
            div()
                .id("inbox-retry")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .h(px(theme.controls.primary))
                .px(px(theme.spacing.s3))
                .rounded(px(theme.radii.r8))
                .bg(Hsla::from(theme.colors.accent).opacity(0.16))
                .text_color(theme.colors.accent)
                .text_size(px(theme.font.sm))
                .cursor_pointer()
                .track_focus(&self.retry_focus)
                .child("Retry")
                .child(components::keycap(theme, "F5"))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.refresh_snapshot();
                        cx.notify();
                    });
                })),
            theme,
        )
    }

    fn error_copy_button(
        &self,
        theme: &Theme,
        message: &str,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let message = message.to_string();
        components::copy_button(theme, id, "Copy error", &self.error_copy_focus).on_click(
            cx.listener(move |this, _event, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.copy_text(message.clone(), cx);
                    cx.notify();
                });
            }),
        )
    }

    fn loading_body(&self, theme: &Theme) -> Div {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s2))
            .p(px(theme.spacing.s4))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(components::section_label(theme, "ALL RUNS"))
                    .child(hint(theme, "Loading…")),
            )
            .children((0..7).map(|index| skeleton_row(theme, 120.0 + index as f32 * 26.0)))
    }

    fn error_body(&self, theme: &Theme, message: &str, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .min_h_0()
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
                    .border_color(Hsla::from(theme.colors.danger).opacity(0.35))
                    .bg(Hsla::from(theme.colors.danger).opacity(0.12))
                    .text_color(theme.colors.danger)
                    .text_size(px(theme.font.xl))
                    .child("⚠"),
            )
            .child(components::section_label(theme, "INBOX"))
            .child(
                div()
                    .text_size(px(theme.font.lg))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.colors.text)
                    .child("The inbox could not load"),
            )
            .child(
                div()
                    .max_w(px(520.0))
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.muted)
                    .text_center()
                    .child(message.to_string()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(self.error_copy_button(theme, message, "inbox-error-copy", cx))
                    .child(self.retry_button(theme, cx)),
            )
            .child(
                div()
                    .max_w(px(480.0))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .text_center()
                    .child(
                        "Check that the daemon is running and the token is readable; F5 retries without leaving the surface.",
                    ),
            )
    }

    fn error_banner(&self, theme: &Theme, message: &str, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(theme.spacing.s3))
            .px(px(theme.spacing.s3))
            .py(px(theme.spacing.s2))
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(Hsla::from(theme.colors.danger).opacity(0.45))
            .bg(Hsla::from(theme.colors.danger).opacity(0.10))
            .child(
                div()
                    .text_color(theme.colors.danger)
                    .text_size(px(theme.font.xs))
                    .child("⚠"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.text)
                    .child(format!("Refresh failed: {message}")),
            )
            .child(self.error_copy_button(theme, message, "inbox-error-copy-banner", cx))
            .child(self.retry_button(theme, cx))
    }

    /// A persistent warning derived from the task rows, not a toast: a succeeded
    /// parent whose spawned work never launched stays visible across refreshes.
    /// The user can acknowledge it with the header's Dismiss control (or `d`);
    /// the dismissal is process-local and keyed by `(task id, attempt)`.
    fn launch_banner(
        &self,
        theme: &Theme,
        failures: &[LaunchFailure],
        cx: &mut Context<Self>,
    ) -> Div {
        let lines = launch::banner_lines(failures);
        let dismiss_failures = failures.to_vec();
        let dismiss = components::with_focus(
            div()
                .id("inbox-launch-dismiss")
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .h(px(theme.controls.primary))
                .px(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.launch_dismiss_focus)
                .child(components::keycap(theme, "d"))
                .child("Dismiss")
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        if state.dismiss_launch_failures(&dismiss_failures) {
                            cx.notify();
                        }
                    });
                })),
            theme,
        );
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .px(px(theme.spacing.s3))
            .py(px(theme.spacing.s2))
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(Hsla::from(theme.colors.danger).opacity(0.45))
            .bg(Hsla::from(theme.colors.danger).opacity(0.10))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(
                        div()
                            .text_color(theme.colors.danger)
                            .text_size(px(theme.font.xs))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("SPAWN FAILED"),
                    )
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child("the parent succeeded, but its spawned work did not start"),
                    )
                    .child(div().flex_1())
                    .child(dismiss),
            )
            .children(lines.into_iter().map(|line| {
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.text)
                    .child(line)
            }))
    }

    fn filtered_empty(
        &self,
        theme: &Theme,
        list: &TaskList,
        query: &str,
        filter: TaskFilter,
        cx: &mut Context<Self>,
    ) -> Div {
        let reason = if query.trim().is_empty() {
            format!("No run is {}.", filter.label().to_lowercase())
        } else {
            format!("No run matches \"{query}\" in this filter.")
        };
        let reset = components::with_focus(
            div()
                .id("inbox-reset")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .h(px(theme.controls.primary))
                .px(px(theme.spacing.s3))
                .rounded(px(theme.radii.r8))
                .bg(Hsla::from(theme.colors.accent).opacity(0.16))
                .text_color(theme.colors.accent)
                .text_size(px(theme.font.sm))
                .cursor_pointer()
                .track_focus(&self.reset_focus)
                .child("Clear search and filters")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.reset_tasks_filters();
                        cx.notify();
                    });
                })),
            theme,
        );

        div()
            .flex_1()
            .min_h_0()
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
                    .child("⌕"),
            )
            .child(components::section_label(theme, "NO MATCHES"))
            .child(
                div()
                    .text_size(px(theme.font.lg))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.colors.text)
                    .child(reason),
            )
            .child(
                div()
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.muted)
                    .child(format!(
                        "{} run{} in the list; {} match the search.",
                        list.total,
                        if list.total == 1 { "" } else { "s" },
                        list.matched
                    )),
            )
            .child(reset)
            .child(hint(theme, "Esc clears the search"))
    }

    fn needs_section(
        &self,
        theme: &Theme,
        rows: &[NeedsRow],
        selected: Option<&InboxKey>,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut section = div().flex().flex_col().gap(px(theme.spacing.s2)).child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .child(components::section_label(theme, "NEEDS YOU"))
                .when(!rows.is_empty(), |header| {
                    header.child(count_pill(theme, rows.len(), theme.colors.warning))
                })
                .child(div().flex_1())
                .when(!rows.is_empty(), |header| {
                    header.child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child("oldest first"),
                    )
                }),
        );

        if rows.is_empty() {
            section = section.child(all_clear(theme));
        } else {
            for (index, row) in rows.iter().enumerate() {
                section = section.child(self.needs_row(
                    theme,
                    index,
                    row,
                    selected.is_some_and(|selected| selected == &row.key),
                    cx,
                ));
            }
        }
        section
    }

    fn needs_row(
        &self,
        theme: &Theme,
        index: usize,
        row: &NeedsRow,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let status_color = status_color(theme, row.status);
        let awaiting = row.status == StatusKind::AwaitingInput;
        // Von Restorff: awaiting rows carry the accent stripe + icon; failures
        // use the danger stripe. The label always accompanies the color.
        let stripe = if awaiting {
            theme.colors.accent
        } else if row.status == StatusKind::Failed {
            theme.colors.danger
        } else {
            theme.colors.muted
        };
        let elapsed = inbox::elapsed_since(row.since, favetto_wire::Timestamp::now());
        let click_key = row.key.clone();

        div()
            .id(("inbox-need", index))
            .flex()
            .items_start()
            .gap(px(theme.spacing.s3))
            .w_full()
            .min_h(px(44.0))
            .p(px(theme.spacing.s3))
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(if selected {
                theme.colors.accent
            } else {
                theme.colors.border
            })
            .bg(if selected {
                Hsla::from(theme.colors.accent).opacity(0.10)
            } else {
                Hsla::from(theme.colors.surface)
            })
            .when(!selected, |card| {
                card.hover(|style| style.bg(Hsla::from(theme.colors.accent).opacity(0.06)))
            })
            .cursor_pointer()
            .child(div().w(px(3.0)).h(px(32.0)).rounded(px(2.0)).bg(stripe))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme.spacing.s2))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.0))
                                    .text_size(px(theme.font.xs))
                                    .text_color(status_color)
                                    .child(row.status.icon())
                                    .child(row.status.label()),
                            )
                            .child(
                                div()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(theme.font.sm))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme.colors.text)
                                    .child(row.task_name.clone()),
                            )
                            .child(div().flex_1())
                            .when_some(row.agent.clone(), |line, agent| {
                                line.child(meta_chip(theme, format!("agent {agent}")))
                            })
                            .when_some(row.attempt, |line, attempt| {
                                line.child(meta_chip(theme, format!("attempt {attempt}")))
                            })
                            .child(
                                div()
                                    .text_size(px(theme.font.xs))
                                    .text_color(theme.colors.muted)
                                    .child(elapsed),
                            ),
                    )
                    .when_some(row.session_title.clone(), |body, title| {
                        body.child(
                            div()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(theme.font.xs))
                                .text_color(theme.colors.muted)
                                .child(title),
                        )
                    })
                    .when_some(row.detail.clone(), |body, detail| {
                        body.child(
                            div()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(theme.font.xs))
                                .text_color(if row.detail_is_permission {
                                    theme.colors.warning
                                } else {
                                    theme.colors.muted
                                })
                                .child(detail),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                let key = click_key.clone();
                this.state.update(cx, |state, cx| {
                    state.select_inbox_row(key);
                    state.open_inbox_selected();
                    cx.notify();
                });
            }))
    }

    fn history_list(
        &self,
        theme: &Theme,
        rows: &std::rc::Rc<Vec<TaskRow>>,
        selected: Option<Uuid>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list_rows = rows.clone();
        let view = cx.entity();
        let list_theme = *theme;
        uniform_list("inbox-history", rows.len(), move |range, _window, _cx| {
            range
                .filter_map(|index| {
                    let row = list_rows.get(index)?;
                    let is_selected = selected == Some(row.id);
                    let view = view.clone();
                    let task_id = row.id;
                    Some(
                        div()
                            .h(px(TASK_ROW_HEIGHT))
                            .px(px(list_theme.spacing.s2))
                            .py(px(1.0))
                            .child(task_row(
                                &list_theme,
                                index,
                                row,
                                is_selected,
                                move |_event, _window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.state.update(cx, |state, cx| {
                                            state.select_inbox_row(InboxKey::Task(task_id));
                                            state.deactivate_tasks_search();
                                            state.open_task(task_id);
                                            cx.notify();
                                        });
                                    });
                                },
                            ))
                            .into_any_element(),
                    )
                })
                .collect()
        })
        .track_scroll(self.scroll.clone())
        .flex_1()
        .min_h_0()
        .into_any_element()
    }
}

impl Render for InboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.state.read(cx).theme(window.appearance());
        let (rows, list, history, status, query, search_active, filter, lens, launch_failures) = {
            let state = self.state.read(cx);
            (
                state.inbox_rows(),
                state.task_list(),
                state.inbox_history(),
                state.snapshot_status().clone(),
                state.tasks_query().to_string(),
                state.is_tasks_search_active(),
                state.tasks_filter(),
                state.needs_lens(),
                state.launch_failures(),
            )
        };
        let has_data = self.state.read(cx).has_snapshot_data();
        let selected = self.state.read(cx).selected_inbox_key();
        let selected_task = selected.as_ref().and_then(InboxKey::task_id);
        let filtered_mode = !query.trim().is_empty() || filter != TaskFilter::All;

        // Keep keyboard selection visible: Home/End and PageUp/PageDown can
        // move the highlight far past the viewport. Non-strict scrolling means
        // a row that is already visible never shifts the list.
        if !lens && selected_task != self.scrolled_to {
            if let Some(index) =
                selected_task.and_then(|id| history.iter().position(|r| r.id == id))
            {
                self.scroll.scroll_to_item(index, ScrollStrategy::Center);
            }
            self.scrolled_to = selected_task;
        }

        if matches!(&status, SnapshotStatus::Loading) && !has_data {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .bg(theme.colors.bg)
                .child(self.header(theme))
                .child(self.controls(
                    theme,
                    Controls {
                        list: &list,
                        needs_count: rows.needs.len(),
                        query: &query,
                        active: search_active,
                        filter,
                        lens,
                    },
                    cx,
                ))
                .child(self.loading_body(theme));
        }

        if let SnapshotStatus::Failed { message } = &status {
            if !has_data {
                return div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .bg(theme.colors.bg)
                    .child(self.header(theme))
                    .child(self.controls(
                        theme,
                        Controls {
                            list: &list,
                            needs_count: rows.needs.len(),
                            query: &query,
                            active: search_active,
                            filter,
                            lens,
                        },
                        cx,
                    ))
                    .child(self.error_body(theme, message, cx));
            }
        }

        let mut banners = div()
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s2))
            .p(px(theme.spacing.s3));
        let mut has_banner = false;
        if let SnapshotStatus::Failed { message } = &status {
            banners = banners.child(self.error_banner(theme, message, cx));
            has_banner = true;
        }
        if !launch_failures.is_empty() {
            banners = banners.child(self.launch_banner(theme, &launch_failures, cx));
            has_banner = true;
        }

        let mut body = div().flex().flex_col().flex_1().min_h_0();
        if has_banner {
            body = body.child(banners);
        }

        if lens {
            let needs = self.needs_section(theme, &rows.needs, selected.as_ref(), cx);
            body = body.child(
                div()
                    .id("inbox-needs-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.needs_scroll)
                    .p(px(theme.spacing.s4))
                    .child(needs),
            );
        } else if filtered_mode {
            if list.is_truly_empty() {
                body = body.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(components::empty_state(
                            theme,
                            Route::Inbox.icon(),
                            "ALL RUNS",
                            "No runs yet",
                            "Every run the daemon starts appears here with its status, agent, attempt and elapsed time. Start a task from the Catalog (g c) and it lands here, live.",
                            "Start a task from the Catalog (g c)",
                        )),
                );
            } else if list.is_filtered_empty() {
                body = body.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(self.filtered_empty(theme, &list, &query, filter, cx)),
                );
            } else {
                body = body
                    .child(history_header(theme, history.len(), list.total))
                    .child(self.history_list(theme, &history, selected_task, cx));
            }
        } else if list.is_truly_empty() && rows.needs.is_empty() {
            body = body.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(components::empty_state(
                        theme,
                        Route::Inbox.icon(),
                        "ALL RUNS",
                        "No runs yet",
                        "Nothing is blocked or failing. Every run the daemon starts appears here; start a task from the Catalog (g c) and it lands here, live.",
                        "Start a task from the Catalog (g c)",
                    )),
            );
        } else {
            let needs = self.needs_section(theme, &rows.needs, selected.as_ref(), cx);
            body = body.child(
                div()
                    .id("inbox-needs-scroll")
                    .flex_shrink_0()
                    .max_h(px(340.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.needs_scroll)
                    .p(px(theme.spacing.s4))
                    .child(needs),
            );
            if history.is_empty() {
                body = body.child(
                    div()
                        .px(px(theme.spacing.s4))
                        .py(px(theme.spacing.s3))
                        .text_size(px(theme.font.sm))
                        .text_color(theme.colors.muted)
                        .child("No other runs yet."),
                );
            } else {
                body = body
                    .child(history_header(theme, history.len(), list.total))
                    .child(self.history_list(theme, &history, selected_task, cx));
            }
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.bg)
            .child(self.header(theme))
            .child(self.controls(
                theme,
                Controls {
                    list: &list,
                    needs_count: rows.needs.len(),
                    query: &query,
                    active: search_active,
                    filter,
                    lens,
                },
                cx,
            ))
            .child(body)
    }
}

/// The heading above the history list, with the count and ordering promise.
fn history_header(theme: &Theme, shown: usize, total: usize) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(theme.spacing.s2))
        .px(px(theme.spacing.s4))
        .py(px(theme.spacing.s2))
        .child(components::section_label(theme, "RUN HISTORY"))
        .child(hint(
            theme,
            &format!("{shown} shown of {total} · newest first"),
        ))
        .child(div().flex_1())
        .child(hint(theme, "selected row highlights; ↵ opens"))
}

/// One task row. Shared by the filtered list and the unfiltered history, so
/// both paint exactly the same target and status cluster.
fn task_row(
    theme: &Theme,
    index: usize,
    row: &TaskRow,
    selected: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let awaiting = row.status == favetto_wire::model::TaskStatus::AwaitingInput;
    let failed = row.status == favetto_wire::model::TaskStatus::Failed;
    let status = row.status_kind();
    let color = status_color(theme, status);
    let stripe = if awaiting {
        theme.colors.accent
    } else if failed {
        theme.colors.danger
    } else {
        theme.colors.border
    };

    div()
        .id(("inbox-history-row", index))
        .flex()
        .items_center()
        .gap(px(theme.spacing.s3))
        .w_full()
        .h(px(TASK_ROW_HEIGHT - 2.0))
        .py(px(theme.spacing.s1))
        .rounded(px(theme.radii.r4))
        .border_1()
        .border_color(if selected {
            Hsla::from(theme.colors.accent)
        } else if awaiting {
            Hsla::from(theme.colors.accent).opacity(0.45)
        } else {
            Hsla::from(theme.colors.bg)
        })
        .bg(if selected {
            Hsla::from(theme.colors.accent).opacity(0.10)
        } else if awaiting {
            Hsla::from(theme.colors.accent).opacity(0.06)
        } else {
            Hsla::from(theme.colors.bg)
        })
        .when(!selected, |line| {
            line.hover(|style| style.bg(Hsla::from(theme.colors.accent).opacity(0.05)))
        })
        .cursor_pointer()
        // Von Restorff: awaiting rows carry the accent stripe + icon; the
        // label always accompanies the color (docs §2/§3).
        .child(
            div()
                .w(px(3.0))
                .h(px(22.0))
                .flex_shrink_0()
                .rounded(px(2.0))
                .bg(stripe),
        )
        .child(
            div()
                .w(px(108.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(2.0))
                .text_size(px(theme.font.xs))
                .text_color(color)
                .child(components::animated_icon(
                    status.icon(),
                    status == StatusKind::Running,
                    color,
                    theme.font.xs,
                    components::motion_id("inbox-spinner", row.id),
                ))
                .child(status.label()),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(theme.font.sm))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.colors.text)
                .child(row.name.clone()),
        )
        .when_some(row.session_title.clone(), |line, title| {
            line.child(meta_chip(theme, title))
        })
        .when_some(row.repo.clone(), |line, repo| {
            line.child(meta_chip(theme, format!("repo:{repo}")))
        })
        .when_some(row.agent.clone(), |line, agent| {
            line.child(meta_chip(theme, format!("agent {agent}")))
        })
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .child(format!("attempt {}", row.attempt)),
        )
        .child(
            div()
                .w(px(58.0))
                .flex_shrink_0()
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .child(inbox::format_duration(row.duration)),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .child(inbox::format_cost(row.cost.as_ref()).unwrap_or_else(|| "—".to_string())),
        )
        .on_click(on_click)
}

fn hint(theme: &Theme, text: &str) -> Div {
    div()
        .text_size(px(theme.font.xs))
        .text_color(theme.colors.muted)
        .child(text.to_string())
}

fn meta_chip(theme: &Theme, label: String) -> Div {
    // Agent and repo strings come from the daemon and are arbitrary text; cap
    // and truncate them so one long value cannot widen the whole row.
    div()
        .flex_shrink()
        .min_w(px(0.0))
        .max_w(px(150.0))
        .truncate()
        .px(px(theme.spacing.s1 + 2.0))
        .py(px(1.0))
        .rounded(px(theme.radii.r4))
        .border_1()
        .border_color(theme.colors.border)
        .bg(theme.colors.bg)
        .text_size(px(theme.font.xs))
        .text_color(theme.colors.muted)
        .child(label)
}

fn count_pill(theme: &Theme, count: usize, color: gpui::Rgba) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .min_w(px(20.0))
        .h(px(18.0))
        .px(px(theme.spacing.s1))
        .rounded(px(theme.radii.r12))
        .border_1()
        .border_color(color)
        .text_color(color)
        .text_size(px(theme.font.xs))
        .child(count.to_string())
}

/// The calm "nothing blocked" line shown above the history.
fn all_clear(theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(theme.spacing.s2))
        .px(px(theme.spacing.s2))
        .py(px(theme.spacing.s3))
        .child(
            div()
                .text_color(theme.colors.success)
                .text_size(px(theme.font.sm))
                .child("✓"),
        )
        .child(
            div()
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .child("Nothing is waiting on you."),
        )
        .child(
            div()
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .child("New permission requests appear here without a refresh."),
        )
}

/// A static first-fetch placeholder row. No motion: the skeleton must not fight
/// the OS "reduce motion" setting (docs §3, accessibility).
fn skeleton_row(theme: &Theme, width: f32) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(theme.spacing.s3))
        .h(px(36.0))
        .px(px(theme.spacing.s3))
        .rounded(px(theme.radii.r4))
        .border_1()
        .border_color(theme.colors.border)
        .bg(theme.colors.surface)
        .child(
            div()
                .w(px(3.0))
                .h(px(22.0))
                .rounded(px(2.0))
                .bg(theme.colors.border),
        )
        .child(
            div()
                .w(px(90.0))
                .h(px(10.0))
                .rounded(px(theme.radii.r4))
                .bg(theme.colors.border),
        )
        .child(
            div()
                .w(px(width))
                .h(px(10.0))
                .rounded(px(theme.radii.r4))
                .bg(theme.colors.border),
        )
}

/// The semantic color for a status. The label + icon always render beside it.
fn status_color(theme: &Theme, status: StatusKind) -> gpui::Rgba {
    match status {
        StatusKind::AwaitingInput => theme.colors.warning,
        StatusKind::Failed => theme.colors.danger,
        StatusKind::Running => theme.colors.accent,
        StatusKind::Succeeded => theme.colors.success,
        StatusKind::Pending | StatusKind::Cancelled | StatusKind::Neutral => theme.colors.muted,
    }
}
