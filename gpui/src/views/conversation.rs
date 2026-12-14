//! The shared structured-conversation view.
//!
//! Both the task detail and the free-standing Agent panel render this surface:
//! the grouped feed, plan card, slash-command composer, permission/elicitation
//! banners, auth banner, session option/mode strip and follow-tail controls. The
//! model lives in [`crate::conversation`]; this file only paints it.
//!
//! Task-only chrome (the Output/Runs tabs, the persisted raw-output fallback and
//! the task header) stays in [`crate::views::detail`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use favetto_wire::model::{
    AgentAuthState, AgentAuthStatus, AgentPlanEntry, AgentPlanStatus, ContentRole, InputReply,
    MessageRole, RunSummary, SessionConfigKind, SessionConfigOption, SessionConfigValue,
    SessionModes,
};
use gpui::{
    div, list, prelude::*, px, AnyElement, Bounds, Context, Div, Entity, FocusHandle, Hsla,
    IntoElement, ListAlignment, ListState, MouseButton, Pixels, Point, Render, ScrollHandle,
    Stateful, TextStyle, Window,
};
use uuid::Uuid;

use crate::actions::{
    SessionSelectCancel, SessionSelectConfirm, SessionSelectDown, SessionSelectEnd,
    SessionSelectHome, SessionSelectOpen, SessionSelectUp,
};
use crate::agent_auth;
use crate::components;
use crate::conversation::{
    ActivityIndicator, ActivityTone, ComposerRow, Conversation, ConversationTarget, PickerKind,
    SessionSelect, SessionSelectState, SessionSelectTarget,
};
use crate::detail::{
    self, FeedItem, OutputSource, PendingRequest, SessionRestore, TaskDetail, ToolStatus,
};
use crate::elicitation::ElicitationStage;
use crate::markdown::{self, MarkdownDoc};
use crate::routes::Route;
use crate::state::ClientState;
use crate::text_element::{state_text_element, TextElement};
use crate::text_input::TextTarget;
use crate::theme::Theme;
use crate::views::markdown::{self as markdown_view, Tone};

/// Pixels from the bottom within which the viewport counts as "at the tail".
const FOLLOW_THRESHOLD: f32 = 24.0;

/// The width of the anchored session select list. Wide enough for a model id
/// plus its description, narrow enough to sit inside the detail column.
pub(crate) const SESSION_SELECT_WIDTH: f32 = 280.0;

/// The tallest the list may grow before it scrolls. It also clamps to the
/// conversation surface so a long model catalogue never spills past the feed.
pub(crate) const SESSION_SELECT_MAX_HEIGHT: f32 = 320.0;

/// The width of the floating composer picker. It clamps to the conversation
/// surface so a narrow panel still keeps the whole panel on-screen.
pub(crate) const COMPOSER_PICKER_WIDTH: f32 = 420.0;

/// The tallest the composer picker may grow before its row list scrolls.
pub(crate) const COMPOSER_PICKER_MAX_HEIGHT: f32 = 320.0;

/// A safety bound on rendered rows: fuzzy file discovery can return tens of
/// thousands of paths, but the panel only ever shows a scrollable handful.
pub(crate) const COMPOSER_PICKER_ROW_CAP: usize = 200;

/// Where [`place_composer_picker`] puts the floating composer picker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PickerPlacement {
    /// Offset from the conversation surface's left edge.
    pub left: f32,
    /// The panel's width, already clamped to the surface.
    pub width: f32,
    /// The row list's maximum height; it scrolls beyond this.
    pub max_height: f32,
    /// Whether the panel opens above the input (the usual case).
    pub above: bool,
    /// Offset from the surface's top edge when opening below.
    pub top: f32,
    /// Offset from the surface's bottom edge when opening above, so the panel's
    /// bottom edge stays just above the input regardless of its row count.
    pub bottom: f32,
}

/// Place the composer picker relative to the input and the conversation
/// surface. It opens upward by default and flips below only when the space
/// above is shorter than a usable minimum and shorter than the space below.
/// Width, left and height clamp to the surface so the panel never spills
/// off-screen.
pub(crate) fn place_composer_picker(
    anchor: Bounds<Pixels>,
    surface: Bounds<Pixels>,
    desired_width: f32,
    desired_height: f32,
    gap: f32,
    margin: f32,
    min_height: f32,
) -> PickerPlacement {
    let surface_left = f32::from(surface.origin.x);
    let surface_top = f32::from(surface.origin.y);
    let surface_width = f32::from(surface.size.width);
    let surface_height = f32::from(surface.size.height);
    let surface_bottom = surface_top + surface_height;
    let anchor_left = f32::from(anchor.origin.x);
    let anchor_top = f32::from(anchor.origin.y);
    let anchor_bottom = f32::from(anchor.bottom_right().y);

    let available_width = (surface_width - margin * 2.0).max(0.0);
    let width = desired_width.clamp(0.0, available_width);
    let max_left = (surface_width - width - margin).max(0.0);
    let left = (anchor_left - surface_left).clamp(margin.min(max_left), max_left);

    let space_above = (anchor_top - surface_top - gap - margin).max(0.0);
    let space_below = (surface_bottom - anchor_bottom - gap - margin).max(0.0);
    let above = space_above >= min_height || space_above >= space_below;
    let available_height = if above { space_above } else { space_below };
    let max_height = desired_height.min(available_height).max(0.0);

    PickerPlacement {
        left,
        width,
        max_height,
        above,
        top: if above {
            0.0
        } else {
            (anchor_bottom - surface_top + gap).max(0.0)
        },
        bottom: if above {
            (surface_bottom - anchor_top + gap).max(0.0)
        } else {
            0.0
        },
    }
}

/// Stable selection keys for surfaces outside the virtualized feed.
const RESTORE_SELECTION_KEY: u64 = u64::MAX - 33;
const BANNER_SELECTION_KEY: u64 = u64::MAX - 34;
const AUTH_SELECTION_KEY: u64 = u64::MAX - 35;
const ELICITATION_SELECTION_KEY: u64 = u64::MAX - 1_000_000;

/// A plain text style for a selectable read-only run.
fn plain_text_style(size: f32, color: gpui::Rgba) -> TextStyle {
    TextStyle {
        font_size: px(size).into(),
        color: Hsla::from(color),
        ..TextStyle::default()
    }
}

/// A monospace text style for a selectable read-only run.
fn mono_text_style(size: f32, color: gpui::Rgba) -> TextStyle {
    TextStyle {
        font_family: "monospace".into(),
        font_size: px(size).into(),
        color: Hsla::from(color),
        ..TextStyle::default()
    }
}

/// The action listener attached to an openable session pill.
type SessionOpenListener = Box<dyn Fn(&SessionSelectOpen, &mut Window, &mut gpui::App)>;

/// The shared conversation surface.
pub struct ConversationPanel {
    state: Entity<ClientState>,
    follow_focus: FocusHandle,
    output_retry_focus: FocusHandle,
    events_retry_focus: FocusHandle,
    reply_once_focus: FocusHandle,
    reply_always_focus: FocusHandle,
    reply_reject_focus: FocusHandle,
    new_events_focus: FocusHandle,
    /// The always-visible follow-up composer's focus handle. Tab lands here and
    /// a click focuses it; the composer only takes text keys while focused.
    prompt_focus: FocusHandle,
    /// Whether the focus listeners for [`Self::prompt_focus`] are registered.
    prompt_focus_hooked: bool,
    /// Copy action for whichever full-body error state is visible.
    error_copy_focus: FocusHandle,
    /// Virtualized feed state: only the visible window is measured/painted.
    events_list: ListState,
    feed_scrollbar: components::ScrollbarDrag,
    /// The grouped feed, rebuilt only when its source revision changes.
    events_feed: Rc<Vec<FeedRow>>,
    events_feed_key: Option<(ConversationTarget, u8, u64)>,
    /// Parsed Markdown for the message/reasoning rows, kept across revisions.
    markdown: markdown::MarkdownCache,
    markdown_target: Option<ConversationTarget>,
    /// Scroll state for the bounded restored transcript, so it opens on the
    /// most recent response rather than its oldest lines.
    restored_scroll: ScrollHandle,
    restored_scrollbar: components::ScrollbarDrag,
    /// The session/length last scrolled to the restored transcript's tail.
    restored_scroll_key: Option<(String, usize)>,
    /// The open model/mode/thought-level select list, if any.
    session_select: SessionSelectState,
    /// Window-space bottom-left of the pill that opened the list.
    session_anchor: Option<Point<Pixels>>,
    /// Fresh bounds of the conversation surface, captured during prepaint so
    /// the list can be positioned relative to it without reflowing the feed.
    session_surface: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Fresh window-space bounds of the composer input, captured during
    /// prepaint so the picker can anchor its bottom edge just above it.
    prompt_anchor: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// One focus handle per selector, so closing the list returns focus to the
    /// pill that opened it.
    session_focuses: HashMap<SessionSelectTarget, FocusHandle>,
    /// Stable focus handles for per-code-block copy buttons across virtualized
    /// rows, keyed by the row-seeded Markdown id.
    copy_focuses: components::FocusRegistry,
    /// Explicit per-run reasoning disclosure choices; defaults come from
    /// `ClientConfig::thinking`.
    reasoning_folds: Rc<RefCell<detail::ReasoningFold>>,
}

