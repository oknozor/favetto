//! The free-standing Agent surface: a task-free conversation in the active
//! repository's main checkout.
//!
//! The structured conversation itself is [`crate::views::conversation`], shared
//! with the task detail. This view owns only the task-free header: the agent
//! picker, the optional pre-start model override, the frozen cwd, the session
//! lifecycle and the New/Interrupt/Close controls.

use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;

use favetto_wire::Timestamp;
use gpui::{
    div, prelude::*, px, AnyElement, App, Bounds, Context, Div, Entity, FocusHandle, Hsla,
    IntoElement, MouseButton, Pixels, Point, Render, ScrollHandle, Stateful, Window,
};

use crate::actions::{
    SessionSelectCancel, SessionSelectConfirm, SessionSelectDown, SessionSelectEnd,
    SessionSelectHome, SessionSelectOpen, SessionSelectUp,
};
use crate::agent::{AgentModelSelection, AgentProviderCatalog};
use crate::components;
use crate::detail;
use crate::layout::{clamp_session_panel_width, container_query, LayoutMode};
use crate::resize::{ResizeDrag, ResizePreview, ResizeStart};
use crate::routes::Route;
use crate::session_menu::{SessionMenuGroup, SessionMenuRow, SessionMenuState};
use crate::state::ClientState;
use crate::text_element::state_text_element;
use crate::text_input::TextTarget;
use crate::theme::{
    Theme, RESIZE_HANDLE, SESSION_PANEL_MIN_WIDTH, SESSION_PANEL_WIDTH, SIDEBAR_WIDTH,
};
use crate::views::conversation::{
    ConversationPanel, SESSION_SELECT_MAX_HEIGHT, SESSION_SELECT_WIDTH,
};
use crate::workspace::{DockSide, PanelSizing, Size, WorkspaceGeometry};

fn workspace_size(window: &Window) -> Size {
    window.viewport_size().into()
}

