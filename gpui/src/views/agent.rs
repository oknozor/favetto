//! The free-standing Agent surface: a task-free conversation in the active
//! repository's main checkout.
//!
//! The structured conversation itself is [`crate::views::conversation`], shared
//! with the task detail. This view owns only the task-free header: the agent
//! picker, the optional pre-start model override, the frozen cwd, the session
//! lifecycle and the New/Interrupt/Close controls.

use std::path::PathBuf;

use gpui::{
    div, prelude::*, px, AnyElement, Context, Div, Entity, FocusHandle, Hsla, IntoElement,
    MouseButton, Render, ScrollHandle, Stateful, Window,
};

use crate::actions::{
    AgentSessionFirst, AgentSessionLast, AgentSessionNext, AgentSessionOpen, AgentSessionPageDown,
    AgentSessionPageUp, AgentSessionPrev,
};
use crate::components;
use crate::detail;
use crate::layout::{clamp_session_panel_width, container_query, LayoutMode};
use crate::resize::{ResizeDrag, ResizePreview, ResizeStart};
use crate::routes::Route;
use crate::session_menu::{self, SessionMenuRow, SessionMenuState};
use crate::state::ClientState;
use crate::text_element::state_text_element;
use crate::text_input::TextTarget;
use crate::theme::{Theme, RESIZE_HANDLE, SESSION_PANEL_WIDTH, SIDEBAR_WIDTH};
use crate::views::conversation::ConversationPanel;

/// The Agent surface view.
pub struct AgentView {
    state: Entity<ClientState>,
    conversation: Entity<ConversationPanel>,
    start_focus: FocusHandle,
    new_focus: FocusHandle,
    sessions_focus: FocusHandle,
    interrupt_focus: FocusHandle,
    close_focus: FocusHandle,
    session_panel_focus: FocusHandle,
    session_refresh_focus: FocusHandle,
    session_row_focuses: components::FocusRegistry,
    session_scroll: ScrollHandle,
    session_width: f32,
    session_resize: Option<ResizeStart>,
}

impl AgentView {
    pub fn new(state: Entity<ClientState>, cx: &mut Context<Self>) -> Self {
        let conversation = cx.new(|cx| ConversationPanel::new(state.clone(), cx));
        cx.observe(&state, |_this, _state, cx| cx.notify()).detach();
        Self {
            state,
            conversation,
            start_focus: cx.focus_handle().tab_index(40).tab_stop(true),
            new_focus: cx.focus_handle().tab_index(41).tab_stop(true),
            sessions_focus: cx.focus_handle().tab_index(44).tab_stop(true),
            interrupt_focus: cx.focus_handle().tab_index(42).tab_stop(true),
            close_focus: cx.focus_handle().tab_index(43).tab_stop(true),
            session_panel_focus: cx.focus_handle().tab_index(45).tab_stop(true),
            session_refresh_focus: cx.focus_handle().tab_index(46).tab_stop(true),
            session_row_focuses: components::FocusRegistry::default(),
            session_scroll: ScrollHandle::new(),
            session_width: SESSION_PANEL_WIDTH,
            session_resize: None,
        }
    }