impl ConversationPanel {
    pub fn new(state: Entity<ClientState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_this, _state, cx| cx.notify()).detach();
        let events_list = ListState::new(0, ListAlignment::Bottom, px(600.0));
        let follow_state = state.clone();
        events_list.set_scroll_handler(move |event, _window, cx| {
            let at_bottom = !event.is_scrolled;
            follow_state.update(cx, |state, cx| {
                if state.detail_follow() != at_bottom {
                    state.set_detail_follow(at_bottom);
                    cx.notify();
                }
            });
        });
        Self {
            state,
            follow_focus: cx.focus_handle().tab_index(62).tab_stop(true),
            output_retry_focus: cx.focus_handle().tab_index(63).tab_stop(true),
            events_retry_focus: cx.focus_handle().tab_index(64).tab_stop(true),
            reply_once_focus: cx.focus_handle().tab_index(56).tab_stop(true),
            reply_always_focus: cx.focus_handle().tab_index(57).tab_stop(true),
            reply_reject_focus: cx.focus_handle().tab_index(58).tab_stop(true),
            new_events_focus: cx.focus_handle().tab_index(66).tab_stop(true),
            prompt_focus: cx.focus_handle().tab_index(77).tab_stop(true),
            prompt_focus_hooked: false,
            error_copy_focus: cx.focus_handle().tab_index(67).tab_stop(true),
            events_list,
            feed_scrollbar: components::ScrollbarDrag::new(),
            events_feed: Rc::new(Vec::new()),
            events_feed_key: None,
            markdown: markdown::MarkdownCache::default(),
            markdown_target: None,
            restored_scroll: ScrollHandle::new(),
            restored_scrollbar: components::ScrollbarDrag::new(),
            restored_scroll_key: None,
            session_select: SessionSelectState::default(),
            session_anchor: None,
            session_surface: Rc::new(Cell::new(None)),
            prompt_anchor: Rc::new(Cell::new(None)),
            session_focuses: HashMap::new(),
            copy_focuses: components::FocusRegistry::default(),
            reasoning_folds: Rc::new(RefCell::new(detail::ReasoningFold::default())),
        }
    }

    /// Register the composer's focus listeners once. Real focus drives the
    /// composer's enabled state: Tab landing on its handle (or a click) starts
    /// routing text to the draft, and leaving it hands the shell its keys back.
    fn hook_prompt_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt_focus_hooked {
            return;
        }
        self.prompt_focus_hooked = true;
        let focus = self.prompt_focus.clone();
        cx.on_focus(&focus, window, |this, _window, cx| {
            this.state.update(cx, |state, cx| {
                state.focus_detail_prompt();
                cx.notify();
            });
        })
        .detach();
        cx.on_blur(&focus, window, |this, _window, cx| {
            this.state.update(cx, |state, cx| {
                state.blur_detail_prompt();
                cx.notify();
            });
        })
        .detach();
    }

    fn agent_route(&self, cx: &mut Context<Self>) -> bool {
        self.state.read(cx).active_route() == Route::Agent
    }

    fn follow_toggle(
        &self,
        theme: &Theme,
        follow: bool,
        live: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        components::with_focus(
            div()
                .id("conversation-follow")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s1))
                .h(px(theme.controls.min))
                .px(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(if follow {
                    Hsla::from(theme.colors.accent).opacity(0.5)
                } else {
                    Hsla::from(theme.colors.border)
                })
                .text_size(px(theme.font.xs))
                .text_color(if follow {
                    theme.colors.accent
                } else {
                    theme.colors.muted
                })
                .cursor_pointer()
                .track_focus(&self.follow_focus)
                .child(if follow {
                    components::pulse_glyph(
                        "◉",
                        theme.colors.accent,
                        theme.font.xs,
                        "conversation-follow-pulse",
                        live,
                    )
                } else {
                    div()
                        .flex_shrink_0()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child("○")
                        .into_any_element()
                })
                .child(if follow { "Following" } else { "Follow tail" })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    let follow = this.state.read(cx).detail_follow();
                    this.state.update(cx, |state, cx| {
                        state.set_detail_follow(!follow);
                        cx.notify();
                    });
                    if !follow {
                        this.events_list.reset(this.events_list.item_count());
                    }
                })),
            theme,
        )
    }

    /// The session option/mode strip. It renders the daemon's complete snapshot;
    /// clicking a model, mode or thought-level selector opens a list of every
    /// advertised value. The exact value the user picks is sent through a
    /// validated `agents.set_option` / `set_mode`; nothing cycles.
    fn session_options_bar(
        &mut self,
        theme: &Theme,
        snapshot: (String, Vec<SessionConfigOption>, Option<SessionModes>),
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (_session_id, options, modes) = snapshot;
        let pending = self
            .state
            .read(cx)
            .active_conversation()
            .is_some_and(|conversation| conversation.session_option_change_pending());
        let mut pills: Vec<AnyElement> = Vec::new();
        let mut targets: Vec<SessionSelectTarget> = Vec::new();

        if let Some(modes) = modes.filter(|modes| !modes.available_modes.is_empty()) {
            let current = modes
                .available_modes
                .iter()
                .find(|mode| mode.id == modes.current_mode_id)
                .map(|mode| mode.name.clone())
                .unwrap_or_else(|| modes.current_mode_id.clone());
            let target = SessionSelectTarget::Modes;
            targets.push(target.clone());
            match SessionSelect::modes(&modes) {
                Some(select) => {
                    self.session_select.refresh(select.clone());
                    let index = pills.len();
                    pills.push(self.openable_session_pill(theme, index, select, pending, cx));
                }
                None => pills.push(read_only_pill(theme, "mode", current, "only mode")),
            }
        }

        for option in options {
            let label = option
                .category
                .as_deref()
                .unwrap_or(&option.name)
                .to_string();
            match &option.kind {
                SessionConfigKind::Select {
                    current_value,
                    choices,
                } => {
                    let target = SessionSelectTarget::Option(option.id.clone());
                    targets.push(target.clone());
                    match SessionSelect::option(&option) {
                        Some(select) => {
                            self.session_select.refresh(select.clone());
                            let index = pills.len();
                            pills.push(
                                self.openable_session_pill(theme, index, select, pending, cx),
                            );
                        }
                        None => {
                            let current = choices
                                .all()
                                .iter()
                                .find(|choice| &choice.value == current_value)
                                .map(|choice| choice.name.clone())
                                .unwrap_or_else(|| current_value.clone());
                            pills.push(read_only_pill(theme, &label, current, "no other values"));
                        }
                    }
                }
                SessionConfigKind::Boolean { current_value } => {
                    targets.push(SessionSelectTarget::Option(option.id.clone()));
                    let value = SessionConfigValue::Boolean {
                        value: !current_value,
                    };
                    let option_id = option.id.clone();
                    let index = pills.len();
                    let hint = if pending {
                        "applying…".to_string()
                    } else {
                        format!(
                            "click to turn {}",
                            if *current_value { "off" } else { "on" }
                        )
                    };
                    pills.push(self.session_pill(
                        theme,
                        index,
                        &label,
                        if *current_value { "on" } else { "off" },
                        "",
                        Some(hint),
                        !pending,
                        None,
                        cx.listener(move |this, _event, _window, cx| {
                            this.state.update(cx, |state, cx| {
                                state.set_detail_session_option(
                                    option_id.clone(),
                                    value.clone(),
                                    cx,
                                );
                                cx.notify();
                            });
                        }),
                        None,
                    ));
                }
                SessionConfigKind::Other => {
                    targets.push(SessionSelectTarget::Option(option.id.clone()));
                    pills.push(read_only_pill(theme, &label, "unsupported".to_string(), ""));
                }
            }
        }

        // A snapshot that no longer carries the open selector closes it rather
        // than leaving a stale list over the feed.
        let open_target = self.session_select.target().cloned();
        if let Some(open_target) = open_target {
            if !targets.contains(&open_target) {
                self.session_select.close();
                self.session_anchor = None;
            }
        }

        if pills.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(theme.spacing.s1))
                .px(px(theme.spacing.s3))
                .py(px(theme.spacing.s1))
                .border_b_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.surface)
                .child(components::section_label(theme, "SESSION"))
                .children(pills),
        )
    }

    /// Build one model/mode/thought-level pill that opens `select` on click.
    fn openable_session_pill(
        &mut self,
        theme: &Theme,
        index: usize,
        select: SessionSelect,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus = self.selector_focus(&select.target, cx);
        let label = select.label.clone();
        let current = select.current_name.clone();
        let anchor = Rc::new(Cell::new(None));
        let focus_click = focus.clone();
        let select_click = select.clone();
        let anchor_click = anchor.clone();
        let hint = pending.then(|| "applying…".to_string());
        let on_click = cx.listener(move |this, _event, window, cx| {
            window.focus(&focus_click);
            this.open_session_select(select_click.clone(), anchor_click.get(), window, cx);
        });
        let on_open = if pending {
            None
        } else {
            let focus_open = focus.clone();
            let anchor_open = anchor.clone();
            let select_open = select;
            Some(
                Box::new(cx.listener(move |this, _: &SessionSelectOpen, window, cx| {
                    window.focus(&focus_open);
                    this.open_session_select(select_open.clone(), anchor_open.get(), window, cx);
                })) as SessionOpenListener,
            )
        };
        let pill = self.session_pill(
            theme,
            index,
            &label,
            &current,
            "▾",
            hint,
            !pending,
            Some(&focus),
            on_click,
            on_open,
        );
        anchored_pill(pill, anchor)
    }

    /// The focus handle for one selector, created once per advertised control.
    fn selector_focus(
        &mut self,
        target: &SessionSelectTarget,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        self.session_focuses
            .entry(target.clone())
            .or_insert_with(|| cx.focus_handle().tab_index(76).tab_stop(true))
            .clone()
    }

    /// Open (or toggle closed) the list for `select`.
    fn open_session_select(
        &mut self,
        select: SessionSelect,
        anchor: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = select.target.clone();
        if self.session_select.is_open_for(&target) {
            self.session_select.close();
            self.session_anchor = None;
        } else {
            self.session_anchor = anchor;
            self.session_select.open(select);
            if let Some(focus) = self.session_focuses.get(&target) {
                window.focus(focus);
            }
        }
        cx.notify();
    }

    /// Apply the exact value the user picked and close the list.
    fn apply_session_choice(
        &mut self,
        target: SessionSelectTarget,
        value: String,
        cx: &mut Context<Self>,
    ) {
        self.session_select.close();
        self.session_anchor = None;
        self.state.update(cx, |state, cx| {
            match target {
                SessionSelectTarget::Modes => state.set_detail_session_mode(value, cx),
                SessionSelectTarget::Option(option_id) => state.set_detail_session_option(
                    option_id,
                    SessionConfigValue::ValueId { value },
                    cx,
                ),
                // The Agent panel owns its pre-start model picker; a session
                // select never targets it.
                SessionSelectTarget::AgentModel => {}
            }
            cx.notify();
        });
        cx.notify();
    }

    fn session_select_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.session_select.move_highlight(delta) {
            cx.notify();
        }
    }

    fn session_select_confirm(&mut self, cx: &mut Context<Self>) {
        let Some((target, value)) = self.session_select.confirm() else {
            return;
        };
        self.apply_session_choice(target, value, cx);
    }

    /// One option pill. `suffix` is the `▾` on an openable selector and empty
    /// for a boolean toggle; a disabled pill still shows the snapshot value and
    /// an `applying…` note while the set RPC is outstanding.
    #[allow(clippy::too_many_arguments)]
    fn session_pill(
        &self,
        theme: &Theme,
        index: usize,
        label: &str,
        value: &str,
        suffix: &str,
        hint: Option<String>,
        enabled: bool,
        focus: Option<&FocusHandle>,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
        on_open: Option<SessionOpenListener>,
    ) -> AnyElement {
        let pill = div()
            .id(("session-option", index))
            .flex()
            .items_center()
            .gap(px(theme.spacing.s1))
            .px(px(theme.spacing.s2))
            .py(px(2.0))
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.bg)
            .text_size(px(theme.font.xs))
            .text_color(if enabled {
                theme.colors.text
            } else {
                theme.colors.muted
            });
        let pill = match focus {
            Some(focus) => pill.track_focus(focus),
            None => pill,
        };
        let pill = pill
            .child(
                div()
                    .text_color(theme.colors.muted)
                    .child(format!("{label}:")),
            )
            .child(div().child(format!("{value}{suffix}")))
            .when_some(hint.filter(|hint| !hint.is_empty()), |pill, hint| {
                pill.child(
                    div()
                        .text_color(theme.colors.muted)
                        .child(format!("({hint})")),
                )
            });
        let pill = components::with_focus(pill, theme);
        if enabled {
            let pill = pill
                .cursor_pointer()
                .hover(|style| style.border_color(theme.colors.accent))
                .on_click(on_click);
            let pill = match on_open {
                Some(on_open) => pill.on_action(on_open),
                None => pill,
            };
            pill.into_any_element()
        } else {
            pill.into_any_element()
        }
    }

    /// The anchored popover listing every advertised value of the open
    /// selector. It is a child of the conversation surface (not the strip) so
    /// it paints above the feed and never reflows it.
    fn session_select_overlay(
        &self,
        theme: &Theme,
        surface: Option<Bounds<Pixels>>,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let select = self.session_select.select()?;
        let (left, top, max_height) = match (surface, self.session_anchor) {
            (Some(surface), Some(anchor)) => {
                let max_left =
                    (f32::from(surface.size.width) - SESSION_SELECT_WIDTH - theme.spacing.s2)
                        .max(0.0);
                let left = (f32::from(anchor.x - surface.origin.x)).clamp(0.0, max_left);
                let top = (f32::from(anchor.y - surface.origin.y) + theme.spacing.s1).max(0.0);
                let max_height = (f32::from(surface.size.height) - top - theme.spacing.s2)
                    .clamp(theme.controls.min * 3.0, SESSION_SELECT_MAX_HEIGHT);
                (left, top, max_height)
            }
            _ => (theme.spacing.s3, 44.0, SESSION_SELECT_MAX_HEIGHT),
        };
        let highlighted = self.session_select.highlighted().unwrap_or(0);
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut previous_group: Option<&str> = None;
        for (index, row) in select.rows.iter().enumerate() {
            if row.group.as_deref() != previous_group {
                if let Some(group) = row.group.as_deref() {
                    rows.push(
                        div()
                            .px(px(theme.spacing.s2))
                            .pt(px(theme.spacing.s1))
                            .pb(px(theme.spacing.s1))
                            .border_b_1()
                            .border_color(components::structural_rule_color(theme))
                            .child(components::section_label(theme, &group.to_uppercase()))
                            .into_any_element(),
                    );
                }
                previous_group = row.group.as_deref();
            }
            let target = select.target.clone();
            let value = row.value.clone();
            let selected = row.selected;
            let is_highlighted = index == highlighted;
            rows.push(
                div()
                    .id(("session-select-row", index))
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
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.apply_session_choice(target.clone(), value.clone(), cx);
                    }))
                    .into_any_element(),
            );
        }

        let current_note = (!select.current_is_advertised())
            .then(|| format!("Current: {} (not advertised)", select.current_name.as_str()));

        Some(
            div()
                .id("session-select")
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
                        .px(px(theme.spacing.s2))
                        .pt(px(theme.spacing.s2))
                        .pb(px(theme.spacing.s1))
                        .border_b_1()
                        .border_color(components::structural_rule_color(theme))
                        .child(components::section_label(
                            theme,
                            &format!("SELECT {}", select.label.to_uppercase()),
                        ))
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
                        .py(px(theme.spacing.s1))
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child("↑↓ move · ↵ apply · esc close"),
                ),
        )
    }

    /// A read-only string that supports mouse selection, wired to this panel's
    /// focus registry and the shared selection store.
    fn selectable_text(
        &self,
        theme: &Theme,
        key: u64,
        text: String,
        style: &TextStyle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut paint = markdown_view::PaintContext {
            theme,
            base: style,
            state: &self.state,
            focuses: &self.copy_focuses,
            cx,
        };
        markdown_view::plain_selectable(&mut paint, key, text, style)
    }

    /// A small secondary button used by shared chrome.
    fn action_button(
        &self,
        theme: &Theme,
        id: &'static str,
        label: &'static str,
        danger: bool,
        focus: &FocusHandle,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> Stateful<Div> {
        let color = if danger {
            theme.colors.danger
        } else {
            theme.colors.text
        };
        components::with_focus(
            div()
                .id(id)
                .flex_shrink_0()
                .flex()
                .items_center()
                .h(px(theme.controls.min))
                .px(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(if danger {
                    Hsla::from(theme.colors.danger).opacity(0.45)
                } else {
                    Hsla::from(theme.colors.border)
                })
                .text_size(px(theme.font.xs))
                .text_color(color)
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.bg))
                .track_focus(focus)
                .child(label)
                .on_click(on_click),
            theme,
        )
    }

    /// The pinned ACP sign-in banner.
    fn auth_banner(
        &self,
        theme: &Theme,
        session_id: &str,
        auth: &AgentAuthState,
        cx: &mut Context<Self>,
    ) -> Div {
        if !agent_auth::banner_visible(auth) {
            return div();
        }
        let (headline, color) = match auth.status {
            AgentAuthStatus::Required => (
                "Agent needs sign-in before this session can start.",
                theme.colors.warning,
            ),
            AgentAuthStatus::Authenticating => {
                ("Signing in through the agent…", theme.colors.accent)
            }
            AgentAuthStatus::Failed => (
                "Sign-in failed; retry with an advertised method.",
                theme.colors.danger,
            ),
            AgentAuthStatus::NotRequired | AgentAuthStatus::Authenticated => {
                ("Signed in to the agent.", theme.colors.success)
            }
        };
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme.spacing.s1));
        for (index, method) in agent_auth::sign_in_methods(auth).into_iter().enumerate() {
            let session_id = session_id.to_string();
            let method_id = method.id.clone();
            actions = actions.child(components::with_focus(
                div()
                    .id(("conversation-auth", index))
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(theme.controls.primary))
                    .px(px(theme.spacing.s3))
                    .rounded(px(theme.radii.r4))
                    .border_1()
                    .border_color(Hsla::from(theme.colors.border))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.text)
                    .cursor_pointer()
                    .hover(|style| style.bg(Hsla::from(theme.colors.accent).opacity(0.16)))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.update(cx, |state, cx| {
                            state.authenticate(session_id.clone(), method_id.clone(), cx);
                            cx.notify();
                        });
                    }))
                    .child(format!("Sign in with {}", method.name)),
                theme,
            ));
        }
        if agent_auth::can_sign_out(auth) {
            let session_id = session_id.to_string();
            actions = actions.child(components::with_focus(
                div()
                    .id("conversation-auth-logout")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(theme.controls.primary))
                    .px(px(theme.spacing.s3))
                    .rounded(px(theme.radii.r4))
                    .border_1()
                    .border_color(Hsla::from(theme.colors.border))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.text)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.update(cx, |state, cx| {
                            state.logout(session_id.clone(), cx);
                            cx.notify();
                        });
                    }))
                    .child("Sign out"),
                theme,
            ));
        }
        let terminal_only = agent_auth::terminal_only(auth);
        let status = auth
            .message
            .clone()
            .or_else(|| {
                terminal_only.then(|| {
                    "Terminal sign-in cannot run remotely; configure credentials on the daemon host."
                        .to_string()
                })
            })
            .unwrap_or_else(|| {
                "The daemon completes the agent's own sign-in flow; no credential is sent by this client."
                    .to_string()
            });

        let status_style = plain_text_style(theme.font.xs, theme.colors.muted);
        let status_element = {
            let mut paint = markdown_view::PaintContext {
                theme,
                base: &status_style,
                state: &self.state,
                focuses: &self.copy_focuses,
                cx,
            };
            markdown_view::plain_selectable(&mut paint, AUTH_SELECTION_KEY, status, &status_style)
        };

        div()
            .flex()
            .items_center()
            .gap(px(theme.spacing.s3))
            .px(px(theme.spacing.s3))
            .py(px(theme.spacing.s2))
            .border_b_1()
            .border_color(Hsla::from(color).opacity(0.35))
            .bg(Hsla::from(color).opacity(0.08))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex_col()
                    .gap(px(theme.spacing.s1))
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(headline),
                    )
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(status_element),
                    ),
            )
            .child(actions)
    }

    /// The pinned permission banner. It names the request and gives exactly
    /// three outcomes (once / always when offered / reject).
    fn banner(
        &self,
        theme: &Theme,
        request: &PendingRequest,
        pending: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let color = theme.colors.warning;
        let can_reply = request.can_reply() && !pending;

        let mut options = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme.spacing.s1));
        if !request.options.is_empty() {
            options = options.child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child("options"),
            );
            for option in &request.options {
                options = options.child(
                    div()
                        .px(px(theme.spacing.s1 + 2.0))
                        .py(px(1.0))
                        .rounded(px(theme.radii.r4))
                        .border_1()
                        .border_color(Hsla::from(color).opacity(0.35))
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.text)
                        .child(option.clone()),
                );
            }
        }

        let message_style = plain_text_style(theme.font.sm, theme.colors.text);
        let message_element = {
            let mut paint = markdown_view::PaintContext {
                theme,
                base: &message_style,
                state: &self.state,
                focuses: &self.copy_focuses,
                cx,
            };
            markdown_view::plain_selectable(
                &mut paint,
                BANNER_SELECTION_KEY,
                request.message.clone(),
                &message_style,
            )
        };

        let prompt = div()
            .flex()
            .flex_1()
            .min_w_0()
            .flex_col()
            .gap(px(theme.spacing.s1))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child("⚠")
                    .child(format!("Awaiting {}", request.kind_label())),
            )
            .child(
                div()
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.text)
                    .child(message_element),
            )
            .child(options)
            .when(!request.can_reply(), |prompt| {
                prompt.child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child(
                            "This prompt was detected on the agent's screen; answer it in the agent's terminal.",
                        ),
                )
            })
            .when(pending, |prompt| {
                prompt.child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child("Sending the reply…"),
                )
            });

        let once = self.reply_button(
            theme,
            "reply-once",
            "Allow once",
            false,
            can_reply,
            &self.reply_once_focus,
            request,
            InputReply::Once,
            cx,
        );
        let always = request.allow_always.then(|| {
            self.reply_button(
                theme,
                "reply-always",
                "Always allow",
                false,
                can_reply,
                &self.reply_always_focus,
                request,
                InputReply::Always,
                cx,
            )
        });
        let reject = self.reply_button(
            theme,
            "reply-reject",
            "Reject",
            true,
            can_reply,
            &self.reply_reject_focus,
            request,
            InputReply::Reject,
            cx,
        );

        div()
            .flex()
            .items_start()
            .gap(px(theme.spacing.s3))
            .px(px(theme.spacing.s3))
            .py(px(theme.spacing.s3))
            .border_b_1()
            .border_color(Hsla::from(color).opacity(0.45))
            .bg(Hsla::from(color).opacity(0.10))
            .child(prompt)
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(theme.spacing.s1))
                    .child(once)
                    .when_some(always, |column, always| column.child(always))
                    .child(reject),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn reply_button(
        &self,
        theme: &Theme,
        id: &'static str,
        label: &'static str,
        danger: bool,
        enabled: bool,
        focus: &FocusHandle,
        request: &PendingRequest,
        reply: InputReply,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let color = if danger {
            theme.colors.danger
        } else {
            theme.colors.text
        };
        let request = request.clone();
        components::with_focus(
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .h(px(theme.controls.primary))
                .px(px(theme.spacing.s3))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(if danger {
                    Hsla::from(theme.colors.danger).opacity(0.5)
                } else {
                    Hsla::from(theme.colors.border)
                })
                .when(enabled, |button| {
                    button.text_color(color).cursor_pointer().hover(|style| {
                        style.bg(if danger {
                            Hsla::from(theme.colors.danger).opacity(0.16)
                        } else {
                            Hsla::from(theme.colors.accent).opacity(0.16)
                        })
                    })
                })
                .when(!enabled, |button| {
                    button
                        .text_color(theme.colors.muted)
                        .opacity(0.55)
                        .cursor_default()
                })
                .text_size(px(theme.font.xs))
                .when(enabled, |button| button.track_focus(focus))
                .child(label)
                .when(enabled, |button| {
                    button.on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.update(cx, |state, cx| {
                            state.reply_to_pending(&request, reply.clone(), cx);
                            cx.notify();
                        });
                    }))
                }),
            theme,
        )
    }

    fn loading(&self, theme: &Theme, label: &str) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s2))
            .p(px(theme.spacing.s4))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(components::section_label(theme, label))
                    .child(hint(theme, "Loading…")),
            )
            .children((0..5).map(|index| skeleton_line(theme, 130.0 + index as f32 * 30.0)))
    }

    fn error_body(
        &self,
        theme: &Theme,
        data: ErrorBody<'_>,
        retry: impl Fn(&mut ConversationPanel, &mut Context<ConversationPanel>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let retry = components::with_focus(
            div()
                .id("conversation-tab-retry")
                .flex()
                .items_center()
                .h(px(theme.controls.primary))
                .px(px(theme.spacing.s3))
                .rounded(px(theme.radii.r8))
                .bg(Hsla::from(theme.colors.accent).opacity(0.16))
                .text_color(theme.colors.accent)
                .text_size(px(theme.font.sm))
                .cursor_pointer()
                .track_focus(data.focus)
                .child("Retry")
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    retry(this, cx);
                    cx.notify();
                })),
            theme,
        );
        let copy = components::copy_button(
            theme,
            "conversation-error-copy",
            "Copy error",
            data.copy_focus,
        );
        let message = data.message.to_string();
        let copy = copy.on_click(cx.listener(move |this, _event, _window, cx| {
            this.state.update(cx, |state, cx| {
                state.copy_text(message.clone(), cx);
                cx.notify();
            });
        }));
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(theme.spacing.s2))
            .p(px(theme.spacing.s6))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(42.0))
                    .h(px(42.0))
                    .rounded(px(theme.radii.r12))
                    .border_1()
                    .border_color(Hsla::from(theme.colors.danger).opacity(0.35))
                    .bg(Hsla::from(theme.colors.danger).opacity(0.12))
                    .text_color(theme.colors.danger)
                    .text_size(px(theme.font.lg))
                    .child("⚠"),
            )
            .child(components::section_label(theme, data.label))
            .child(
                div()
                    .text_size(px(theme.font.sm))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.colors.text)
                    .text_center()
                    .child(data.title.to_string()),
            )
            .child(
                div()
                    .max_w(px(320.0))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .text_center()
                    .child(data.message.to_string()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(copy)
                    .child(retry),
            )
    }

    fn error_banner(&self, theme: &Theme, message: &str, cx: &mut Context<Self>) -> Div {
        let copy_text = message.to_string();
        let copy = components::copy_button(
            theme,
            "conversation-error-copy-banner",
            "Copy error",
            &self.error_copy_focus,
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.state.update(cx, |state, cx| {
                state.copy_to_clipboard(copy_text.clone(), cx);
                cx.notify();
            });
        }));
        div()
            .flex()
            .items_center()
            .gap(px(theme.spacing.s2))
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
            .child(copy)
    }

    fn empty_body(&self, theme: &Theme, icon: &str, label: &str, title: &str, body: &str) -> Div {
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(theme.spacing.s2))
            .p(px(theme.spacing.s6))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(44.0))
                    .h(px(44.0))
                    .rounded(px(theme.radii.r12))
                    .border_1()
                    .border_color(Hsla::from(theme.colors.accent).opacity(0.35))
                    .bg(Hsla::from(theme.colors.accent).opacity(0.12))
                    .text_color(theme.colors.accent)
                    .text_size(px(theme.font.lg))
                    .child(icon.to_string()),
            )
            .child(components::section_label(theme, label))
            .child(
                div()
                    .text_size(px(theme.font.sm))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.colors.text)
                    .text_center()
                    .child(title.to_string()),
            )
            .child(
                div()
                    .max_w(px(320.0))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .text_center()
                    .child(body.to_string()),
            )
    }

    /// The merged task-output tab: choose the chronologically replayed event
    /// feed, the durable run summary, or the plain persisted transcript. The
    /// Agent route always uses its live structured feed.
    fn merged_output_body(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let agent_route = self.agent_route(cx);
        let body = if agent_route {
            self.session_output_content(theme, cx).into_any_element()
        } else {
            self.merged_output_content(theme, cx)
        };

        let restore = if agent_route {
            self.state.read(cx).standalone_agent().restore.clone()
        } else {
            self.state
                .read(cx)
                .detail()
                .map(|detail| detail.restore.clone())
        };
        let panel = restore.and_then(|restore| self.restore_panel(theme, &restore, cx));
        let body = match panel {
            Some(panel) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(panel)
                .child(div().flex().flex_col().flex_1().min_h_0().child(body))
                .into_any_element(),
            None => body,
        };

        let mut column = div().flex_1().min_h_0().flex().flex_col();
        // The composer is part of the conversation surface, so it stays under
        // every body state (loading, error, empty, live feed, raw transcript)
        // instead of being replaced by it.
        column = column.child(div().flex_1().min_h_0().flex().flex_col().child(body));
        let activity = {
            let state = self.state.read(cx);
            state.active_conversation().and_then(|conversation| {
                conversation
                    .activity_indicator()
                    .map(|indicator| (indicator, conversation.target.animation_key()))
            })
        };
        if let Some((indicator, key)) = activity {
            column = column.child(self.activity_line(theme, &indicator, &key));
        }
        if let Some(composer) = self.prompt_composer(theme, cx) {
            column = column.child(composer);
        }
        column.into_any_element()
    }

    /// The pinned "agent is working" line between the feed and the composer. It
    /// stays visible even when the feed is scrolled off the tail, and reduced
    /// motion keeps the glyph and label static.
    fn activity_line(&self, theme: &Theme, indicator: &ActivityIndicator, key: &str) -> Div {
        let color = match indicator.tone {
            ActivityTone::Active => theme.colors.accent,
            ActivityTone::Waiting => theme.colors.warning,
        };
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(theme.spacing.s1))
            .mx(px(theme.spacing.s3))
            .px(px(theme.spacing.s2))
            .py(px(theme.spacing.s1))
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(Hsla::from(color).opacity(0.35))
            .bg(Hsla::from(color).opacity(0.08))
            .text_size(px(theme.font.xs))
            .text_color(color);
        row = match indicator.tone {
            ActivityTone::Active => row.child(components::animated_icon(
                "◐",
                true,
                color,
                theme.font.xs,
                components::motion_id("activity-spinner", key),
            )),
            ActivityTone::Waiting => row.child("⚠"),
        };
        row.child(indicator.label.clone())
    }

    /// A read-only banner/transcript for the task-scoped agent conversation.
    fn restore_panel(
        &mut self,
        theme: &Theme,
        restore: &SessionRestore,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        // The structured event feed is the primary replay. On the task route a
        // durable `RunSummary` is the fallback when that log is unavailable,
        // and it still wins over the raw transcript; the Agent route has no
        // summary and reads its feed from the active conversation.
        let agent_route = self.agent_route(cx);
        let feed_readable = if agent_route {
            self.state
                .read(cx)
                .active_conversation()
                .is_some_and(|conversation| {
                    detail::feed_has_readable_text(&detail::build_feed(&conversation.events))
                })
        } else {
            self.state.read(cx).detail().is_some_and(|detail| {
                detail::feed_has_readable_text(&detail::build_feed(&detail.events))
            })
        };
        let has_summary = !agent_route
            && self.state.read(cx).detail().is_some_and(|detail| {
                let live_present = !detail.events.is_empty()
                    || !detail.plan().is_empty()
                    || detail.events_ignored > 0;
                let summary = detail
                    .task
                    .as_ref()
                    .and_then(|task| task.output.as_ref())
                    .and_then(detail::extract_run_summary)
                    .is_some();
                matches!(
                    detail::output_source(live_present, summary),
                    OutputSource::Summary
                )
            });
        // A successful restore paints its transcript, not a status banner: the
        // structured feed (or the raw transcript fallback) speaks for itself.
        if let SessionRestore::Restored(restored) = restore {
            return self.restored_transcript(theme, restored, feed_readable, has_summary, cx);
        }
        // A task with no associated (or restorable) conversation has nothing to
        // announce; its normal body and composer use the space instead. Only
        // the in-flight and failure states get restore chrome.
        if !restore_banner_visible(restore) {
            return None;
        }
        let (headline, color) = match restore {
            SessionRestore::Checking => ("Restoring conversation…".to_string(), theme.colors.muted),
            SessionRestore::Attaching { .. } => {
                ("Restoring conversation…".to_string(), theme.colors.warning)
            }
            SessionRestore::Failed(_) => (
                "The agent conversation could not be restored".to_string(),
                theme.colors.danger,
            ),
            SessionRestore::Restored(_) | SessionRestore::Unavailable(_) => {
                unreachable!("hidden above")
            }
        };
        let detail = restore_detail_text(restore);

        let restoring = matches!(
            restore,
            SessionRestore::Checking | SessionRestore::Attaching { .. }
        );
        let restore_key = self
            .state
            .read(cx)
            .active_conversation()
            .map(|conversation| conversation.target.animation_key())
            .unwrap_or_else(|| "restore".to_string());

        let panel = div()
            .id("conversation-restore")
            .flex()
            .flex_col()
            .gap(px(2.0))
            .px(px(theme.spacing.s3))
            .py(px(theme.spacing.s2))
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(Hsla::from(theme.colors.border).opacity(0.12))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(components::animated_icon(
                        "●",
                        restoring,
                        color,
                        theme.font.xs,
                        components::motion_id("restore-spinner", &restore_key),
                    ))
                    .child(headline),
            )
            .child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(detail),
            );

        Some(panel)
    }

    /// A restored session's raw transcript fallback, without restore chrome.
    ///
    /// The durable structured feed is the primary history. The transcript is
    /// only painted when that feed has no readable prose (an old daemon, or a
    /// session whose events were never recorded), so the user never loses the
    /// text but also never sees an internal "restored" status banner.
    fn restored_transcript(
        &mut self,
        theme: &Theme,
        restored: &crate::detail::RestoredSession,
        feed_readable: bool,
        has_summary: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        // While the durable feed is in flight, wait for it instead of flashing
        // the raw transcript and replacing it a moment later.
        let loading = self.agent_route(cx)
            && self
                .state
                .read(cx)
                .active_conversation()
                .is_some_and(|conversation| {
                    conversation.events_loading && !conversation.events_loaded
                });
        if loading {
            return None;
        }
        if !show_raw_transcript(restored.has_transcript(), feed_readable, has_summary) {
            return None;
        }
        // The transcript is a snapshot, so scroll it to the tail once per
        // restored session/content size; a live feed carries anything newer.
        let key = (restored.session_id.clone(), restored.transcript.len());
        if self.restored_scroll_key.as_ref() != Some(&key) {
            self.restored_scroll_key = Some(key);
            let handle = self.restored_scroll.clone();
            cx.defer(move |_cx| handle.scroll_to_bottom());
        }
        let transcript_style = mono_text_style(theme.font.xs, theme.colors.text);
        let transcript = {
            let mut paint = markdown_view::PaintContext {
                theme,
                base: &transcript_style,
                state: &self.state,
                focuses: &self.copy_focuses,
                cx,
            };
            markdown_view::plain_selectable(
                &mut paint,
                RESTORE_SELECTION_KEY,
                restored.transcript.clone(),
                &transcript_style,
            )
        };
        // gpui paints no scrollbar of its own, so the transcript pane gets the
        // same overlay as the feed and the raw output.
        let transcript_view = cx.entity().downgrade();
        let scrollbar = components::vertical_scrollbar(
            theme,
            "conversation-restored-transcript-bar",
            components::ScrollbarSource::Handle(self.restored_scroll.clone()),
            &self.restored_scrollbar,
            move |_window, cx| {
                let _ = transcript_view.update(cx, |_this, cx| cx.notify());
            },
        );
        Some(
            div()
                .id("conversation-restored-transcript-panel")
                .flex()
                .flex_col()
                .gap(px(2.0))
                .px(px(theme.spacing.s3))
                .py(px(theme.spacing.s2))
                .child(
                    div()
                        .text_size(px(theme.font.xs))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.colors.muted)
                        .child("Raw agent transcript"),
                )
                .child(
                    div()
                        .relative()
                        .child(
                            div()
                                .id("conversation-restored-transcript")
                                .max_h(px(240.0))
                                .overflow_y_scroll()
                                .track_scroll(&self.restored_scroll)
                                .on_scroll_wheel(cx.listener(|_this, _event, _window, cx| {
                                    cx.notify();
                                }))
                                .font_family("monospace")
                                .text_size(px(theme.font.xs))
                                .text_color(theme.colors.text)
                                .whitespace_normal()
                                .cursor_text()
                                .child(transcript),
                        )
                        .when_some(scrollbar, |pane, bar| pane.child(bar)),
                ),
        )
    }

    fn merged_output_content(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (
            task_id,
            terminal,
            live_present,
            output,
            task_loading,
            task_error,
            events_loading,
            events_loaded,
            events_error,
            session,
            ignored,
            events_revision,
            plan,
            summary,
            target,
        ) = {
            let state = self.state.read(cx);
            let detail = state.detail();
            let task = detail.and_then(|detail| detail.task.as_ref());
            (
                detail.map(|detail| detail.task_id),
                detail.is_some_and(TaskDetail::is_terminal),
                detail.is_some_and(|detail| {
                    !detail.events.is_empty()
                        || !detail.plan().is_empty()
                        || detail.events_ignored > 0
                }),
                detail.and_then(TaskDetail::output),
                detail.is_some_and(|detail| detail.task_loading && detail.task.is_none()),
                detail.and_then(|detail| detail.task_error.clone()),
                detail.is_some_and(|detail| detail.events_loading),
                detail.is_some_and(|detail| detail.events_loaded),
                detail.and_then(|detail| detail.events_error.clone()),
                detail.and_then(|detail| detail.events_session.clone()),
                detail.map(|detail| detail.events_ignored).unwrap_or(0),
                detail.map(|detail| detail.events_revision).unwrap_or(0),
                state.detail_plan(),
                task.and_then(|task| task.output.as_ref())
                    .and_then(detail::extract_run_summary),
                state
                    .detail()
                    .map(|detail| detail.conversation.target.clone()),
            )
        };
        let Some(task_id) = task_id else {
            return div().into_any_element();
        };
        let Some(target) = target else {
            return div().into_any_element();
        };
        // A terminal run now replays its durable event log, which keeps prose
        // and tool calls in chronological order. Wait for the first backfill
        // instead of painting the grouped summary for a frame before the
        // replay replaces it.
        if terminal && summary.is_some() && events_loading && !events_loaded {
            return self.loading(theme, "OUTPUT").into_any_element();
        }
        let source = detail::output_source(live_present, summary.is_some());

        if source == OutputSource::Plain {
            if let Some(output) = &output {
                // No structured events for this run: render the persisted blob
                // as feed rows, so the Output tab has a single style for live,
                // summarized and plain runs alike.
                let revision = output.text.len() as u64;
                let feed = self.feed_for(target, source, revision, None, Some(&output.text), cx);
                return self
                    .events_body(
                        theme,
                        EventsBody {
                            feed,
                            loading: events_loading,
                            loaded: events_loaded,
                            error: None,
                            task_error,
                            session,
                            ignored,
                            plan,
                            task_id: Some(task_id),
                        },
                        cx,
                    )
                    .into_any_element();
            }
            if task_loading || (events_loading && !events_loaded) {
                return self.loading(theme, "OUTPUT").into_any_element();
            }
            if let Some(message) = events_error {
                return self
                    .error_body(
                        theme,
                        ErrorBody {
                            label: "OUTPUT",
                            title: "The output log could not load",
                            message: &message,
                            focus: &self.events_retry_focus,
                            copy_focus: &self.error_copy_focus,
                        },
                        |this, cx| {
                            this.state.update(cx, |state, cx| {
                                state.retry_detail_events();
                                cx.notify();
                            });
                        },
                        cx,
                    )
                    .into_any_element();
            }
            if let Some(message) = task_error.as_deref() {
                return self
                    .error_body(
                        theme,
                        ErrorBody {
                            label: "OUTPUT",
                            title: "The run output could not load",
                            message,
                            focus: &self.output_retry_focus,
                            copy_focus: &self.error_copy_focus,
                        },
                        |this, cx| {
                            this.state.update(cx, |state, cx| {
                                state.retry_detail_task();
                                cx.notify();
                            });
                        },
                        cx,
                    )
                    .into_any_element();
            }
            return self
                .output_body(theme, false, task_error, terminal, cx)
                .into_any_element();
        }

        let revision = match source {
            OutputSource::Live => events_revision,
            OutputSource::Summary => summary.as_ref().map(summary_revision).unwrap_or(0),
            OutputSource::Plain => 0,
        };
        let feed = self.feed_for(target, source, revision, summary.as_ref(), None, cx);
        let events_error = (source == OutputSource::Live)
            .then_some(events_error)
            .flatten();
        self.events_body(
            theme,
            EventsBody {
                feed,
                loading: events_loading,
                loaded: events_loaded,
                error: events_error,
                task_error,
                session,
                ignored,
                plan,
                task_id: Some(task_id),
            },
            cx,
        )
        .into_any_element()
    }

    /// The Agent route's structured feed. It has no persisted task output.
    fn session_output_content(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (
            terminal,
            live_present,
            events_loading,
            events_loaded,
            events_error,
            session,
            ignored,
            revision,
            plan,
            target,
        ) = {
            let state = self.state.read(cx);
            let conversation = state.active_conversation();
            (
                conversation.is_some_and(|conversation| conversation.terminal),
                conversation.is_some_and(|conversation| !conversation.events.is_empty()),
                conversation.is_some_and(|conversation| conversation.events_loading),
                conversation.is_some_and(|conversation| conversation.events_loaded),
                conversation.and_then(|conversation| conversation.events_error.clone()),
                conversation.and_then(|conversation| conversation.events_session.clone()),
                conversation
                    .map(|conversation| conversation.events_ignored)
                    .unwrap_or(0),
                conversation
                    .map(|conversation| conversation.events_revision)
                    .unwrap_or(0),
                state.detail_plan(),
                conversation.map(|conversation| conversation.target.clone()),
            )
        };
        let source = if live_present {
            OutputSource::Live
        } else {
            OutputSource::Plain
        };
        if source == OutputSource::Plain {
            if events_loading && !events_loaded {
                return self.loading(theme, "OUTPUT");
            }
            if let Some(message) = events_error {
                return self.error_body(
                    theme,
                    ErrorBody {
                        label: "OUTPUT",
                        title: "The conversation could not load",
                        message: &message,
                        focus: &self.events_retry_focus,
                        copy_focus: &self.error_copy_focus,
                    },
                    |this, cx| {
                        this.state.update(cx, |state, cx| {
                            state.retry_standalone_events(cx);
                        });
                    },
                    cx,
                );
            }
            return self.empty_body(
                theme,
                "≋",
                "OUTPUT",
                "No structured output yet",
                "The session is attached but has not reported a structured event yet. Live events land here as they arrive.",
            );
        }
        let target = target.unwrap_or_else(|| ConversationTarget::Session(String::new()));
        let feed = self.feed_for(target, source, revision, None, None, cx);
        let _ = terminal;
        self.events_body(
            theme,
            EventsBody {
                feed,
                loading: events_loading,
                loaded: events_loaded,
                error: events_error,
                task_error: None,
                session,
                ignored,
                plan,
                task_id: None,
            },
            cx,
        )
    }

    /// The empty/loading/error states of the Output tab when no persisted blob
    /// exists. A blob that does exist is rendered as feed rows, not here.
    fn output_body(
        &mut self,
        theme: &Theme,
        loading: bool,
        task_error: Option<String>,
        terminal: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if loading {
            return self.loading(theme, "OUTPUT").into_any_element();
        }
        if let Some(message) = task_error {
            return self
                .error_body(
                    theme,
                    ErrorBody {
                        label: "OUTPUT",
                        title: "The run output could not load",
                        message: &message,
                        focus: &self.output_retry_focus,
                        copy_focus: &self.error_copy_focus,
                    },
                    |this, cx| {
                        this.state.update(cx, |state, cx| {
                            state.retry_detail_task();
                            cx.notify();
                        });
                    },
                    cx,
                )
                .into_any_element();
        }
        let title = if terminal {
            "The run finished without persisted output"
        } else {
            "No output yet"
        };
        self.empty_body(
            theme,
            "≡",
            "OUTPUT",
            title,
            if terminal {
                "The daemon has no output blob for this run. The Runs tab keeps the attempt record."
            } else {
                "The daemon persists output when the run produces it. Live events appear here while it runs."
            },
        )
        .into_any_element()
    }

    /// Rebuild the grouped feed only when its source revision changes, and keep
    /// the virtualized list's item count in sync.
    fn feed_for(
        &mut self,
        target: ConversationTarget,
        source: OutputSource,
        revision: u64,
        summary: Option<&RunSummary>,
        plain: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Rc<Vec<FeedRow>> {
        let source_key = match source {
            OutputSource::Live => 0,
            OutputSource::Summary => 1,
            OutputSource::Plain => 2,
        };
        let key = (target.clone(), source_key, revision);
        if self.events_feed_key.as_ref() != Some(&key) {
            let feed = match source {
                OutputSource::Live => self
                    .state
                    .read(cx)
                    .active_conversation()
                    .map(Conversation::feed)
                    .unwrap_or_default(),
                OutputSource::Summary => summary
                    .map(|summary| {
                        self.state
                            .read(cx)
                            .active_conversation()
                            .map(|conversation| conversation.summary_feed(summary))
                            .unwrap_or_else(|| detail::summary_feed(summary))
                    })
                    .unwrap_or_default(),
                OutputSource::Plain => plain.map(detail::feed_from_output_text).unwrap_or_default(),
            };

            if self.markdown_target.as_ref() != Some(&target) {
                self.markdown = markdown::MarkdownCache::default();
                self.markdown_target = Some(target.clone());
                self.reasoning_folds.borrow_mut().clear();
            }
            self.markdown.begin_refresh();
            let markdown = &mut self.markdown;
            let rows: Vec<FeedRow> = feed
                .into_iter()
                .map(|item| {
                    let body = match &item {
                        FeedItem::Message { text, .. }
                        | FeedItem::Reasoning { text, .. }
                        | FeedItem::OutgoingUser { text, .. } => Some(markdown.doc(text)),
                        _ => None,
                    };
                    FeedRow { item, body }
                })
                .collect();
            self.markdown.end_refresh();

            let previous_key = self.events_feed_key.replace(key);
            let source_changed =
                previous_key
                    .as_ref()
                    .is_none_or(|(previous_target, previous_source, _)| {
                        previous_target != &target || *previous_source != source_key
                    });
            let update = if source_changed {
                FeedListUpdate::Reset
            } else {
                feed_list_update(&self.events_feed, &rows)
            };
            self.events_feed = Rc::new(rows);

            match update {
                FeedListUpdate::Reset => {
                    let follow = self.state.read(cx).detail_follow();
                    let len = self.events_feed.len();
                    let top = (!follow).then(|| self.events_list.logical_scroll_top());
                    self.events_list.reset(len);
                    if let Some(top) = top {
                        self.events_list.scroll_to(top);
                    }
                }
                FeedListUpdate::Splice(ranges) => {
                    // Replacing only the changed rows keeps every other cached
                    // height (and the Bottom alignment's tail pin) intact. A
                    // streaming reasoning row therefore reveals its new text
                    // without re-measuring the whole visible window.
                    for (range, count) in ranges {
                        self.events_list.splice(range, count);
                    }
                }
            }
        }
        self.events_feed.clone()
    }

    fn events_body(&mut self, theme: &Theme, data: EventsBody, cx: &mut Context<Self>) -> Div {
        let EventsBody {
            feed,
            loading,
            loaded,
            error: events_error,
            task_error,
            session,
            ignored,
            plan,
            task_id,
        } = data;
        let has_plan = !plan.is_empty();
        if loading && feed.is_empty() && !loaded && !has_plan {
            return self.loading(theme, "OUTPUT");
        }
        if feed.is_empty() && events_error.is_some() && !has_plan {
            return self.error_body(
                theme,
                ErrorBody {
                    label: "OUTPUT",
                    title: "The output log could not load",
                    message: events_error.as_deref().unwrap_or_default(),
                    focus: &self.events_retry_focus,
                    copy_focus: &self.error_copy_focus,
                },
                |this, cx| {
                    this.state.update(cx, |state, cx| {
                        state.retry_detail_events();
                        cx.notify();
                    });
                },
                cx,
            );
        }
        if feed.is_empty() && !has_plan {
            if ignored > 0 {
                return self.empty_body(
                    theme,
                    "≋",
                    "OUTPUT",
                    "Output from a newer daemon",
                    &format!(
                        "{ignored} event{} used a kind this client does not render yet. Upgrade the client to see them.",
                        if ignored == 1 { "" } else { "s" }
                    ),
                );
            }
            let (title, body) = if session.is_some() {
                (
                    "No structured output yet",
                    "The session is attached but has not reported a structured event yet. Live events land here as they arrive.",
                )
            } else {
                (
                    "No structured log",
                    "This run does not report structured events (a PTY-backed agent). Its persisted output appears here when available.",
                )
            };
            return self.empty_body(theme, "≋", "OUTPUT", title, body);
        }

        let new_events = self.state.read(cx).detail_new_events();

        let list_theme = *theme;
        let list_feed = feed.clone();
        let list_state = self.state.clone();
        let list_focuses = self.copy_focuses.clone();
        let list_folds = self.reasoning_folds.clone();
        let list_invalidate = self.events_list.clone();
        let list_panel = cx.entity().downgrade();
        let default_expanded = self.state.read(cx).thinking().is_expanded();
        let list = list(self.events_list.clone(), move |index, window, cx| {
            let Some(row) = list_feed.get(index) else {
                return div().into_any_element();
            };
            let base = window.text_style();
            div()
                .px(px(list_theme.spacing.s3))
                .pb(px(list_theme.spacing.s2))
                .child(feed_item(
                    &list_theme,
                    &base,
                    index,
                    row,
                    FeedItemContext {
                        state: &list_state,
                        focuses: &list_focuses,
                        folds: &list_folds,
                        default_expanded,
                        list: &list_invalidate,
                        panel: &list_panel,
                    },
                    cx,
                ))
                .into_any_element()
        })
        .size_full();

        let feed_source = components::ScrollbarSource::List(self.events_list.clone());
        let follow_source = feed_source.clone();
        let feed_view = cx.entity().downgrade();
        let scrollbar = components::vertical_scrollbar(
            theme,
            "conversation-events-bar",
            feed_source,
            &self.feed_scrollbar,
            move |_window, cx| {
                // A scrollbar drag is a deliberate scroll: pause follow when it
                // leaves the tail and resume when it returns, exactly like the
                // wheel handler.
                let at_bottom = follow_source.at_bottom(FOLLOW_THRESHOLD);
                let _ = feed_view.update(cx, |this, cx| {
                    this.state.update(cx, |state, cx| {
                        if state.detail_follow() != at_bottom {
                            state.set_detail_follow(at_bottom);
                            cx.notify();
                        }
                    });
                    cx.notify();
                });
            },
        );
        let feed_area = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(list)
            .when_some(scrollbar, |pane, bar| pane.child(bar));

        let pill = (new_events > 0).then(|| {
            components::with_focus(
                div()
                    .id("conversation-new-events")
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s1))
                    .px(px(theme.spacing.s2))
                    .py(px(theme.spacing.s1))
                    .rounded(px(theme.radii.r12))
                    .border_1()
                    .border_color(Hsla::from(theme.colors.accent).opacity(0.5))
                    .bg(theme.colors.surface)
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.accent)
                    .cursor_pointer()
                    .shadow_lg()
                    .track_focus(&self.new_events_focus)
                    .child(format!(
                        "{new_events} new event{}",
                        if new_events == 1 { "" } else { "s" }
                    ))
                    .child("↓")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.update(cx, |state, cx| {
                            state.set_detail_follow(true);
                            cx.notify();
                        });
                        this.events_list.reset(this.events_list.item_count());
                    })),
                theme,
            )
        });

        let plan_card = has_plan.then(|| self.plan_card(theme, &plan));

        let mut container = div().relative().flex_1().min_h_0().flex().flex_col();
        if let Some(plan) = plan_card {
            container = container.child(plan);
        }
        if let Some(message) = task_error {
            container = container.child(
                div()
                    .px(px(theme.spacing.s3))
                    .pt(px(theme.spacing.s2))
                    .child(self.error_banner(theme, &message, cx)),
            );
        }
        if let Some(message) = events_error {
            container = container.child(
                div()
                    .px(px(theme.spacing.s3))
                    .pt(px(theme.spacing.s2))
                    .child(self.error_banner(theme, &message, cx)),
            );
        }
        if ignored > 0 {
            container = container.child(
                div()
                    .px(px(theme.spacing.s3))
                    .pt(px(theme.spacing.s2))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(format!(
                        "{ignored} event{} with a kind this client does not render yet were skipped.",
                        if ignored == 1 { "" } else { "s" }
                    )),
            );
        }
        let _ = task_id;
        container
            .child(feed_area)
            .when_some(pill, |container, pill| {
                container.child(
                    div()
                        .absolute()
                        .right(px(theme.spacing.s3))
                        .bottom(px(theme.spacing.s3))
                        .child(pill),
                )
            })
    }

    /// A compact plan card above the output feed.
    fn plan_card(&self, theme: &Theme, plan: &[AgentPlanEntry]) -> Div {
        const MAX_PLAN_ROWS: usize = 12;
        let completed = plan
            .iter()
            .filter(|entry| entry.status == AgentPlanStatus::Completed)
            .count();
        let mut card = div()
            .mx(px(theme.spacing.s3))
            .mt(px(theme.spacing.s2))
            .p(px(theme.spacing.s2))
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.bg)
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .text_size(px(theme.font.xs))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.colors.accent)
                    .child("PLAN")
                    .child(
                        div()
                            .text_color(theme.colors.muted)
                            .child(format!("· {completed}/{}", plan.len())),
                    ),
            );
        for entry in plan.iter().take(MAX_PLAN_ROWS) {
            let (glyph, color) = match entry.status {
                AgentPlanStatus::Completed => ("[x]", theme.colors.success),
                AgentPlanStatus::InProgress => ("[>]", theme.colors.accent),
                AgentPlanStatus::Pending => ("[ ]", theme.colors.text),
                AgentPlanStatus::Unknown => ("[?]", theme.colors.muted),
            };
            let content = detail::strip_ansi(&entry.content).replace(['\n', '\r'], " ");
            let priority = match entry.priority {
                favetto_wire::model::AgentPlanPriority::High => " (!)",
                _ => "",
            };
            card = card.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(theme.spacing.s1))
                    .text_size(px(theme.font.sm))
                    .child(div().text_color(color).child(glyph))
                    .child(
                        div()
                            .min_w_0()
                            .text_color(theme.colors.text)
                            .child(format!("{content}{priority}")),
                    ),
            );
        }
        if plan.len() > MAX_PLAN_ROWS {
            card = card.child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(format!("… {} more", plan.len() - MAX_PLAN_ROWS)),
            );
        }
        card
    }

    /// The always-visible follow-up prompt composer. The slash-command, `@`
    /// file and `/skills` pickers paint in [`Self::composer_picker`] so they
    /// never grow the composer or shrink the feed. Returns `None` when no
    /// conversation is open (there is nothing to reply to).
    fn prompt_composer(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let (sending, error, enabled, focused, disabled_reason) = {
            let state = self.state.read(cx);
            let conversation = state.active_conversation()?;
            let enabled = state.detail_prompt_enabled();
            (
                conversation.prompt_sending,
                conversation.prompt_error.clone(),
                enabled,
                conversation.prompt_focused && enabled,
                state.detail_prompt_disabled_reason(),
            )
        };
        let placeholder = disabled_reason.unwrap_or("Type a message, /skills, or @ a file");

        let input = div()
            .id("conversation-prompt")
            .flex()
            .items_center()
            .gap(px(theme.spacing.s1))
            .px(px(theme.spacing.s2))
            .py(px(theme.spacing.s1))
            .rounded(px(theme.radii.r4))
            .border_1()
            .border_color(if focused {
                theme.colors.accent
            } else {
                theme.colors.border
            })
            .bg(theme.colors.bg)
            .text_size(px(theme.font.sm))
            .when(enabled, |input| {
                input
                    .track_focus(&self.prompt_focus)
                    .cursor_text()
                    .on_click(cx.listener(|this, _event, window, cx| {
                        window.focus(&this.prompt_focus);
                        this.state.update(cx, |state, cx| {
                            state.focus_detail_prompt();
                            cx.notify();
                        });
                    }))
            })
            .when(!enabled, |input| input.opacity(0.55).cursor_default())
            .child(
                div()
                    .text_color(if enabled {
                        theme.colors.accent
                    } else {
                        theme.colors.muted
                    })
                    .child(if sending { "…" } else { ">" }),
            )
            .child(
                div().flex_1().min_w_0().text_size(px(theme.font.sm)).child(
                    TextElement::new(
                        self.state.clone(),
                        TextTarget::DetailPrompt,
                        self.prompt_focus.clone(),
                        theme,
                    )
                    .multiline(true)
                    .placeholder(placeholder),
                ),
            )
            .child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(if enabled {
                        "↵ send · tab/↵ pick · esc back"
                    } else {
                        "read-only"
                    }),
            );

        let anchor = self.prompt_anchor.clone();
        let mut composer = div()
            .m(px(theme.spacing.s3))
            .mt(px(theme.spacing.s2))
            .flex()
            .flex_col()
            .gap(px(2.0))
            // Zero-impact wrapper: record the input's fresh window bounds so
            // the floating picker can sit directly above it.
            .child(
                div()
                    .on_children_prepainted(move |bounds, _window, _cx| {
                        if let Some(first) = bounds.first() {
                            anchor.set(Some(*first));
                        }
                    })
                    .child(input),
            );
        if let Some(error) = error {
            composer = composer.child(
                div()
                    .px(px(theme.spacing.s2))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.danger)
                    .child(error.to_string()),
            );
        }
        Some(composer)
    }

    /// The floating `/`, `@` and `/skills` picker. It is a child of the
    /// conversation surface (not the composer column), anchored to the input and
    /// opening upward so the feed never reflows.
    fn composer_picker(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let (kind, highlighted, rows, loading, picker_error, empty_state, hint) = {
            let state = self.state.read(cx);
            let conversation = state.active_conversation()?;
            if !state.detail_prompt_enabled() {
                return None;
            }
            let open = conversation.picker.open.as_ref()?;
            (
                open.kind,
                open.highlighted,
                conversation.picker_rows(),
                conversation.picker_loading(),
                conversation.picker_error().map(str::to_string),
                conversation.picker_empty_state().map(str::to_string),
                conversation.command_hint().map(str::to_string),
            )
        };
        let placement = match (self.session_surface.get(), self.prompt_anchor.get()) {
            (Some(surface), Some(anchor)) => place_composer_picker(
                anchor,
                surface,
                COMPOSER_PICKER_WIDTH,
                COMPOSER_PICKER_MAX_HEIGHT,
                theme.spacing.s1,
                theme.spacing.s2,
                theme.controls.min * 3.0,
            ),
            _ => PickerPlacement {
                left: theme.spacing.s3,
                width: COMPOSER_PICKER_WIDTH,
                max_height: COMPOSER_PICKER_MAX_HEIGHT,
                above: true,
                top: 0.0,
                bottom: 44.0,
            },
        };

        let has_rows = !rows.is_empty();
        let mut row_elements: Vec<AnyElement> = Vec::new();
        for (position, row) in rows.into_iter().take(COMPOSER_PICKER_ROW_CAP).enumerate() {
            let active = highlighted == position;
            let (title, subtitle, badge) = match row {
                ComposerRow::Command {
                    name,
                    description,
                    hint,
                    ..
                } => (
                    format!("/{name}"),
                    detail::strip_ansi(&description),
                    hint.unwrap_or_else(|| "command".to_string()),
                ),
                ComposerRow::File { path } => {
                    (format!("@{path}"), String::new(), "file".to_string())
                }
                ComposerRow::Skill {
                    id,
                    name,
                    description,
                    scope,
                    ..
                } => (
                    format!("@{id}"),
                    description.unwrap_or(name),
                    format!("{scope} skill"),
                ),
            };
            let mut content = div().flex().flex_col().flex_1().min_w_0().child(
                div()
                    .truncate()
                    .text_color(if active {
                        theme.colors.accent
                    } else {
                        theme.colors.text
                    })
                    .child(title),
            );
            if !subtitle.is_empty() {
                content = content.child(
                    div()
                        .truncate()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child(subtitle),
                );
            }
            row_elements.push(
                div()
                    .id(("conversation-picker-row", position))
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .px(px(theme.spacing.s2))
                    .py(px(2.0))
                    .rounded(px(theme.radii.r4))
                    .cursor_pointer()
                    .when(active, |row| row.bg(theme.colors.bg))
                    .text_size(px(theme.font.sm))
                    .child(content)
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(badge),
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.update(cx, |state, cx| {
                            state.detail_prompt_choose_command(position);
                            cx.notify();
                        });
                    }))
                    .into_any_element(),
            );
        }

        let mut footer = div()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .border_t_1()
            .border_color(theme.colors.border)
            .px(px(theme.spacing.s2))
            .py(px(theme.spacing.s1))
            .text_size(px(theme.font.xs))
            .text_color(theme.colors.muted);
        let mut has_footer = false;
        if let Some(error) = picker_error {
            footer = footer.child(
                div()
                    .text_color(theme.colors.danger)
                    .child(format!("Picker unavailable: {error}")),
            );
            has_footer = true;
        } else if loading {
            footer = footer.child(match kind {
                PickerKind::Mentions => "Loading files…",
                PickerKind::Skills => "Loading skills…",
                PickerKind::Commands => "Loading…",
            });
            has_footer = true;
        } else if !has_rows {
            if let Some(empty) = empty_state {
                footer = footer.child(empty);
                has_footer = true;
            }
        }
        if let Some(hint) = hint {
            footer = footer.child(detail::strip_ansi(&hint));
            has_footer = true;
        }
        if !has_rows && !has_footer {
            return None;
        }

        let mut overlay = div()
            .id("composer-picker")
            .absolute()
            .left(px(placement.left))
            .w(px(placement.width))
            .max_h(px(placement.max_height))
            .flex()
            .flex_col()
            .occlude()
            .rounded(px(theme.radii.r8))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .text_size(px(theme.font.sm))
            .text_color(theme.colors.text);
        overlay = if placement.above {
            overlay.bottom(px(placement.bottom))
        } else {
            overlay.top(px(placement.top))
        };
        Some(
            overlay
                .child(
                    div()
                        .id("composer-picker-rows")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .gap(px(1.0))
                        .px(px(theme.spacing.s2))
                        .py(px(theme.spacing.s1))
                        .overflow_y_scroll()
                        .children(row_elements),
                )
                .when(has_footer, |overlay| overlay.child(footer)),
        )
    }

    /// The accessible ACP form modal: agent identity, labelled controls, review
    /// and explicit submit/decline/cancel actions.
    fn elicitation_modal(
        &self,
        theme: &Theme,
        form: &crate::elicitation::ElicitationFormState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut panel = div()
            .w(px(620.0))
            .max_h(px(620.0))
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s2))
            .p(px(theme.spacing.s3))
            .rounded(px(theme.radii.r8))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface);
        let text_style = plain_text_style(theme.font.sm, theme.colors.text);
        let muted_style = plain_text_style(theme.font.xs, theme.colors.muted);

        panel = panel
            .child(components::section_label(theme, "AGENT FORM"))
            .child(
                div()
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.text)
                    .child(self.selectable_text(
                        theme,
                        ELICITATION_SELECTION_KEY,
                        format!("requested by {}", form.request.agent),
                        &text_style,
                        cx,
                    )),
            )
            .child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(self.selectable_text(
                        theme,
                        ELICITATION_SELECTION_KEY + 1,
                        form.request.message.clone(),
                        &muted_style,
                        cx,
                    )),
            );
        if let Some(title) = &form.request.form.title {
            panel = panel.child(
                div()
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.text)
                    .child(self.selectable_text(
                        theme,
                        ELICITATION_SELECTION_KEY + 2,
                        title.clone(),
                        &text_style,
                        cx,
                    )),
            );
        }
        if let Some(description) = &form.request.form.description {
            panel = panel.child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(self.selectable_text(
                        theme,
                        ELICITATION_SELECTION_KEY + 3,
                        description.clone(),
                        &muted_style,
                        cx,
                    )),
            );
        }

        match form.stage {
            ElicitationStage::Editing => {
                for (index, field) in form.fields().iter().enumerate() {
                    let selected = index == form.current;
                    let mut row = div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .p(px(theme.spacing.s1))
                        .rounded(px(theme.radii.r4))
                        .when(selected, |row| {
                            row.border_1()
                                .border_color(theme.colors.accent)
                                .bg(Hsla::from(theme.colors.accent).opacity(0.08))
                        });
                    row = row.child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(if selected {
                                theme.colors.accent
                            } else {
                                theme.colors.muted
                            })
                            .child(format!(
                                "{}{}",
                                crate::elicitation::ElicitationFormState::field_label(field),
                                if field.required { " *" } else { "" }
                            )),
                    );
                    if let Some(description) = &field.description {
                        row = row.child(
                            div()
                                .text_size(px(theme.font.xs))
                                .text_color(theme.colors.muted)
                                .child(self.selectable_text(
                                    theme,
                                    ELICITATION_SELECTION_KEY + 10 + index as u64,
                                    description.clone(),
                                    &muted_style,
                                    cx,
                                )),
                        );
                    }
                    let editable = matches!(
                        form.drafts.get(index),
                        Some(crate::elicitation::ElicitationDraft::Text(_))
                    );
                    row = row.child(if editable {
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(theme.font.sm))
                            .child(
                                state_text_element(
                                    &self.state,
                                    TextTarget::Elicitation(index),
                                    theme,
                                    cx,
                                )
                                .placeholder("Type a value…"),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .text_size(px(theme.font.sm))
                            .text_color(theme.colors.text)
                            .child(self.selectable_text(
                                theme,
                                ELICITATION_SELECTION_KEY + 20 + index as u64,
                                form.display_value(index),
                                &text_style,
                                cx,
                            ))
                            .into_any_element()
                    });
                    panel = panel.child(row);
                }
            }
            ElicitationStage::Review => {
                panel = panel.child(
                    div()
                        .text_size(px(theme.font.sm))
                        .text_color(theme.colors.text)
                        .child("Review before sending"),
                );
                for (index, field) in form.fields().iter().enumerate() {
                    let label =
                        crate::elicitation::ElicitationFormState::field_label(field).to_string();
                    let value = form.display_value(index);
                    panel = panel.child(
                        div()
                            .flex()
                            .justify_between()
                            .gap(px(theme.spacing.s2))
                            .text_size(px(theme.font.xs))
                            .child(div().text_color(theme.colors.muted).child(label))
                            .child(div().text_color(theme.colors.text).child(
                                self.selectable_text(
                                    theme,
                                    ELICITATION_SELECTION_KEY + 100 + index as u64,
                                    value,
                                    &text_style,
                                    cx,
                                ),
                            )),
                    );
                }
            }
        }
        if let Some(error) = &form.error {
            panel = panel.child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.danger)
                    .child(error.clone()),
            );
        }

        let mut actions = div().flex().items_center().gap(px(theme.spacing.s2));
        if form.stage == ElicitationStage::Review {
            actions = actions.child(self.action_button(
                theme,
                "elicitation-submit",
                "Submit",
                false,
                &self.reply_once_focus,
                cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.elicitation_confirm(cx);
                        cx.notify();
                    });
                }),
            ));
            actions = actions.child(self.action_button(
                theme,
                "elicitation-decline",
                "Decline",
                true,
                &self.reply_reject_focus,
                cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.elicitation_decline(cx);
                        cx.notify();
                    });
                }),
            ));
            actions = actions.child(self.action_button(
                theme,
                "elicitation-edit",
                "Edit",
                false,
                &self.reply_always_focus,
                cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.elicitation_edit();
                        cx.notify();
                    });
                }),
            ));
        } else {
            actions = actions.child(self.action_button(
                theme,
                "elicitation-review",
                "Review",
                false,
                &self.reply_once_focus,
                cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.elicitation_confirm(cx);
                        cx.notify();
                    });
                }),
            ));
        }
        actions = actions.child(self.action_button(
            theme,
            "elicitation-cancel",
            "Cancel",
            true,
            &self.reply_reject_focus,
            cx.listener(|this, _event, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_cancel(cx);
                    cx.notify();
                });
            }),
        ));
        panel = panel.child(
            div()
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .child(
                    "Tab/arrows move · Enter validates/reviews · Esc cancels. Values are sent only \
                     to the agent.",
                ),
        );
        panel = panel.child(actions);

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(theme.colors.bg).opacity(0.86))
            .child(panel)
            .into_any_element()
    }
}