/// The Agent surface view.
pub struct AgentView {
    state: Entity<ClientState>,
    conversation: Entity<ConversationPanel>,
    start_focus: FocusHandle,
    new_focus: FocusHandle,
    sessions_focus: FocusHandle,
    interrupt_focus: FocusHandle,
    close_focus: FocusHandle,
    panel_focus: FocusHandle,
    panel_retry_focus: FocusHandle,
    panel_search_clear_focus: FocusHandle,
    panel_rows: components::FocusRegistry,
    panel_scroll: ScrollHandle,
    panel_width: f32,
    panel_resize: Option<ResizeStart>,
    model_focus: FocusHandle,
    model_anchor: Rc<Cell<Option<Point<Pixels>>>>,
    surface_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl AgentView {
    pub fn new(state: Entity<ClientState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let conversation = cx.new(|cx| ConversationPanel::new(state.clone(), cx));
        cx.observe(&state, |_this, _state, cx| cx.notify()).detach();
        let docked = WorkspaceGeometry::new(workspace_size(window))
            .with_left(PanelSizing::new(
                SESSION_PANEL_WIDTH,
                SESSION_PANEL_MIN_WIDTH,
                f32::MAX,
            ))
            .dock_or_drawer(DockSide::Left, SESSION_PANEL_WIDTH)
            .is_docked();
        state.update(cx, |state, _cx| {
            state.set_agent_sessions_panel_open(docked);
        });
        Self {
            state,
            conversation,
            start_focus: cx.focus_handle().tab_index(40).tab_stop(true),
            new_focus: cx.focus_handle().tab_index(41).tab_stop(true),
            sessions_focus: cx.focus_handle().tab_index(44).tab_stop(true),
            interrupt_focus: cx.focus_handle().tab_index(42).tab_stop(true),
            close_focus: cx.focus_handle().tab_index(43).tab_stop(true),
            panel_focus: cx.focus_handle().tab_index(39).tab_stop(true),
            panel_retry_focus: cx.focus_handle().tab_index(45).tab_stop(true),
            panel_search_clear_focus: cx.focus_handle().tab_index(47).tab_stop(true),
            panel_rows: components::FocusRegistry::default(),
            panel_scroll: ScrollHandle::new(),
            panel_width: SESSION_PANEL_WIDTH,
            panel_resize: None,
            model_focus: cx.focus_handle().tab_index(46).tab_stop(true),
            model_anchor: Rc::new(Cell::new(None)),
            surface_bounds: Rc::new(Cell::new(None)),
        }
    }

    /// Whether the panel or one of its rows owns keyboard focus.
    pub fn session_panel_focused(&self, window: &Window, cx: &App) -> bool {
        self.panel_focus.contains_focused(window, cx)
            || self.panel_rows.contains_focused(window, cx)
    }

    /// Return focus to the Sessions toggle after dismissing the drawer.
    pub fn focus_sessions_button(&self, window: &mut Window) {
        window.focus(&self.sessions_focus);
    }

    #[allow(clippy::too_many_arguments)]
    fn button(
        &self,
        theme: &Theme,
        id: &'static str,
        label: &'static str,
        danger: bool,
        enabled: bool,
        spinning: bool,
        focus: &FocusHandle,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> Stateful<Div> {
        let color = if danger {
            theme.colors.danger
        } else {
            theme.colors.text
        };
        let spinner = components::animated_icon(
            "◐",
            spinning,
            theme.colors.accent,
            theme.font.xs,
            components::motion_id("agent-action-spinner", id),
        );
        components::with_focus(
            div()
                .id(id)
                .flex_shrink_0()
                .flex()
                .items_center()
                .h(px(theme.controls.min))
                .gap(px(theme.spacing.s1))
                .px(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(if danger {
                    Hsla::from(theme.colors.danger).opacity(0.45)
                } else {
                    Hsla::from(theme.colors.border)
                })
                .text_size(px(theme.font.xs))
                .when(enabled, |button| {
                    button
                        .text_color(color)
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.colors.bg))
                        .track_focus(focus)
                        .on_click(on_click)
                })
                .when(!enabled, |button| {
                    button
                        .text_color(theme.colors.muted)
                        .opacity(0.55)
                        .cursor_default()
                })
                .when(spinning, |button| button.child(spinner))
                .child(label),
            theme,
        )
    }

    fn header(
        &self,
        theme: &Theme,
        data: HeaderData<'_>,
        narrow: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let (status, color, icon, spinning) = if data.starting {
            ("starting…".to_string(), theme.colors.accent, "✦", true)
        } else if let Some(exit) = data.exit {
            let code = exit
                .code
                .map(|code| format!(" · exit {code}"))
                .unwrap_or_default();
            (
                format!("ended{code}"),
                theme.colors.muted,
                SessionMenuState::Ended.icon(),
                false,
            )
        } else if let Some(session) = data.session {
            let state = SessionMenuState::from_live(session);
            (
                state.label().to_string(),
                session_state_color(theme, state),
                state.icon(),
                state.is_running(),
            )
        } else {
            (
                "idle".to_string(),
                theme.colors.muted,
                SessionMenuState::Idle.icon(),
                false,
            )
        };
        let usage = data
            .session
            .and_then(|session| session.usage.as_ref())
            .and_then(|usage| detail::usage_summary(Some(usage)));
        // An interactive session stays alive between turns; only a turn in
        // flight (or one blocked on the user) can be interrupted.
        let live = data.exit.is_none()
            && data.session.is_some_and(|session| {
                matches!(
                    SessionMenuState::from_live(session),
                    SessionMenuState::Running | SessionMenuState::AwaitingInput
                )
            });
        let busy = data.starting || data.closing;
        let cancel_pending = self.state.read(cx).detail_turn_cancel_pending();

        let interrupt = live.then(|| {
            self.button(
                theme,
                "agent-interrupt",
                if cancel_pending {
                    "Interrupting…"
                } else {
                    "Interrupt turn"
                },
                false,
                !busy,
                cancel_pending,
                &self.interrupt_focus,
                cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.interrupt_detail_turn(cx);
                        cx.notify();
                    });
                }),
            )
        });
        let close = data.session_id.map(|_| {
            self.button(
                theme,
                "agent-close",
                if data.closing { "Closing…" } else { "Close" },
                true,
                !busy,
                data.closing,
                &self.close_focus,
                cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.close_standalone_agent(cx);
                        cx.notify();
                    });
                }),
            )
        });
        let new = self.button(
            theme,
            "agent-new",
            if data.session_id.is_some() {
                "New session"
            } else {
                "Start session"
            },
            false,
            !busy,
            false,
            if data.session_id.is_some() {
                &self.new_focus
            } else {
                &self.start_focus
            },
            cx.listener(|this, _event, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.start_standalone_agent(cx);
                    cx.notify();
                });
            }),
        );
        let sessions = self.button(
            theme,
            "agent-sessions",
            if data.switching {
                "Switching…"
            } else if data.sessions_open {
                "Hide sessions"
            } else {
                "Sessions"
            },
            false,
            !busy,
            data.switching,
            &self.sessions_focus,
            cx.listener(|this, _event, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.toggle_agent_sessions_menu(cx);
                });
            }),
        );

        let cwd = data
            .cwd
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "select a repository".to_string());

        let header_band = components::header_band(theme)
            .justify_between()
            .bg(theme.colors.surface)
            .debug_selector(|| "agent-header".to_string())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme.spacing.s1))
                            .flex_shrink_0()
                            .px(px(theme.spacing.s2))
                            .py(px(3.0))
                            .rounded(px(theme.radii.r12))
                            .border_1()
                            .border_color(Hsla::from(color).opacity(0.45))
                            .bg(Hsla::from(color).opacity(0.12))
                            .text_size(px(theme.font.xs))
                            .text_color(color)
                            .child(components::animated_icon(
                                icon,
                                spinning,
                                color,
                                theme.font.xs,
                                components::motion_id(
                                    "agent-header-spinner",
                                    data.session_id.unwrap_or("agent"),
                                ),
                            ))
                            .child(status),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme.font.lg))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.colors.text)
                            .child("Agent"),
                    )
                    .when(narrow, |row| {
                        row.child(
                            div()
                                .id("agent-back")
                                .flex_shrink_0()
                                .px(px(theme.spacing.s2))
                                .py(px(2.0))
                                .rounded(px(theme.radii.r4))
                                .text_size(px(theme.font.xs))
                                .text_color(theme.colors.text)
                                .cursor_pointer()
                                .child("←")
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.state.update(cx, |state, cx| {
                                        state.navigate(Route::Inbox);
                                        cx.notify();
                                    });
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s1))
                    .flex_shrink_0()
                    .when_some(interrupt, |row, interrupt| row.child(interrupt))
                    .child(sessions)
                    .when_some(close, |row, close| row.child(close))
                    .child(new),
            );

        let meta_block = div()
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s1))
            .px(px(theme.spacing.s4))
            .py(px(theme.spacing.s2))
            .bg(theme.colors.surface)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(theme.spacing.s4))
                    .gap_y(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(meta(theme, "repo", data.repo.unwrap_or("global")))
                    .child(meta(theme, "agent", data.agent.unwrap_or("—")))
                    .child(meta(theme, "cwd", &cwd))
                    .when_some(usage, |row, usage| row.child(meta(theme, "usage", &usage))),
            )
            .when_some(data.switch_error, |header, error| {
                header.child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.danger)
                        .child(error.to_string()),
                )
            })
            .when_some(data.start_error, |header, error| {
                header.child(
                    div()
                        .rounded(px(theme.radii.r4))
                        .border_1()
                        .border_color(Hsla::from(theme.colors.danger).opacity(0.45))
                        .bg(Hsla::from(theme.colors.danger).opacity(0.10))
                        .px(px(theme.spacing.s2))
                        .py(px(theme.spacing.s1))
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.text)
                        .child(error.to_string()),
                )
            })
            .when_some(data.close_error, |header, error| {
                header.child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.danger)
                        .child(error.to_string()),
                )
            });

        div()
            .flex()
            .flex_col()
            .bg(theme.colors.surface)
            .child(header_band)
            .child(meta_block)
    }

    /// The panel's literal title filter, using the same text-element path and
    /// visual vocabulary as the Inbox search field.
    fn session_search_field(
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
                    .id("agent-session-search-clear")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(theme.controls.min))
                    .px(px(theme.spacing.s2))
                    .rounded(px(theme.radii.r4))
                    .text_color(theme.colors.muted)
                    .cursor_pointer()
                    .track_focus(&self.panel_search_clear_focus)
                    .hover(|style| style.bg(theme.colors.bg))
                    .child("Clear")
                    .on_click(cx.listener(move |_this, _event, _window, cx| {
                        state.update(cx, |state, cx| {
                            state.clear_agent_session_search();
                            cx.notify();
                        });
                        cx.stop_propagation();
                    })),
                theme,
            )
        });

        div()
            .id("agent-session-search")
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
                    state.focus_agent_session_search();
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
                    state_text_element(&self.state, TextTarget::AgentSessionSearch, theme, cx)
                        .placeholder("Search session titles…"),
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

    #[allow(clippy::too_many_arguments)]
    fn session_panel(
        &self,
        theme: &Theme,
        rows: &[SessionMenuRow],
        highlighted: usize,
        loading: bool,
        error: Option<&str>,
        query: &str,
        search_active: bool,
        panel_width: f32,
        docked: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let now = Timestamp::now();
        let live_count = rows
            .iter()
            .filter(|row| row.group == SessionMenuGroup::Live)
            .count();
        let history_count = rows.len().saturating_sub(live_count);
        let trimmed_query = query.trim();

        let mut list = div()
            .id("agent-session-list")
            .flex()
            .flex_col()
            .gap(px(1.0))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.panel_scroll);
        if rows.is_empty() {
            if loading {
                list = list.child(
                    div()
                        .px(px(theme.spacing.s3))
                        .py(px(theme.spacing.s2))
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child("Loading sessions…"),
                );
            } else if !trimmed_query.is_empty() {
                let state = self.state.clone();
                list = list.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(theme.spacing.s1))
                        .px(px(theme.spacing.s3))
                        .py(px(theme.spacing.s2))
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child(format!("No sessions match “{trimmed_query}”."))
                        .child(
                            div()
                                .id("agent-session-search-empty-clear")
                                .flex()
                                .items_center()
                                .h(px(theme.controls.min))
                                .px(px(theme.spacing.s2))
                                .rounded(px(theme.radii.r4))
                                .text_color(theme.colors.text)
                                .cursor_pointer()
                                .hover(|style| style.bg(theme.colors.bg))
                                .child("Clear search")
                                .on_click(cx.listener(move |_this, _event, _window, cx| {
                                    state.update(cx, |state, cx| {
                                        state.clear_agent_session_search();
                                        cx.notify();
                                    });
                                    cx.stop_propagation();
                                })),
                        ),
                );
            } else {
                list = list.child(
                    div()
                        .px(px(theme.spacing.s3))
                        .py(px(theme.spacing.s2))
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child("No live or recorded agent sessions yet."),
                );
            }
        }

        let mut last_group = None;
        for (index, row) in rows.iter().enumerate() {
            if last_group != Some(row.group) {
                let (label, count) = match row.group {
                    SessionMenuGroup::Live => ("LIVE", live_count),
                    SessionMenuGroup::History => ("HISTORY", history_count),
                };
                list = list.child(
                    div()
                        .px(px(theme.spacing.s3))
                        .pt(px(theme.spacing.s2))
                        .pb(px(theme.spacing.s1))
                        .child(components::section_label(
                            theme,
                            &format!("{label} · {count}"),
                        )),
                );
                last_group = Some(row.group);
            }

            let selectable = row.selectable();
            let selected = index == highlighted && selectable;
            let current = row.current;
            let color = session_state_color(theme, row.state);
            let id = row.id.clone();
            let focus = self.panel_rows.handle(row_focus_key(&row.id), cx);
            let click_focus = focus.clone();
            let mut entry = div()
                .id(("agent-session-row", index))
                .flex()
                .flex_col()
                .gap(px(1.0))
                .px(px(theme.spacing.s3))
                .py(px(theme.spacing.s2))
                .border_l_2()
                .border_color(if selected {
                    theme.colors.accent
                } else if current {
                    theme.colors.success
                } else {
                    theme.colors.border
                })
                .bg(if selected {
                    Hsla::from(theme.colors.accent).opacity(0.12)
                } else {
                    Hsla::from(theme.colors.bg).opacity(0.0)
                })
                .when(selectable, |row| {
                    row.cursor_pointer()
                        .hover(|style| style.bg(Hsla::from(theme.colors.bg).opacity(0.9)))
                })
                .when(!selectable, |row| row.opacity(0.72))
                .track_focus(&focus)
                .focus(components::focus_ring(theme))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_this, _event, window, _cx| {
                        window.focus(&click_focus);
                    }),
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.choose_agent_session(&id, cx);
                        cx.notify();
                    });
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme.spacing.s2))
                        .min_w_0()
                        .when_some(row.current_marker(), |row, marker| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(theme.font.xs))
                                    .text_color(theme.colors.success)
                                    .child(marker),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme.font.sm))
                                .text_color(theme.colors.text)
                                .child(row.display_title()),
                        )
                        .child(components::animated_icon(
                            row.status_icon(),
                            row.status_animates(),
                            color,
                            theme.font.xs,
                            components::motion_id("agent-session-row-status", &row.id),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x(px(theme.spacing.s2))
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child(row.agent.clone())
                        .when_some(row.location_label(), |meta, cwd| meta.child(cwd))
                        .when_some(row.task.clone(), |meta, task| {
                            meta.child(format!("task · {task}"))
                        })
                        .when_some(row.updated_label(now), |meta, updated| meta.child(updated)),
                );
            if !selectable && !current {
                if row.state == SessionMenuState::Loading {
                    entry = entry.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme.spacing.s1))
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(components::animated_icon(
                                "◐",
                                true,
                                theme.colors.warning,
                                theme.font.xs,
                                components::motion_id("agent-session-row-spinner", &row.id),
                            ))
                            .child("Restoring this session…"),
                    );
                } else if let Some(reason) = row.blocked_reason() {
                    entry = entry.child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.danger)
                            .child(reason),
                    );
                }
            }
            list = list.child(entry);
        }
        if loading && !rows.is_empty() {
            list = list.child(
                div()
                    .px(px(theme.spacing.s3))
                    .py(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child("Refreshing history…"),
            );
        }
        if let Some(error) = error {
            let retry = self.button(
                theme,
                "agent-history-retry",
                "Retry",
                false,
                true,
                false,
                &self.panel_retry_focus,
                cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.refresh_agent_session_history();
                        cx.notify();
                    });
                }),
            );
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .px(px(theme.spacing.s3))
                    .py(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.danger)
                    .child(div().flex_1().min_w_0().child(error.to_string()))
                    .child(retry),
            );
        }

        let panel = div()
            .id("agent-session-panel")
            .debug_selector(|| "agent-session-panel".to_string())
            .key_context("Sessions")
            .track_focus(&self.panel_focus)
            .flex()
            .flex_col()
            .min_h_0()
            .bg(theme.colors.surface)
            .border_color(theme.colors.border)
            .when(docked, |panel| {
                panel
                    .relative()
                    .h_full()
                    .w(px(panel_width))
                    .flex_shrink_0()
                    .border_r_1()
            })
            .when(!docked, |panel| {
                panel
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(panel_width))
                    .border_r_1()
                    .shadow_lg()
            })
            .child(
                components::panel_header_band(theme)
                    .justify_between()
                    .debug_selector(|| "agent-sessions-header".to_string())
                    .child(components::section_label(theme, "SESSIONS"))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(format!("{live_count} live · {history_count} history")),
                    ),
            )
            .child(
                components::panel_subheader_band(theme)
                    .debug_selector(|| "agent-sessions-search".to_string())
                    .child(self.session_search_field(theme, query, search_active, cx)),
            )
            .child(list)
            .when(docked, |panel| panel.child(self.panel_resize_handle(cx)));
        panel
    }

    /// The invisible 8 px hit area on the docked panel's right border.
    fn panel_resize_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("agent-session-resize")
            .absolute()
            .right(px(-(RESIZE_HANDLE / 2.0)))
            .top_0()
            .h_full()
            .w(px(RESIZE_HANDLE))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _window, _cx| {
                    this.panel_resize = Some(ResizeStart::new_left_docked(
                        f32::from(event.position.x),
                        this.panel_width,
                    ));
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.panel_resize = None;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.panel_resize = None;
                }),
            )
            .on_drag(ResizeDrag, |_drag, _offset, _window, cx| {
                cx.new(|_| ResizePreview)
            })
            .on_drag_move::<ResizeDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<ResizeDrag>, window, cx| {
                    let Some(start) = this.panel_resize else {
                        return;
                    };
                    let pointer_x = f32::from(event.event.position.x);
                    let base = WorkspaceGeometry::new(workspace_size(window))
                        .content_rect()
                        .width;
                    let content_width = this.state.read(cx).workspace_content_width(base);
                    let width = clamp_session_panel_width(
                        start.requested_width_left_docked(pointer_x),
                        content_width,
                    );
                    if width != this.panel_width {
                        this.panel_width = width;
                        cx.notify();
                    }
                },
            ))
            .into_any_element()
    }

    /// The pre-start model picker trigger plus its catalog status note.
    fn model_row(
        &self,
        theme: &Theme,
        model: Option<&AgentModelSelection>,
        catalog: Option<&AgentProviderCatalog>,
        cx: &mut Context<Self>,
    ) -> Div {
        let can_open = matches!(
            catalog,
            Some(AgentProviderCatalog::Loaded(providers)) if !providers.is_empty()
        );
        let (label, suffix) = match catalog {
            Some(AgentProviderCatalog::Loaded(providers)) if !providers.is_empty() => (
                model
                    .map(AgentModelSelection::display)
                    .unwrap_or_else(|| "Agent default".to_string()),
                " ▾".to_string(),
            ),
            Some(AgentProviderCatalog::Loaded(_)) => ("Agent default".to_string(), String::new()),
            Some(AgentProviderCatalog::Failed(_)) => {
                ("Models unavailable".to_string(), String::new())
            }
            Some(AgentProviderCatalog::Loading) | None => {
                ("Loading models…".to_string(), String::new())
            }
        };
        let note = match catalog {
            Some(AgentProviderCatalog::Loaded(providers)) if providers.is_empty() => Some(
                "This agent has no provider catalog; start the session to choose a model from the session bar."
                    .to_string(),
            ),
            Some(AgentProviderCatalog::Loaded(_)) => None,
            Some(AgentProviderCatalog::Failed(error)) => Some(error.clone()),
            Some(AgentProviderCatalog::Loading) | None => {
                Some("Loading the agent's provider catalog…".to_string())
            }
        };
        let note_color = if matches!(catalog, Some(AgentProviderCatalog::Failed(_))) {
            theme.colors.danger
        } else {
            theme.colors.muted
        };

        let anchor = self.model_anchor.clone();
        let anchor_click = anchor.clone();
        let anchor_paint = anchor.clone();
        let focus_click = self.model_focus.clone();
        let on_click = cx.listener(move |this, _event, window, cx| {
            window.focus(&focus_click);
            this.open_model_select(anchor_click.get(), window, cx);
        });
        let on_open = cx.listener(move |this, _: &SessionSelectOpen, window, cx| {
            this.open_model_select(anchor.get(), window, cx);
        });

        let trigger = div()
            .id("agent-model")
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(theme.spacing.s1))
            .px(px(theme.spacing.s2))
            .py(px(theme.spacing.s1))
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.bg)
            .text_size(px(theme.font.sm))
            .text_color(if can_open {
                theme.colors.text
            } else {
                theme.colors.muted
            })
            .when(can_open, |trigger| {
                trigger
                    .track_focus(&self.model_focus)
                    .cursor_pointer()
                    .hover(|style| style.border_color(theme.colors.accent))
                    .on_click(on_click)
                    .on_action(on_open)
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("{label}{suffix}")),
            );

        let trigger = div()
            .relative()
            .key_context("SessionPill")
            .on_children_prepainted(move |bounds, _window, _cx| {
                if let Some(first) = bounds.first() {
                    anchor_paint.set(Some(first.bottom_left()));
                }
            })
            .child(components::with_focus(trigger, theme));

        div()
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s1))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child("model"),
                    )
                    .child(trigger),
            )
            .when_some(note, |row, note| {
                row.child(
                    div()
                        .pl(px(theme.spacing.s2))
                        .text_size(px(theme.font.xs))
                        .text_color(note_color)
                        .child(note),
                )
            })
    }

    /// Open (or close) the pre-start model select and keep its anchor.
    fn open_model_select(
        &mut self,
        anchor: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opened = self.state.update(cx, |state, cx| {
            let open = state.toggle_agent_model_select();
            cx.notify();
            open
        });
        self.model_anchor.set(if opened { anchor } else { None });
        if opened {
            window.focus(&self.model_focus);
        }
        cx.notify();
    }

    fn close_model_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.close_agent_model_select();
            cx.notify();
        });
        self.model_anchor.set(None);
        window.focus(&self.model_focus);
        cx.notify();
    }

    fn move_model_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let moved = self.state.update(cx, |state, cx| {
            let moved = state.move_agent_model_selection(delta);
            cx.notify();
            moved
        });
        if moved {
            cx.notify();
        }
    }

    fn first_model(&mut self, cx: &mut Context<Self>) {
        if self.state.update(cx, |state, cx| {
            let moved = state.first_agent_model();
            cx.notify();
            moved
        }) {
            cx.notify();
        }
    }

    fn last_model(&mut self, cx: &mut Context<Self>) {
        if self.state.update(cx, |state, cx| {
            let moved = state.last_agent_model();
            cx.notify();
            moved
        }) {
            cx.notify();
        }
    }

    fn confirm_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let applied = self.state.update(cx, |state, cx| {
            let applied = state.confirm_agent_model();
            cx.notify();
            applied
        });
        if applied {
            self.model_anchor.set(None);
            window.focus(&self.model_focus);
        }
        cx.notify();
    }

    fn apply_model_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let applied = self.state.update(cx, |state, cx| {
            let applied = state.select_agent_model_row(index);
            cx.notify();
            applied
        });
        if applied {
            self.model_anchor.set(None);
            window.focus(&self.model_focus);
        }
        cx.notify();
    }

    /// The anchored pre-start model list. It overlays the form instead of
    /// reflowing it and scrolls when the list outgrows the available space.
    fn model_select_overlay(
        &self,
        theme: &Theme,
        surface: Option<Bounds<Pixels>>,
        anchor: Option<Point<Pixels>>,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let select = self.state.read(cx).agent_model_select().cloned()?;
        let content_height = SESSION_SELECT_MAX_HEIGHT;
        let (left, top, max_height) = match (surface, anchor) {
            (Some(surface), Some(anchor)) => {
                let max_left =
                    (f32::from(surface.size.width) - SESSION_SELECT_WIDTH - theme.spacing.s2)
                        .max(0.0);
                let left = (f32::from(anchor.x - surface.origin.x)).clamp(0.0, max_left);
                let top = (f32::from(anchor.y - surface.origin.y) + theme.spacing.s1).max(0.0);
                let available = f32::from(surface.size.height) - top - theme.spacing.s2;
                let floor = theme.controls.min * 3.0;
                let max_height = available.clamp(floor, content_height.max(floor));
                (left, top, max_height)
            }
            _ => (theme.spacing.s3, 44.0, content_height),
        };
        let highlighted = self.state.read(cx).agent_model_highlighted().unwrap_or(0);
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut previous_group: Option<&str> = None;
        for (index, row) in select.rows.iter().enumerate() {
            if row.group.as_deref() != previous_group {
                if let Some(group) = row.group.as_deref() {
                    rows.push(
                        div()
                            .px(px(theme.spacing.s2))
                            .pt(px(theme.spacing.s1))
                            .child(components::section_label(theme, &group.to_uppercase()))
                            .into_any_element(),
                    );
                }
                previous_group = row.group.as_deref();
            }
            let selected = row.selected;
            let is_highlighted = index == highlighted;
            rows.push(
                div()
                    .id(("agent-model-row", index))
                    .flex()
                    .items_start()
                    .gap(px(theme.spacing.s1))
                    .min_h(px(theme.controls.min))
                    .px(px(theme.spacing.s2))
                    .py(px(theme.spacing.s1))
                    .rounded(px(theme.radii.r4))
                    .when(is_highlighted, |row| {
                        row.bg(Hsla::from(theme.colors.accent).opacity(0.12))
                            .border_1()
                            .border_color(Hsla::from(theme.colors.accent).opacity(0.55))
                    })
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.colors.bg))
                    .child(
                        div()
                            .w(px(12.0))
                            .flex_shrink_0()
                            .text_color(theme.colors.accent)
                            .child(if selected { "✓" } else { "" }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_color(if selected {
                                        theme.colors.accent
                                    } else {
                                        theme.colors.text
                                    })
                                    .child(row.name.clone()),
                            )
                            .when_some(row.description.clone(), |body, description| {
                                body.child(
                                    div()
                                        .text_size(px(theme.font.xs))
                                        .text_color(theme.colors.muted)
                                        .child(description),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.apply_model_row(index, window, cx);
                    }))
                    .into_any_element(),
            );
        }

        let current_note = (!select.current_is_advertised())
            .then(|| format!("Current: {} (not advertised)", select.current_name.as_str()));

        Some(
            div()
                .id("agent-model-select")
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(SESSION_SELECT_WIDTH))
                .max_h(px(max_height))
                .overflow_y_scroll()
                .occlude()
                .rounded(px(theme.radii.r8))
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.surface)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .border_b_1()
                        .border_color(components::structural_rule_color(theme))
                        .px(px(theme.spacing.s2))
                        .pt(px(theme.spacing.s2))
                        .pb(px(theme.spacing.s1))
                        .child(components::section_label(theme, "SELECT MODEL"))
                        .when_some(current_note, |header, note| {
                            header.child(
                                div()
                                    .text_size(px(theme.font.xs))
                                    .text_color(theme.colors.muted)
                                    .child(note),
                            )
                        }),
                )
                .children(rows)
                .child(
                    components::overlay_footer(theme)
                        .px(px(theme.spacing.s2))
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child("↑↓ move · ↵ apply · esc close"),
                ),
        )
    }

    fn start_form(&self, theme: &Theme, data: StartFormData<'_>, cx: &mut Context<Self>) -> Div {
        let mut chips = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme.spacing.s1));
        if data.agents.is_empty() {
            chips = chips.child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child("No available agents are configured on the daemon."),
            );
        }
        for (index, agent) in data.agents.into_iter().enumerate() {
            let selected = data.chosen == Some(agent.name.as_str());
            let name = agent.name.clone();
            chips = chips.child(components::with_focus(
                div()
                    .id(("agent-choice", index))
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s1))
                    .px(px(theme.spacing.s2))
                    .py(px(3.0))
                    .rounded(px(theme.radii.r12))
                    .border_1()
                    .border_color(if selected {
                        theme.colors.accent
                    } else {
                        theme.colors.border
                    })
                    .bg(if selected {
                        Hsla::from(theme.colors.accent).opacity(0.16)
                    } else {
                        Hsla::from(theme.colors.bg)
                    })
                    .text_size(px(theme.font.xs))
                    .text_color(if selected {
                        theme.colors.accent
                    } else {
                        theme.colors.text
                    })
                    .cursor_pointer()
                    .child(agent.display_name.clone())
                    .when(agent.default, |chip| chip.child("· default"))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.update(cx, |state, cx| {
                            state.select_standalone_agent(&name);
                            cx.notify();
                        });
                    })),
                theme,
            ));
        }

        div()
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s2))
            .px(px(theme.spacing.s3))
            .py(px(theme.spacing.s3))
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .child(components::section_label(theme, "START A SESSION"))
            .child(chips)
            .child(self.model_row(theme, data.model, data.model_catalog, cx))
            .child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(format!(
                        "Runs in {} (the active repository's main checkout).",
                        data.cwd
                            .map(|path| path.display().to_string())
                            .unwrap_or_else(|| "the active repository".to_string())
                    )),
            )
            .when_some(data.error, |form, error| {
                form.child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.danger)
                        .child(error.to_string()),
                )
            })
            .child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child("↵ starts · n starts a fresh session · model/thinking/mode are in the session bar"),
            )
    }
}