    /// Close the narrow drawer and return the keyboard to its toggle.
    pub fn dismiss_session_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, _cx| state.close_agent_sessions_menu());
        window.focus(&self.sessions_focus);
        cx.notify();
    }

    fn move_session_selection(&self, delta: isize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.move_agent_session_selection(delta);
            cx.notify();
        });
    }

    fn jump_session_selection(&self, end: bool, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.jump_agent_session_selection(end);
            cx.notify();
        });
    }

    fn open_session(&self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.open_highlighted_agent_session(cx);
            cx.notify();
        });
    }

    fn reload_history(&self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.reload_agent_history();
            cx.notify();
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn button(
        &self,
        theme: &Theme,
        id: &'static str,
        label: String,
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
        let (status, color) = if data.starting {
            ("starting…".to_string(), theme.colors.accent)
        } else if let Some(exit) = data.exit {
            let code = exit
                .code
                .map(|code| format!(" · exit {code}"))
                .unwrap_or_default();
            (format!("ended{code}"), theme.colors.muted)
        } else if data.session.is_some_and(|session| session.running) {
            ("running".to_string(), theme.colors.accent)
        } else if data.session.is_some() {
            ("ended".to_string(), theme.colors.muted)
        } else {
            ("idle".to_string(), theme.colors.muted)
        };
        let usage = data
            .session
            .and_then(|session| session.usage.as_ref())
            .and_then(|usage| detail::usage_summary(Some(usage)));
        let live = data.session.is_some_and(|session| session.running) && data.exit.is_none();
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
                }
                .to_string(),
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
                if data.closing { "Closing…" } else { "Close" }.to_string(),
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
            }
            .to_string(),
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
                "Switching…".to_string()
            } else if data.sessions_visible {
                "Sessions · shown".to_string()
            } else {
                "Sessions".to_string()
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

        div()
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s2))
            .px(px(theme.spacing.s3))
            .py(px(theme.spacing.s3))
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .min_w_0()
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
                                "✦",
                                data.starting,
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
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .min_w_0()
                    .child(div().flex_1())
                    .when_some(interrupt, |row, interrupt| row.child(interrupt))
                    .child(sessions)
                    .when_some(close, |row, close| row.child(close))
                    .child(new),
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
            })
    }

    fn session_row(
        &self,
        theme: &Theme,
        index: usize,
        row: &SessionMenuRow,
        highlighted: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selectable = row.selectable();
        let selected = index == highlighted && selectable;
        let current = row.current;
        let color = match row.state {
            SessionMenuState::Active => theme.colors.success,
            SessionMenuState::Loading => theme.colors.warning,
            SessionMenuState::Ended => theme.colors.muted,
            SessionMenuState::Failed | SessionMenuState::Unsupported => theme.colors.danger,
        };
        let id = row.id.clone();
        let focus = self.session_row_focuses.handle(index as u64, cx);
        let mut entry = div()
            .id(("agent-session-row", index))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .px(px(theme.spacing.s3))
            .py(px(theme.spacing.s2))
            .border_1()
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
            .track_focus(&focus)
            .focus(components::focus_ring(theme))
            .when(selectable, |row| {
                row.cursor_pointer()
                    .hover(|style| style.bg(Hsla::from(theme.colors.bg).opacity(0.9)))
            })
            .when(!selectable, |row| row.opacity(0.72))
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme.font.sm))
                            .text_color(theme.colors.text)
                            .child(row.display_title()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(theme.spacing.s1))
                            .py(px(1.0))
                            .rounded(px(theme.radii.r4))
                            .border_1()
                            .border_color(Hsla::from(color).opacity(0.45))
                            .bg(Hsla::from(color).opacity(0.10))
                            .text_size(px(theme.font.xs))
                            .text_color(color)
                            .child(row.state_label()),
                    ),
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
                    .when_some(row.updated_label(), |meta, updated| meta.child(updated)),
            );
        if !selectable && !current {
            if let Some(reason) = row.blocked_reason() {
                entry = entry.child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.danger)
                        .child(reason),
                );
            }
        }
        entry
    }

    fn session_panel(
        &self,
        theme: &Theme,
        data: SessionPanelData<'_>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let refresh = self.button(
            theme,
            "agent-session-refresh",
            "Refresh".to_string(),
            false,
            true,
            data.loading,
            &self.session_refresh_focus,
            cx.listener(|this, _event, _window, cx| this.reload_history(cx)),
        );
        let close = data.narrow.then(|| {
            div()
                .id("agent-session-drawer-close")
                .flex_shrink_0()
                .px(px(theme.spacing.s2))
                .py(px(2.0))
                .rounded(px(theme.radii.r4))
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.muted)
                .cursor_pointer()
                .hover(|style| style.text_color(theme.colors.text))
                .child("×")
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.dismiss_session_drawer(window, cx);
                }))
        });

        let mut list = div()
            .id("agent-session-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.session_scroll)
            .py(px(theme.spacing.s1));
        if data.rows.is_empty() {
            list = list.child(
                div()
                    .px(px(theme.spacing.s3))
                    .py(px(theme.spacing.s2))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(if data.loading {
                        "Refreshing history…"
                    } else {
                        "No live or recorded agent sessions yet."
                    }),
            );
        }
        for group in session_menu::groups(data.rows) {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .px(px(theme.spacing.s3))
                    .pt(px(theme.spacing.s2))
                    .pb(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(components::section_label(theme, group.section.label()))
                    .child(group.len().to_string()),
            );
            for (index, row) in group.rows {
                list = list.child(self.session_row(theme, index, row, data.highlighted, cx));
            }
        }
        if data.loading && !data.rows.is_empty() {
            list = list.child(
                div()
                    .px(px(theme.spacing.s3))
                    .py(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child("Refreshing history…"),
            );
        }
        if let Some(error) = data.error {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .px(px(theme.spacing.s3))
                    .py(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.danger)
                    .child(error.to_string())
                    .child(
                        div()
                            .id("agent-session-retry")
                            .flex_shrink_0()
                            .px(px(theme.spacing.s1))
                            .rounded(px(theme.radii.r4))
                            .border_1()
                            .border_color(Hsla::from(theme.colors.danger).opacity(0.45))
                            .cursor_pointer()
                            .child("Retry")
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.reload_history(cx);
                            })),
                    ),
            );
        }

        let mut panel = div()
            .id("agent-session-panel")
            .key_context("SessionPanel")
            .track_focus(&self.session_panel_focus)
            .focus(components::focus_ring(theme))
            .relative()
            .flex()
            .flex_col()
            .h_full()
            .w(px(data.width))
            .flex_shrink_0()
            .border_r_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .on_action(cx.listener(|this, _: &AgentSessionPrev, _window, cx| {
                this.move_session_selection(-1, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &AgentSessionNext, _window, cx| {
                this.move_session_selection(1, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &AgentSessionFirst, _window, cx| {
                this.jump_session_selection(false, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &AgentSessionLast, _window, cx| {
                this.jump_session_selection(true, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &AgentSessionPageUp, _window, cx| {
                this.move_session_selection(-5, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &AgentSessionPageDown, _window, cx| {
                this.move_session_selection(5, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &AgentSessionOpen, _window, cx| {
                this.open_session(cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .px(px(theme.spacing.s3))
                    .py(px(theme.spacing.s2))
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .child(components::section_label(theme, "SESSIONS"))
                    .child(div().flex_1())
                    .when_some(close, |header, close| header.child(close))
                    .child(refresh),
            )
            .child(
                div()
                    .px(px(theme.spacing.s3))
                    .py(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child("↑↓ select · home/end · ↵ open"),
            )
            .child(list);
        if !data.narrow {
            panel = panel.child(self.session_resize_handle(cx));
        }
        panel
    }

    /// The invisible 8 px hit area on the left-docked panel's right border.
    fn session_resize_handle(&self, cx: &mut Context<Self>) -> AnyElement {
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
                    this.session_resize = Some(ResizeStart::new(
                        f32::from(event.position.x),
                        this.session_width,
                    ));
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.session_resize = None;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.session_resize = None;
                }),
            )
            .on_drag(ResizeDrag, |_drag, _offset, _window, cx| {
                cx.new(|_| ResizePreview)
            })
            .on_drag_move::<ResizeDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<ResizeDrag>, window, cx| {
                    let Some(start) = this.session_resize else {
                        return;
                    };
                    let pointer_x = f32::from(event.event.position.x);
                    let available_width = f32::from(window.viewport_size().width) - SIDEBAR_WIDTH;
                    let width = clamp_session_panel_width(
                        start.requested_width_left_docked(pointer_x),
                        available_width,
                    );
                    if width != this.session_width {
                        this.session_width = width;
                        cx.notify();
                    }
                },
            ))
            .into_any_element()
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
                    .child(
                        div()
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
                            .border_color(if data.model_focused {
                                theme.colors.accent
                            } else {
                                theme.colors.border
                            })
                            .bg(theme.colors.bg)
                            .text_size(px(theme.font.sm))
                            .cursor_text()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.update(cx, |state, cx| {
                                    state.focus_agent_model();
                                    cx.notify();
                                });
                            }))
                            .child(
                                div().flex_1().min_w_0().text_size(px(theme.font.sm)).child(
                                    state_text_element(
                                        &self.state,
                                        TextTarget::AgentModel,
                                        theme,
                                        cx,
                                    )
                                    .placeholder("Agent default, or provider/model"),
                                ),
                            ),
                    ),
            )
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
    sessions_visible: bool,
    start_error: Option<&'a str>,
    close_error: Option<&'a str>,
    switch_error: Option<&'a str>,
}

/// The session panel's content and layout variant.
struct SessionPanelData<'a> {
    rows: &'a [SessionMenuRow],
    highlighted: usize,
    loading: bool,
    error: Option<&'a str>,
    narrow: bool,
    width: f32,
}

/// The pre-start form's data.
struct StartFormData<'a> {
    agents: Vec<crate::catalog::AgentChoice>,
    chosen: Option<&'a str>,
    cwd: Option<&'a PathBuf>,
    model_focused: bool,
    error: Option<&'a str>,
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
        let viewport_width = f32::from(window.viewport_size().width);
        let theme = self.state.read(cx).theme(window.appearance());
        let narrow = container_query(window.viewport_size().width) == LayoutMode::Narrow;
        // The first Agent render opens a wide dock but leaves a narrow drawer
        // closed; the toggle's choice survives later route changes.
        self.state.update(cx, |state, _cx| {
            state.initialize_agent_session_panel(!narrow)
        });
        if !narrow {
            self.session_width =
                clamp_session_panel_width(self.session_width, viewport_width - SIDEBAR_WIDTH);
        }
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
            cwd,
            agent_repo,
            chosen,
            model_focused,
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
                agent.cwd.clone(),
                agent.repo.clone(),
                agent.chosen_agent.clone(),
                agent.model_focused,
                state.available_agent_choices(),
            )
        };
        let menu_rows = self.state.read(cx).agent_session_rows();
        let (menu_open, menu_highlighted, menu_loading, menu_error) = {
            let menu = self.state.read(cx).agent_session_menu();
            (
                menu.is_open(),
                menu.highlighted(),
                menu.history_loading,
                menu.history_error.clone(),
            )
        };
        let _ = self.state.read(cx).agent_model_input();
        let has_session = session_id.is_some();
        let header_repo = if has_session {
            agent_repo.as_deref().or(repo.as_deref())
        } else {
            repo.as_deref()
        };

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
                sessions_visible: menu_open,
                start_error: start_error.as_deref(),
                close_error: close_error.as_deref(),
                switch_error: switch_error.as_deref(),
            },
            narrow,
            cx,
        );

        let session_ended =
            exit.is_some() || session.as_ref().is_some_and(|session| !session.running);
        let start_form = (repo_path.is_some() && (!has_session || session_ended)).then(|| {
            self.start_form(
                theme,
                StartFormData {
                    agents,
                    chosen: chosen.as_deref(),
                    cwd: cwd.as_ref().or(repo_path.as_ref()),
                    model_focused,
                    error: start_error.as_deref(),
                },
                cx,
            )
        });

        let main_body: AnyElement = if repo_path.is_none() && !has_session {
            components::empty_state(
                theme,
                "✦",
                "AGENT",
                "Select a repository",
                "The Agent panel starts a free-standing ACP session in the active repository's main checkout. Choose a repository in the top bar first; the daemon cwd and task worktrees are never used.",
                "Switch repository",
            )
            .into_any_element()
        } else if has_session {
            self.conversation.clone().into_any_element()
        } else if starting {
            components::animated_empty_state(
                theme,
                "◐",
                true,
                "AGENT",
                "Starting the session…",
                "The daemon is opening the agent in the active repository's main checkout.",
                "Waiting for the agent",
            )
            .into_any_element()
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

        let main = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when_some(start_form, |main, form| main.child(form))
            .child(div().flex().flex_col().flex_1().min_h_0().child(main_body));

        let panel_width = if narrow {
            (viewport_width * 0.82).min(SESSION_PANEL_WIDTH)
        } else {
            self.session_width
        };
        let panel = menu_open.then(|| {
            self.session_panel(
                theme,
                SessionPanelData {
                    rows: &menu_rows,
                    highlighted: menu_highlighted,
                    loading: menu_loading,
                    error: menu_error.as_deref(),
                    narrow,
                    width: panel_width,
                },
                cx,
            )
        });

        let content = if narrow {
            let mut stack = div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(main);
            if let Some(panel) = panel {
                stack = stack.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .child(
                            div()
                                .id("agent-session-backdrop")
                                .absolute()
                                .inset_0()
                                .bg(Hsla::from(theme.colors.bg).opacity(0.55))
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.dismiss_session_drawer(window, cx);
                                })),
                        )
                        .child(panel),
                );
            }
            stack
        } else {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .when_some(panel, |row, panel| row.child(panel))
                .child(main)
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.surface)
            .child(header)
            .child(content)
    }
}