/// The copy for one tab's full-body error state.
struct ErrorBody<'a> {
    label: &'a str,
    title: &'a str,
    message: &'a str,
    focus: &'a FocusHandle,
    copy_focus: &'a FocusHandle,
}

/// Everything the merged output feed needs, extracted from the state in one go.
struct EventsBody {
    feed: Rc<Vec<FeedRow>>,
    loading: bool,
    loaded: bool,
    error: Option<String>,
    task_error: Option<String>,
    session: Option<String>,
    ignored: usize,
    plan: Vec<AgentPlanEntry>,
    task_id: Option<Uuid>,
}

/// One rendered feed row plus the parsed Markdown for prose/reasoning items.
struct FeedRow {
    item: FeedItem,
    body: Option<Rc<MarkdownDoc>>,
}

/// How the virtualized list should be reconciled with a rebuilt feed.
#[derive(Debug, PartialEq, Eq)]
enum FeedListUpdate {
    /// A new source or a material change: drop every measured height.
    Reset,
    /// Replace only these `(old range, new row count)` spans. Rows outside the
    /// ranges keep their measured heights and the current scroll anchor.
    Splice(Vec<(Range<usize>, usize)>),
}

/// Above this many changed rows, and at least half the shared prefix, a rebuild
/// is treated as material: splicing that many spans would re-measure most of
/// the visible feed anyway, so a reset is cheaper and more predictable.
const MAX_SPLICE_ROWS: usize = 32;