/// The header's identity cluster.
struct HeaderData<'a> {
    repo: Option<&'a str>,
    agent: Option<&'a str>,
    cwd: Option<&'a PathBuf>,
    session_id: Option<&'a str>,
    session: Option<&'a favetto_wire::model::AgentSessionInfo>,
    exit: Option<&'a favetto_wire::rpc::AgentExitPush>,
    starting: bool,
    closing: bool,
    switching: bool,
    sessions_open: bool,
    start_error: Option<&'a str>,
    close_error: Option<&'a str>,
    switch_error: Option<&'a str>,
}

/// The pre-start form's data.
struct StartFormData<'a> {
    agents: Vec<crate::catalog::AgentChoice>,
    chosen: Option<&'a str>,
    cwd: Option<&'a PathBuf>,
    model: Option<&'a AgentModelSelection>,
    model_catalog: Option<&'a AgentProviderCatalog>,
    error: Option<&'a str>,
}

fn row_focus_key(id: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

/// The semantic color for a session row/header state. The glyph carries the
/// same distinction, so status is never conveyed by color alone.
fn session_state_color(theme: &Theme, state: SessionMenuState) -> gpui::Rgba {
    match state {
        SessionMenuState::Running => theme.colors.accent,
        SessionMenuState::AwaitingInput | SessionMenuState::Loading => theme.colors.warning,
        SessionMenuState::Idle | SessionMenuState::Ended => theme.colors.muted,
        SessionMenuState::Active => theme.colors.success,
        SessionMenuState::Failed | SessionMenuState::Unsupported => theme.colors.danger,
    }
}

fn meta(theme: &Theme, label: &str, value: &str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(theme.spacing.s1))
        .min_w_0()
        .child(
            div()
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .child(label.to_string()),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.text)
                .child(value.to_string()),
        )
}