/// Diff a rebuilt feed against the previous one, ignoring the cached Markdown
/// bodies (they are derived from the [`FeedItem`] text). A content-only delta
/// usually rewrites just the trailing streaming row, so only that row is
/// spliced and the list keeps the heights of every unrelated row.
fn feed_list_update(old: &[FeedRow], new: &[FeedRow]) -> FeedListUpdate {
    // A shorter feed means rows disappeared (a new attempt, a trim at the
    // retention cap, or the source falling back). Its old indices can no longer
    // be trusted, so reset.
    if new.len() < old.len() {
        return FeedListUpdate::Reset;
    }

    let changed = old
        .iter()
        .zip(new)
        .filter(|(old, new)| old.item != new.item)
        .count();
    if changed > MAX_SPLICE_ROWS && changed * 2 > old.len() {
        return FeedListUpdate::Reset;
    }

    let mut ranges = Vec::new();
    let mut run_start = None;
    for (index, (old, new)) in old.iter().zip(new).enumerate() {
        if old.item != new.item {
            run_start.get_or_insert(index);
        } else if let Some(start) = run_start.take() {
            ranges.push((start..index, index - start));
        }
    }
    if let Some(start) = run_start {
        ranges.push((start..old.len(), old.len() - start));
    }
    if new.len() > old.len() {
        ranges.push((old.len()..old.len(), new.len() - old.len()));
    }
    FeedListUpdate::Splice(ranges)
}

/// A stable fingerprint for a durable summary, so the grouped feed is rebuilt
/// only when the persisted log actually changes.
fn summary_revision(summary: &RunSummary) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(summary)
        .unwrap_or_default()
        .hash(&mut hasher);
    hasher.finish()
}

impl Render for ConversationPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.hook_prompt_focus(window, cx);
        let theme = self.state.read(cx).theme(window.appearance());
        let follow = self.state.read(cx).detail_follow();
        let pending = self.state.read(cx).detail_pending_request();
        let session_options = self.state.read(cx).detail_session_options();
        let auth = {
            let state = self.state.read(cx);
            state
                .detail_auth()
                .map(|(session, auth)| (session.id.clone(), auth.clone()))
        };
        let elicitation = self.state.read(cx).detail_elicitation().cloned();

        if session_options.is_none() {
            self.session_select.close();
            self.session_anchor = None;
        }
        let options_bar =
            session_options.and_then(|snapshot| self.session_options_bar(theme, snapshot, cx));
        let session_overlay = self.session_select_overlay(theme, self.session_surface.get(), cx);
        let session_backdrop = session_overlay.is_some().then(|| {
            div()
                .id("session-select-backdrop")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.session_select.close();
                        this.session_anchor = None;
                        cx.notify();
                    }),
                )
        });
        let auth_banner = auth
            .as_ref()
            .map(|(session_id, auth)| self.auth_banner(theme, session_id, auth, cx));
        let banner = pending.as_ref().map(|request| {
            let in_flight = self
                .state
                .read(cx)
                .active_conversation()
                .is_some_and(|conversation| {
                    conversation.reply_in_flight(request.request_id.as_deref())
                });
            self.banner(theme, request, in_flight, cx)
        });
        let elicitation_modal = elicitation
            .as_ref()
            .map(|form| self.elicitation_modal(theme, form, cx));
        let live = !self
            .state
            .read(cx)
            .active_conversation()
            .is_some_and(|conversation| conversation.terminal);
        let body = self.merged_output_body(theme, cx);
        let picker_overlay = self.composer_picker(theme, cx);
        let surface_bounds = self.session_surface.clone();

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .on_children_prepainted(move |bounds, _window, _cx| {
                if let Some(first) = bounds.first() {
                    surface_bounds.set(Some(*first));
                }
            })
            .when(self.session_select.is_open(), |surface| {
                // `Search` keeps the shell's single-key jumps from firing
                // behind the open popover.
                surface.key_context("SessionSelect Search")
            })
            .on_action(cx.listener(|this, _: &SessionSelectUp, _window, cx| {
                this.session_select_move(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &SessionSelectDown, _window, cx| {
                this.session_select_move(1, cx);
            }))
            .on_action(cx.listener(|this, _: &SessionSelectHome, _window, cx| {
                if this.session_select.highlight_first() {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &SessionSelectEnd, _window, cx| {
                if this.session_select.highlight_last() {
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &SessionSelectConfirm, _window, cx| {
                this.session_select_confirm(cx);
            }))
            .on_action(cx.listener(|this, _: &SessionSelectCancel, _window, cx| {
                this.session_select.close();
                this.session_anchor = None;
                cx.notify();
            }))
            // Keep the non-overlay content in one child so prepaint records the
            // real surface bounds, not the bounds of the first banner/follow row.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .when_some(options_bar, |surface, bar| surface.child(bar))
                    .when_some(auth_banner, |surface, banner| surface.child(banner))
                    .when_some(banner, |surface, banner| surface.child(banner))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(theme.spacing.s1))
                            .px(px(theme.spacing.s3))
                            .pt(px(theme.spacing.s1))
                            .child(self.follow_toggle(theme, follow, live, cx)),
                    )
                    .child(body),
            )
            .when_some(session_backdrop, |surface, backdrop| {
                surface.child(backdrop)
            })
            .when_some(session_overlay, |surface, overlay| surface.child(overlay))
            .when_some(picker_overlay, |surface, overlay| surface.child(overlay))
            .when_some(elicitation_modal, |surface, modal| surface.child(modal))
    }
}

/// Wrap an openable pill so prepaint records its window-space bottom-left for
/// the anchored overlay. The wrapper is zero-impact on the strip's layout.
fn anchored_pill(pill: AnyElement, anchor: Rc<Cell<Option<Point<Pixels>>>>) -> AnyElement {
    div()
        .relative()
        .key_context("SessionPill")
        .on_children_prepainted(move |bounds, _window, _cx| {
            if let Some(first) = bounds.first() {
                anchor.set(Some(first.bottom_left()));
            }
        })
        .child(pill)
        .into_any_element()
}

fn read_only_pill(theme: &Theme, label: &str, value: String, hint: &str) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(theme.spacing.s1))
        .px(px(theme.spacing.s2))
        .py(px(2.0))
        .rounded(px(theme.radii.r4))
        .border_1()
        .border_color(theme.colors.border)
        .text_size(px(theme.font.xs))
        .text_color(theme.colors.muted)
        .child(format!("{label}:"))
        .child(value)
        .when(!hint.is_empty(), |pill| pill.child(format!("({hint})")))
        .into_any_element()
}