impl Render for AgentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.state.read(cx).theme(window.appearance());
        let narrow = container_query(window.viewport_size().width) == LayoutMode::Narrow;
        let repo_path = self.state.read(cx).active_repo_path();
        let repo = self.state.read(cx).active_repo().map(str::to_string);
        let (
            session_id,
            session,
            exit,
            starting,
            start_error,
            closing,
            close_error,
            switching,
            switch_error,
            restoring,
            cwd,
            agent_repo,
            chosen,
            model,
            model_catalog,
            agents,
        ) = {
            let state = self.state.read(cx);
            let agent = state.standalone_agent();
            (
                agent.session_id.clone(),
                state.active_agent_session().cloned(),
                agent.exit.clone(),
                agent.starting,
                agent.start_error.clone(),
                agent.closing,
                agent.close_error.clone(),
                agent.pending_switch.is_some(),
                agent.switch_error.clone(),
                state.agent_session_restoring(),
                agent.cwd.clone(),
                agent.repo.clone(),
                agent.chosen_agent.clone(),
                agent.model.clone(),
                state.agent_model_catalog().cloned(),
                state.available_agent_choices(),
            )
        };
        let menu_rows = self.state.read(cx).agent_session_rows();
        let (menu_open, menu_highlighted, menu_loading, menu_error, menu_query, menu_search_active) = {
            let menu = self.state.read(cx).agent_session_menu();
            (
                menu.is_open(),
                menu.highlighted(),
                menu.history_loading,
                menu.history_error.clone(),
                menu.search_query().to_string(),
                menu.is_search_active(),
            )
        };

        let has_session = session_id.is_some();
        let header_repo = if has_session {
            agent_repo.as_deref().or(repo.as_deref())
        } else {
            repo.as_deref()
        };

        let geometry = WorkspaceGeometry::new(workspace_size(window));
        let base_content_width = geometry.content_rect().width;
        // A docked Files panel reduces the Agent's workspace before the
        // session panel negotiates its own width.
        let content_width = self
            .state
            .read(cx)
            .workspace_content_width(base_content_width);
        let nested = WorkspaceGeometry::new(Size::new(
            content_width + SIDEBAR_WIDTH,
            geometry.content_rect().height,
        ));
        let requested = self.panel_width;
        let decision = nested
            .with_left(PanelSizing::new(
                requested,
                SESSION_PANEL_MIN_WIDTH,
                f32::MAX,
            ))
            .dock_or_drawer(DockSide::Left, requested);
        let docked = decision.is_docked();
        let panel_width = decision.size();
        if docked {
            // Keep the stored width fitted while docked; a later narrow layout
            // still renders the drawer at its requested size.
            self.panel_width = panel_width;
        }
        // The conversation column needs a definite width. Left to `flex_1` in
        // the shell's flexible content region, Taffy can measure the composer's
        // inner row with an indefinite inline size; the field's `flex_1` base
        // is zero, so the shared `TextElement` collapses to 0 px wide and the
        // otherwise editable input paints nothing.
        let main_width = if menu_open && docked {
            (content_width - panel_width).max(0.0)
        } else {
            content_width
        };
        let panel = menu_open.then(|| {
            self.session_panel(
                theme,
                &menu_rows,
                menu_highlighted,
                menu_loading,
                menu_error.as_deref(),
                &menu_query,
                menu_search_active,
                panel_width,
                docked,
                cx,
            )
        });

        let header = self.header(
            theme,
            HeaderData {
                repo: header_repo,
                agent: session
                    .as_ref()
                    .map(|session| session.agent.as_str())
                    .or(chosen.as_deref()),
                cwd: cwd.as_ref().or(repo_path.as_ref()),
                session_id: session_id.as_deref(),
                session: session.as_ref(),
                exit: exit.as_ref(),
                starting,
                closing,
                switching,
                sessions_open: menu_open,
                start_error: start_error.as_deref(),
                close_error: close_error.as_deref(),
                switch_error: switch_error.as_deref(),
            },
            narrow,
            cx,
        );

        let main: AnyElement = if repo_path.is_none() && !has_session {
            components::empty_state(
                theme,
                "✦",
                "AGENT",
                "Select a repository",
                "The Agent panel starts a free-standing ACP session in the active repository's main checkout. Choose a repository in the top bar first; the daemon cwd and task worktrees are never used.",
                "Switch repository",
            )
            .into_any_element()
        } else {
            let session_ended =
                exit.is_some() || session.as_ref().is_some_and(|session| !session.running);
            let start_form = (!has_session || session_ended).then(|| {
                self.start_form(
                    theme,
                    StartFormData {
                        agents,
                        chosen: chosen.as_deref(),
                        cwd: cwd.as_ref().or(repo_path.as_ref()),
                        model: model.as_ref(),
                        model_catalog: model_catalog.as_ref(),
                        error: start_error.as_deref(),
                    },
                    cx,
                )
            });

            let empty = starting.then(|| {
                components::animated_empty_state(
                    theme,
                    "◐",
                    true,
                    "AGENT",
                    "Starting the session…",
                    "The daemon is opening the agent in the active repository's main checkout.",
                    "Waiting for the agent",
                )
            });

            let restoring_state = restoring.then(|| {
                components::animated_empty_state(
                    theme,
                    "◐",
                    true,
                    "AGENT",
                    "Loading the session…",
                    "The daemon is restoring this conversation.",
                    "Waiting for the agent",
                )
            });

            let body: AnyElement = if let Some(restoring) = restoring_state {
                restoring.into_any_element()
            } else if has_session {
                self.conversation.clone().into_any_element()
            } else if let Some(empty) = empty {
                empty.into_any_element()
            } else {
                components::empty_state(
                    theme,
                    "✦",
                    "AGENT",
                    "No agent session yet",
                    "Pick an available agent above, optionally constrain its model, then start. The conversation, plan, permissions and session options appear here without a task.",
                    "Start a session",
                )
                .into_any_element()
            };

            div()
                .flex()
                .flex_col()
                .w(px(main_width))
                .min_w_0()
                .flex_shrink_0()
                .min_h_0()
                .when_some(start_form, |column, form| column.child(form))
                .child(div().flex_1().min_h_0().flex().flex_col().child(body))
                .into_any_element()
        };

        let body = if let Some(panel) = panel {
            if docked {
                div().flex().flex_1().min_h_0().child(panel).child(main)
            } else {
                // The narrow layout keeps the conversation at full width and
                // paints the panel as a drawer over it.
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(main)
                    .child(panel)
            }
        } else {
            div().flex().flex_1().min_h_0().child(main)
        };

        let model_overlay = self.model_select_overlay(
            theme,
            self.surface_bounds.get(),
            self.model_anchor.get(),
            cx,
        );
        let model_backdrop = model_overlay.is_some().then(|| {
            div()
                .id("agent-model-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, window, cx| {
                        this.close_model_select(window, cx);
                    }),
                )
        });
        let surface_bounds = self.surface_bounds.clone();

        let content = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .when(self.state.read(cx).agent_model_select_open(), |surface| {
                surface.key_context("SessionSelect Search")
            })
            .on_action(cx.listener(|this, _: &SessionSelectUp, _window, cx| {
                this.move_model_selection(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &SessionSelectDown, _window, cx| {
                this.move_model_selection(1, cx);
            }))
            .on_action(cx.listener(|this, _: &SessionSelectHome, _window, cx| {
                this.first_model(cx);
            }))
            .on_action(cx.listener(|this, _: &SessionSelectEnd, _window, cx| {
                this.last_model(cx);
            }))
            .on_action(cx.listener(|this, _: &SessionSelectConfirm, window, cx| {
                this.confirm_model(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SessionSelectCancel, window, cx| {
                this.close_model_select(window, cx);
            }))
            .child(header)
            .child(body)
            .when_some(model_backdrop, |surface, backdrop| surface.child(backdrop))
            .when_some(model_overlay, |surface, overlay| surface.child(overlay));

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.surface)
            .on_children_prepainted(move |bounds, _window, _cx| {
                if let Some(first) = bounds.first() {
                    surface_bounds.set(Some(*first));
                }
            })
            .child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_state_colors_distinguish_running_awaiting_failed_and_idle() {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        assert_eq!(
            session_state_color(theme, SessionMenuState::Running),
            theme.colors.accent
        );
        assert_eq!(
            session_state_color(theme, SessionMenuState::AwaitingInput),
            theme.colors.warning
        );
        assert_eq!(
            session_state_color(theme, SessionMenuState::Failed),
            theme.colors.danger
        );
        assert_ne!(
            session_state_color(theme, SessionMenuState::Running),
            session_state_color(theme, SessionMenuState::Idle)
        );
        assert_ne!(
            session_state_color(theme, SessionMenuState::AwaitingInput),
            session_state_color(theme, SessionMenuState::Failed)
        );
    }
}