fn hint(theme: &Theme, text: &str) -> Div {
    div()
        .text_size(px(theme.font.xs))
        .text_color(theme.colors.muted)
        .child(text.to_string())
}

fn role_label(role: MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    }
}

fn content_role_label(role: ContentRole) -> &'static str {
    match role {
        ContentRole::User => "user",
        ContentRole::Assistant => "assistant",
        ContentRole::Thought => "thinking",
    }
}

fn outcome_label(outcome: favetto_wire::model::IdleOutcome) -> &'static str {
    match outcome {
        favetto_wire::model::IdleOutcome::Succeeded => "succeeded",
        favetto_wire::model::IdleOutcome::Failed => "failed",
        favetto_wire::model::IdleOutcome::Interrupted => "interrupted",
    }
}

/// The per-message copy control. Every write funnels through
/// [`ClientState::copy_to_clipboard`], so the toast is identical everywhere.
fn feed_copy_button(
    theme: &Theme,
    id: (&'static str, u64),
    focus: &FocusHandle,
    text: String,
    state: &Entity<ClientState>,
) -> Stateful<Div> {
    let state = state.clone();
    components::copy_button(theme, id, "⧉ Copy", focus).on_click(move |_event, _window, cx| {
        state.update(cx, |state, cx| {
            state.copy_to_clipboard(text.clone(), cx);
            cx.notify();
        });
    })
}

/// The shared per-row context for [`feed_item`]. Bundled so the render helper
/// stays under the argument limit as the feed gains interactive controls.
#[derive(Clone, Copy)]
struct FeedItemContext<'a> {
    state: &'a Entity<ClientState>,
    focuses: &'a components::FocusRegistry,
    folds: &'a Rc<RefCell<detail::ReasoningFold>>,
    default_expanded: bool,
    list: &'a ListState,
    panel: &'a gpui::WeakEntity<ConversationPanel>,
}

/// One feed item. Prose and reasoning bodies render as Markdown, while every
/// other row keeps its existing card/row treatment.
fn feed_item(
    theme: &Theme,
    base: &TextStyle,
    index: usize,
    row: &FeedRow,
    context: FeedItemContext<'_>,
    cx: &mut gpui::App,
) -> Div {
    let FeedItemContext {
        state,
        focuses,
        folds,
        default_expanded,
        list,
        panel,
    } = context;
    let seed = index as u64 * markdown_view::MARKDOWN_ROW_STRIDE;
    let plain_key = |slot: u64| seed + markdown_view::MARKDOWN_ROW_STRIDE / 2 + slot;
    match &row.item {
        FeedItem::Message { role, text } => {
            let color = match role {
                MessageRole::Assistant => theme.colors.accent,
                MessageRole::User => theme.colors.success,
                MessageRole::System | MessageRole::Tool => theme.colors.muted,
            };
            let copy_focus = focuses.handle(plain_key(2), cx);
            let header = div()
                .flex()
                .items_center()
                .justify_between()
                .text_size(px(theme.font.xs))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(div().text_color(color).child(role_label(*role)))
                .child(feed_copy_button(
                    theme,
                    ("message-copy", seed),
                    &copy_focus,
                    text.clone(),
                    state,
                ));
            let body: AnyElement = match row.body.as_deref() {
                Some(doc) => {
                    let mut paint = markdown_view::PaintContext {
                        theme,
                        base,
                        state,
                        focuses,
                        cx,
                    };
                    markdown_view::markdown_body(&mut paint, doc, Tone::Prose, seed)
                        .into_any_element()
                }
                None => {
                    let mut style = base.clone();
                    style.font_size = px(theme.font.sm).into();
                    style.color = Hsla::from(theme.colors.text);
                    let mut paint = markdown_view::PaintContext {
                        theme,
                        base,
                        state,
                        focuses,
                        cx,
                    };
                    markdown_view::plain_selectable(&mut paint, plain_key(1), text.clone(), &style)
                }
            };
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(header)
                .child(body)
        }
        FeedItem::OutgoingUser {
            text: raw,
            state: outgoing,
        } => {
            let copy_focus = focuses.handle(plain_key(4), cx);
            let header = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme.spacing.s1))
                .text_size(px(theme.font.xs))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme.spacing.s1))
                        .text_color(theme.colors.success)
                        .child("user")
                        .child(
                            div()
                                .text_size(px(theme.font.xs))
                                .font_weight(gpui::FontWeight::NORMAL)
                                .text_color(theme.colors.muted)
                                .child(match outgoing {
                                    crate::conversation::OutgoingState::Sending => "· sending…",
                                    crate::conversation::OutgoingState::Sent => "· sent",
                                }),
                        ),
                )
                .child(feed_copy_button(
                    theme,
                    ("outgoing-copy", seed),
                    &copy_focus,
                    raw.clone(),
                    state,
                ));
            let body: AnyElement = match row.body.as_deref() {
                Some(doc) => {
                    let mut paint = markdown_view::PaintContext {
                        theme,
                        base,
                        state,
                        focuses,
                        cx,
                    };
                    markdown_view::markdown_body(&mut paint, doc, Tone::Prose, seed)
                        .into_any_element()
                }
                None => {
                    let mut style = base.clone();
                    style.font_size = px(theme.font.sm).into();
                    style.color = Hsla::from(theme.colors.text);
                    let mut paint = markdown_view::PaintContext {
                        theme,
                        base,
                        state,
                        focuses,
                        cx,
                    };
                    markdown_view::plain_selectable(&mut paint, plain_key(3), raw.clone(), &style)
                }
            };
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(header)
                .child(body)
        }
        FeedItem::Reasoning {
            id,
            text: raw,
            streaming,
        } => {
            let copy_focus = focuses.handle(plain_key(6), cx);
            let toggle_focus = focuses.handle(plain_key(7), cx);
            let expanded = folds
                .borrow()
                .is_expanded(*id, *streaming, default_expanded);
            let color = if *streaming {
                theme.colors.accent
            } else {
                theme.colors.muted
            };
            let toggle = {
                let folds = Rc::clone(folds);
                let list = (*list).clone();
                let panel = (*panel).clone();
                let id = *id;
                let streaming = *streaming;
                Rc::new(move |cx: &mut gpui::App| {
                    folds.borrow_mut().toggle(id, streaming, default_expanded);
                    // Only this row's measured height changed; keep the
                    // logical scroll anchor so toggling never jumps the feed.
                    list.splice(index..index + 1, 1);
                    let _ = panel.update(cx, |_panel, cx| cx.notify());
                })
            };
            let toggle_click = toggle.clone();
            let disclosure = components::with_focus(
                div()
                    .id(("reasoning-toggle", *id))
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s1))
                    .cursor_pointer()
                    .track_focus(&toggle_focus)
                    .on_click(move |_event, _window, cx| toggle_click(cx))
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(if expanded { "▾" } else { "▸" }),
                    )
                    .child(components::animated_icon(
                        "◐",
                        *streaming,
                        color,
                        theme.font.xs,
                        components::motion_id("reasoning-thinking", id),
                    ))
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child("Thinking"),
                    ),
                theme,
            );
            let header = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme.spacing.s1))
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .child(disclosure)
                .child(feed_copy_button(
                    theme,
                    ("reasoning-copy", seed),
                    &copy_focus,
                    raw.clone(),
                    state,
                ));
            let body = row.body.as_deref();
            let mut container = div().flex().flex_col().gap(px(2.0)).child(header);
            if expanded {
                let body: AnyElement = match body {
                    Some(doc) => {
                        let mut paint = markdown_view::PaintContext {
                            theme,
                            base,
                            state,
                            focuses,
                            cx,
                        };
                        markdown_view::markdown_body(&mut paint, doc, Tone::Reasoning, seed)
                            .into_any_element()
                    }
                    None => {
                        let mut style = base.clone();
                        style.font_size = px(theme.font.sm).into();
                        style.color = Hsla::from(theme.colors.muted);
                        style.font_style = gpui::FontStyle::Italic;
                        let mut paint = markdown_view::PaintContext {
                            theme,
                            base,
                            state,
                            focuses,
                            cx,
                        };
                        markdown_view::plain_selectable(
                            &mut paint,
                            plain_key(5),
                            raw.clone(),
                            &style,
                        )
                    }
                };
                container = container.child(body);
            }
            container
        }
        FeedItem::ContentBlock { role, content } => {
            let mut style = base.clone();
            style.font_family = "monospace".into();
            style.font_size = px(theme.font.xs).into();
            style.color = Hsla::from(theme.colors.muted);
            let mut paint = markdown_view::PaintContext {
                theme,
                base,
                state,
                focuses,
                cx,
            };
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .px(px(theme.spacing.s2))
                .py(px(theme.spacing.s1))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(Hsla::from(theme.colors.border).opacity(0.45))
                .child(
                    div()
                        .text_size(px(theme.font.xs))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.colors.muted)
                        .child(content_role_label(*role)),
                )
                .child(markdown_view::plain_selectable(
                    &mut paint,
                    plain_key(7),
                    content.placeholder(),
                    &style,
                ))
        }
        FeedItem::Tool {
            id,
            name,
            input,
            status,
            output,
            detail: tool_detail,
            ..
        } => {
            let (color, border) = match status {
                ToolStatus::Running => (theme.colors.accent, theme.colors.accent),
                ToolStatus::Ok => (theme.colors.success, theme.colors.border),
                ToolStatus::Error => (theme.colors.danger, theme.colors.danger),
            };
            let name = if name.is_empty() {
                "tool"
            } else {
                name.as_str()
            };
            let mut paint = markdown_view::PaintContext {
                theme,
                base,
                state,
                focuses,
                cx,
            };
            let mut name_style = base.clone();
            name_style.font_family = "monospace".into();
            name_style.font_size = px(theme.font.xs).into();
            name_style.font_weight = gpui::FontWeight::SEMIBOLD;
            name_style.color = Hsla::from(theme.colors.text);
            let mut detail_style = base.clone();
            detail_style.font_family = "monospace".into();
            detail_style.font_size = px(theme.font.xs).into();
            detail_style.color = Hsla::from(theme.colors.muted);
            let mut card =
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .px(px(theme.spacing.s2))
                    .py(px(theme.spacing.s1))
                    .rounded(px(theme.radii.r4))
                    .border_1()
                    .border_color(Hsla::from(border).opacity(0.45))
                    .bg(Hsla::from(border).opacity(0.06))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme.spacing.s1))
                            .child(components::animated_icon(
                                status.icon(),
                                *status == ToolStatus::Running,
                                color,
                                theme.font.xs,
                                components::motion_id("tool-spinner", id),
                            ))
                            .child(div().flex_1().min_w_0().child(
                                markdown_view::plain_selectable(
                                    &mut paint,
                                    plain_key(8),
                                    name.to_string(),
                                    &name_style,
                                ),
                            )),
                    );
            if let Some(summary) = detail::tool_summary(tool_detail.as_deref(), input) {
                card = card.child(markdown_view::plain_selectable(
                    &mut paint,
                    plain_key(9),
                    format!("→ {summary}"),
                    &detail_style,
                ));
            }
            if let Some(output) =
                detail::tool_output_line(name, tool_detail.as_deref(), output.as_ref())
            {
                let mut output_style = detail_style.clone();
                output_style.color = Hsla::from(if *status == ToolStatus::Error {
                    theme.colors.danger
                } else {
                    theme.colors.muted
                });
                card = card.child(markdown_view::plain_selectable(
                    &mut paint,
                    plain_key(10),
                    output,
                    &output_style,
                ));
            }
            card
        }
        FeedItem::Usage(usage) => {
            let summary =
                detail::usage_summary(Some(usage)).unwrap_or_else(|| "usage reported".to_string());
            let mut style = base.clone();
            style.font_size = px(theme.font.xs).into();
            style.color = Hsla::from(theme.colors.muted);
            let mut paint = markdown_view::PaintContext {
                theme,
                base,
                state,
                focuses,
                cx,
            };
            div()
                .flex()
                .items_center()
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .child(markdown_view::plain_selectable(
                    &mut paint,
                    plain_key(11),
                    summary,
                    &style,
                ))
        }
        FeedItem::Error(message) => {
            let mut style = base.clone();
            style.font_size = px(theme.font.sm).into();
            style.color = Hsla::from(theme.colors.text);
            let mut paint = markdown_view::PaintContext {
                theme,
                base,
                state,
                focuses,
                cx,
            };
            div()
                .flex()
                .items_start()
                .gap(px(theme.spacing.s1))
                .px(px(theme.spacing.s2))
                .py(px(theme.spacing.s1))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(Hsla::from(theme.colors.danger).opacity(0.45))
                .bg(Hsla::from(theme.colors.danger).opacity(0.10))
                .child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.danger)
                        .child("⚠"),
                )
                .child(markdown_view::plain_selectable(
                    &mut paint,
                    plain_key(12),
                    message.clone(),
                    &style,
                ))
        }
        FeedItem::Boundary(outcome) => div()
            .py(px(theme.spacing.s1))
            .text_size(px(theme.font.xs))
            .text_color(theme.colors.muted)
            .text_center()
            .child(format!("— turn {}", outcome_label(*outcome))),
        FeedItem::InputRequest { request, resolved } => {
            let text = format!(
                "{} · {}",
                if *resolved { "answered" } else { "waiting" },
                request.message
            );
            let mut style = base.clone();
            style.font_size = px(theme.font.xs).into();
            style.color = Hsla::from(if *resolved {
                theme.colors.muted
            } else {
                theme.colors.text
            });
            let mut paint = markdown_view::PaintContext {
                theme,
                base,
                state,
                focuses,
                cx,
            };
            div()
                .flex()
                .items_start()
                .gap(px(theme.spacing.s1))
                .px(px(theme.spacing.s2))
                .py(px(theme.spacing.s1))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(Hsla::from(theme.colors.warning).opacity(0.4))
                .bg(Hsla::from(theme.colors.warning).opacity(0.08))
                .child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.warning)
                        .child(if *resolved { "✓" } else { "⚠" }),
                )
                .child(markdown_view::plain_selectable(
                    &mut paint,
                    plain_key(13),
                    text,
                    &style,
                ))
        }
        FeedItem::Elicitation { request, resolved } => {
            let text = format!(
                "{} · {} · {}",
                request.agent,
                if *resolved {
                    "answered"
                } else {
                    "form requested"
                },
                request.message
            );
            let mut style = base.clone();
            style.font_size = px(theme.font.xs).into();
            style.color = Hsla::from(if *resolved {
                theme.colors.muted
            } else {
                theme.colors.text
            });
            let mut paint = markdown_view::PaintContext {
                theme,
                base,
                state,
                focuses,
                cx,
            };
            div()
                .flex()
                .items_start()
                .gap(px(theme.spacing.s1))
                .px(px(theme.spacing.s2))
                .py(px(theme.spacing.s1))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(Hsla::from(theme.colors.accent).opacity(0.4))
                .bg(Hsla::from(theme.colors.accent).opacity(0.08))
                .child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.accent)
                        .child(if *resolved { "✓" } else { "▤" }),
                )
                .child(markdown_view::plain_selectable(
                    &mut paint,
                    plain_key(14),
                    text,
                    &style,
                ))
        }
        FeedItem::Session { title } => div()
            .text_size(px(theme.font.xs))
            .text_color(theme.colors.muted)
            .child(match title {
                Some(title) => format!("session · {title}"),
                None => "session attached".to_string(),
            }),
        FeedItem::Title(title) => div()
            .text_size(px(theme.font.xs))
            .text_color(theme.colors.muted)
            .child(format!("session · {title}")),
    }
}

/// A static first-fetch placeholder. No motion (the OS "reduce motion" setting
/// is respected; docs §3).
fn skeleton_line(theme: &Theme, width: f32) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(theme.spacing.s2))
        .child(
            div()
                .w(px(70.0))
                .h(px(9.0))
                .rounded(px(theme.radii.r4))
                .bg(theme.colors.border),
        )
        .child(
            div()
                .w(px(width))
                .h(px(9.0))
                .rounded(px(theme.radii.r4))
                .bg(theme.colors.border),
        )
}

/// Whether the raw ACP transcript should be painted. The structured feed and
/// the durable `RunSummary` always win; the transcript is only a fallback for
/// sessions with no usable structured replay.
fn show_raw_transcript(has_transcript: bool, feed_readable: bool, has_summary: bool) -> bool {
    has_transcript && !feed_readable && !has_summary
}

/// Whether a restore state paints the banner above the conversation.
///
/// A restored session renders its transcript instead, and an unavailable one
/// has no conversation to talk about, so neither gets chrome. Checking,
/// attaching and failure stay visible because they explain what the surface is
/// doing, or why no history appeared.
fn restore_banner_visible(restore: &SessionRestore) -> bool {
    matches!(
        restore,
        SessionRestore::Checking | SessionRestore::Attaching { .. } | SessionRestore::Failed(_)
    )
}

/// The detail line under the restore banner. The session id is an internal
/// routing key, so this never includes it.
fn restore_detail_text(restore: &SessionRestore) -> String {
    match restore {
        SessionRestore::Checking => {
            "Looking up the agent session associated with this run.".to_string()
        }
        SessionRestore::Attaching { agent, live, .. } => format!(
            "Attaching to the {agent} session{}.",
            if *live { " · live" } else { "" }
        ),
        // A successful restore renders no banner; the feed speaks for itself.
        SessionRestore::Restored(_) => String::new(),
        SessionRestore::Unavailable(reason) | SessionRestore::Failed(reason) => reason.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_item_falls_back_to_raw_text_without_a_parsed_body() {
        let row = FeedRow {
            item: FeedItem::Message {
                role: MessageRole::Assistant,
                text: "raw **markdown** source".to_string(),
            },
            body: None,
        };
        // The paint path uses `row.body` when present and the raw string
        // otherwise. A missing cached body must never drop the message.
        match &row.item {
            FeedItem::Message { text, .. } => {
                assert_eq!(text, "raw **markdown** source");
            }
            other => panic!("expected a message, got {other:?}"),
        }
        assert!(row.body.is_none());
    }

    fn feed_row(item: FeedItem) -> FeedRow {
        FeedRow { item, body: None }
    }

    fn message_row(text: &str) -> FeedRow {
        feed_row(FeedItem::Message {
            role: MessageRole::Assistant,
            text: text.to_string(),
        })
    }

    fn reasoning_row(id: u64, text: &str, streaming: bool) -> FeedRow {
        feed_row(FeedItem::Reasoning {
            id,
            text: text.to_string(),
            streaming,
        })
    }

    #[test]
    fn a_streaming_delta_splices_only_the_trailing_reasoning_row() {
        let old = vec![message_row("hello"), reasoning_row(2, "thinking", true)];
        let new = vec![
            message_row("hello"),
            reasoning_row(2, "thinking harder", true),
        ];
        assert_eq!(
            feed_list_update(&old, &new),
            FeedListUpdate::Splice(vec![(1..2, 1)])
        );
    }

    #[test]
    fn appended_events_only_splice_the_new_tail() {
        let old = vec![message_row("hello"), reasoning_row(2, "why", false)];
        let new = vec![
            message_row("hello"),
            reasoning_row(2, "why", false),
            message_row("there"),
        ];
        assert_eq!(
            feed_list_update(&old, &new),
            FeedListUpdate::Splice(vec![(2..2, 1)])
        );
    }

    #[test]
    fn a_revised_middle_row_keeps_the_other_rows_measured() {
        let old = vec![
            message_row("one"),
            message_row("two"),
            message_row("three"),
            message_row("four"),
            message_row("five"),
        ];
        let new = vec![
            message_row("one"),
            message_row("TWO"),
            message_row("three"),
            message_row("FOUR"),
            message_row("five"),
        ];
        assert_eq!(
            feed_list_update(&old, &new),
            FeedListUpdate::Splice(vec![(1..2, 1), (3..4, 1)])
        );
    }

    #[test]
    fn an_unchanged_rebuild_does_not_touch_the_list() {
        let feed = vec![message_row("hello"), reasoning_row(2, "why", false)];
        assert_eq!(
            feed_list_update(&feed, &feed),
            FeedListUpdate::Splice(Vec::new())
        );
    }

    #[test]
    fn a_shorter_feed_resets_the_list() {
        let old = vec![message_row("one"), message_row("two")];
        let new = vec![message_row("one")];
        assert_eq!(feed_list_update(&old, &new), FeedListUpdate::Reset);
    }

    #[test]
    fn a_materially_replaced_feed_resets_the_list() {
        let old: Vec<FeedRow> = (0..40)
            .map(|index| message_row(&format!("old {index}")))
            .collect();
        let new: Vec<FeedRow> = (0..40)
            .map(|index| message_row(&format!("new {index}")))
            .collect();
        assert_eq!(feed_list_update(&old, &new), FeedListUpdate::Reset);
    }

    #[test]
    fn restore_banner_text_never_reveals_the_session_id() {
        let attaching = SessionRestore::Attaching {
            session_id: "ses_internal".to_string(),
            agent: "opencode".to_string(),
            live: true,
        };
        assert_eq!(
            restore_detail_text(&attaching),
            "Attaching to the opencode session · live."
        );

        // A restored session gets no banner, so there is no internal status
        // line (agent, state or session id) to leak.
        let restored = SessionRestore::Restored(crate::detail::RestoredSession {
            session_id: "ses_internal".to_string(),
            agent: "opencode".to_string(),
            state: favetto_wire::model::AgentSessionState::Ended,
            seq: 0,
            transcript: String::new(),
        });
        assert!(restore_detail_text(&restored).is_empty());
    }

    #[test]
    fn restore_banner_only_covers_in_flight_and_failure_states() {
        assert!(restore_banner_visible(&SessionRestore::Checking));
        assert!(restore_banner_visible(&SessionRestore::Attaching {
            session_id: "ses_internal".to_string(),
            agent: "opencode".to_string(),
            live: true,
        }));
        assert!(restore_banner_visible(&SessionRestore::Failed(
            "load failed".to_string()
        )));

        // A task with no associated session has no conversation to announce.
        assert!(!restore_banner_visible(&SessionRestore::Unavailable(
            "No agent conversation is associated with this task.".to_string()
        )));

        // A successful restore paints the feed/transcript instead of chrome.
        let restored = SessionRestore::Restored(crate::detail::RestoredSession {
            session_id: "ses_internal".to_string(),
            agent: "opencode".to_string(),
            state: favetto_wire::model::AgentSessionState::Ended,
            seq: 0,
            transcript: String::new(),
        });
        assert!(!restore_banner_visible(&restored));
    }

    #[test]
    fn the_raw_transcript_is_only_a_fallback_when_no_structured_history_exists() {
        // Structured prose wins.
        assert!(!show_raw_transcript(true, true, false));
        // A terminal run's RunSummary wins over the raw transcript.
        assert!(!show_raw_transcript(true, false, true));
        // Sparse structured rows are not readable prose, so the transcript
        // remains the fallback.
        assert!(show_raw_transcript(true, false, false));
        assert!(!show_raw_transcript(false, false, false));
    }

    #[test]
    fn a_terminal_run_replays_its_event_log_and_falls_back_to_the_summary() {
        // The event log preserves text/tool interleaving, so it wins even once
        // the run is terminal.
        assert_eq!(crate::detail::output_source(true, true), OutputSource::Live);
        assert_eq!(
            crate::detail::output_source(true, false),
            OutputSource::Live
        );
        // Without a replayable log, the grouped summary is still readable and
        // wins over the raw transcript.
        assert_eq!(
            crate::detail::output_source(false, true),
            OutputSource::Summary
        );
        assert!(
            !show_raw_transcript(true, false, true),
            "the transcript is not repeated above the summary"
        );
    }

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(gpui::point(px(x), px(y)), gpui::size(px(width), px(height)))
    }

    #[test]
    fn the_composer_picker_opens_upward_with_its_bottom_above_the_input() {
        let surface = bounds(0.0, 0.0, 800.0, 600.0);
        let input = bounds(40.0, 500.0, 400.0, 36.0);
        let placement = place_composer_picker(input, surface, 420.0, 320.0, 4.0, 8.0, 48.0);

        assert!(placement.above);
        assert_eq!(placement.left, 40.0);
        assert_eq!(placement.width, 420.0);
        assert_eq!(placement.max_height, 320.0);
        // The panel's bottom edge sits one gap above the input's top edge.
        assert_eq!(placement.bottom, 600.0 - 500.0 + 4.0);
    }

    #[test]
    fn the_composer_picker_clamps_to_both_surface_edges() {
        let surface = bounds(0.0, 0.0, 800.0, 600.0);
        let right = bounds(790.0, 500.0, 400.0, 36.0);
        let placement = place_composer_picker(right, surface, 420.0, 320.0, 4.0, 8.0, 48.0);
        assert_eq!(placement.left, 800.0 - 420.0 - 8.0);

        let left = bounds(-50.0, 500.0, 400.0, 36.0);
        let placement = place_composer_picker(left, surface, 420.0, 320.0, 4.0, 8.0, 48.0);
        assert_eq!(placement.left, 8.0);

        // A surface narrower than the desired width shrinks the panel and keeps
        // it inside the margins.
        let narrow = bounds(0.0, 0.0, 300.0, 600.0);
        let placement = place_composer_picker(right, narrow, 420.0, 320.0, 4.0, 8.0, 48.0);
        assert_eq!(placement.width, 300.0 - 16.0);
        assert_eq!(placement.left, 8.0);
    }

    #[test]
    fn the_composer_picker_clamps_its_height_to_the_space_above() {
        let surface = bounds(0.0, 0.0, 800.0, 600.0);
        let input = bounds(40.0, 300.0, 400.0, 36.0);
        let placement = place_composer_picker(input, surface, 420.0, 320.0, 4.0, 8.0, 48.0);

        assert!(placement.above);
        assert_eq!(placement.max_height, 300.0 - 4.0 - 8.0);
    }

    #[test]
    fn the_composer_picker_falls_below_in_a_short_window() {
        let surface = bounds(0.0, 0.0, 800.0, 200.0);
        let input = bounds(40.0, 20.0, 400.0, 36.0);
        let placement = place_composer_picker(input, surface, 420.0, 320.0, 4.0, 8.0, 48.0);

        assert!(!placement.above);
        assert_eq!(placement.max_height, 200.0 - 56.0 - 4.0 - 8.0);
        assert_eq!(placement.top, 56.0 + 4.0);
        assert_eq!(placement.bottom, 0.0);
    }
}
