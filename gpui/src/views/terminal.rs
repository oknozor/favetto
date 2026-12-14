//! The bottom-docked local terminal panel.
//!
//! The model (tabs, cwd rule, status) and the PTY/VTE runtime live in
//! [`crate::terminal`] and [`crate::terminal_runtime`]; this module is the GPUI
//! surface. It owns the session's panel entity, paints the emulator grid, and
//! translates keys/selection/clipboard into the PTY.
//!
//! The terminal is local to this process (docs/design/workspace-ui.md §10). It
//! never goes through the daemon, and a remote-only checkout is an explicit
//! error state rather than a silent fallback.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Point as GridPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::viewport_to_point;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use gpui::{
    canvas, div, fill, point, prelude::*, px, AnyElement, App, Bounds, Context, DispatchPhase, Div,
    ElementInputHandler, Entity, FocusHandle, FontStyle, FontWeight, Hsla, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Render, ScrollWheelEvent,
    SharedString, TextAlign, TextStyle, UnderlineStyle, Window, WrappedLine,
};

use crate::components;
use crate::config;
use crate::repos::RepoCheckout;
use crate::resize::{ResizeDrag, ResizePreview, ResizeStart};
use crate::state::ClientState;
use crate::term_keys::{encode_key, encode_paste};
use crate::terminal::{
    TerminalError, TerminalId, TerminalPanel, TerminalStatus, TERMINAL_PANEL_MIN_HEIGHT,
};
use crate::terminal_runtime::TerminalSize;
use crate::theme::{Theme, RESIZE_HANDLE, WORKING_AREA_MIN_HEIGHT};
use crate::workspace::WorkspaceGeometry;

const TERMINAL_PADDING: f32 = 6.0;
const TERMINAL_MIN_TAB_WIDTH: f32 = 120.0;

/// Why the panel cannot show a live shell yet.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TerminalNotice {
    /// No active repository (`repo: global`) or the registry has not loaded.
    NoActiveRepo,
    /// The active repo exists on the daemon but not on this host.
    CwdNotLocal { name: String, path: PathBuf },
    /// The PTY rejected the spawn for another reason.
    SpawnFailed { cwd: PathBuf, message: String },
}

/// Geometry captured by prepaint for hit-testing and resize.
struct TerminalBounds {
    bounds: Bounds<Pixels>,
    cell_width: f32,
    line_height: f32,
    columns: usize,
    rows: usize,
    display_offset: usize,
    tab: Option<TerminalId>,
}

#[derive(Default)]
struct TerminalCache {
    bounds: Option<TerminalBounds>,
    /// `(configured family, resolved family)` so the font database is only
    /// queried when the preference changes.
    resolved_font: Option<(String, String)>,
    #[cfg(test)]
    cursor_probe: Option<CursorProbe>,
}

/// What the last prepared frame painted for the active cursor.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CursorProbe {
    cells: usize,
    overlays: usize,
}

/// The resolved font metrics for one render.
#[derive(Clone)]
struct TerminalFont {
    family: SharedString,
    size: f32,
    line_height: f32,
}

impl TerminalFont {
    fn new(
        cache: &Rc<RefCell<TerminalCache>>,
        configured: &str,
        size: f32,
        window: &mut Window,
    ) -> Self {
        let configured = configured.trim().to_string();
        let family = {
            let cached = cache.borrow().resolved_font.clone();
            match cached {
                Some((requested, resolved)) if requested == configured => resolved,
                _ => {
                    let available = window.text_system().all_font_names();
                    let resolved = config::resolve_terminal_font_family(&configured, &available);
                    cache.borrow_mut().resolved_font = Some((configured, resolved.clone()));
                    resolved
                }
            }
        };
        Self {
            family: family.into(),
            size,
            line_height: config::terminal_line_height(size),
        }
    }
}

/// One visible shaped row.
struct FrameRow {
    y: Pixels,
    backgrounds: Vec<PaintQuad>,
    line: Option<WrappedLine>,
    x: Pixels,
    overlays: Vec<PaintQuad>,
}

struct TerminalFrame {
    rows: Vec<FrameRow>,
    line_height: f32,
}

/// The terminal panel entity owned by the shell.
pub struct TerminalView {
    state: Entity<ClientState>,
    panel: TerminalPanel,
    focus: FocusHandle,
    cache: Rc<RefCell<TerminalCache>>,
    notice: Option<TerminalNotice>,
    marked_text: Option<String>,
    /// The last point clicked in the grid, while a selection drag is active.
    selection_anchor: Option<GridPoint>,
    /// The active drag on the panel's top border, if any.
    resize: Option<ResizeStart>,
    /// Focus listeners notify the view so the cursor repaints immediately.
    focus_hooked: bool,
}

impl TerminalView {
    pub fn new(state: Entity<ClientState>, cx: &mut Context<Self>) -> Self {
        let view = Self {
            state,
            panel: TerminalPanel::new(),
            focus: cx.focus_handle().tab_index(90).tab_stop(true),
            cache: Rc::new(RefCell::new(TerminalCache::default())),
            notice: None,
            marked_text: None,
            selection_anchor: None,
            resize: None,
            focus_hooked: false,
        };
        view.start_poll(cx);
        view
    }

    fn hook_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_hooked {
            return;
        }
        self.focus_hooked = true;
        let focus = self.focus.clone();
        cx.on_focus(&focus, window, |_this, _window, cx| cx.notify())
            .detach();
        let focus = self.focus.clone();
        cx.on_blur(&focus, window, |_this, _window, cx| cx.notify())
            .detach();
    }

    /// Drain PTY/emulator events without blocking the UI thread.
    fn start_poll(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
            let alive = weak
                .update(cx, |this: &mut Self, cx| {
                    if this.panel.poll() {
                        cx.notify();
                    }
                })
                .is_ok();
            if !alive {
                break;
            }
        })
        .detach();
    }

    pub fn is_open(&self) -> bool {
        self.panel.is_open()
    }

    pub fn height(&self) -> f32 {
        self.panel.height()
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    /// Show the dock with a shell in `checkout`, or hide it without killing
    /// existing tabs. Returns whether the panel is now open.
    pub fn toggle(&mut self, checkout: Option<RepoCheckout>, cx: &mut Context<Self>) -> bool {
        if self.panel.is_open() {
            self.panel.hide();
            return false;
        }
        self.panel.show();
        if self.panel.tabs().is_empty() {
            self.spawn_tab(checkout, cx);
        }
        true
    }

    /// Open a new tab rooted at the active repository's main checkout.
    pub fn new_tab(&mut self, checkout: Option<RepoCheckout>, cx: &mut Context<Self>) {
        self.panel.show();
        self.spawn_tab(checkout, cx);
    }

    fn spawn_tab(&mut self, checkout: Option<RepoCheckout>, cx: &mut Context<Self>) {
        let Some(checkout) = checkout else {
            self.notice = Some(TerminalNotice::NoActiveRepo);
            return;
        };
        let terminal_config = self.state.read(cx).terminal_config().clone();
        match self
            .panel
            .open_tab_with_config(Some(&checkout.path), &terminal_config)
        {
            Ok(_) => self.notice = None,
            Err(TerminalError::NoActiveCheckout) => {
                self.notice = Some(TerminalNotice::NoActiveRepo);
            }
            Err(TerminalError::CwdNotLocal(path)) => {
                self.notice = Some(TerminalNotice::CwdNotLocal {
                    name: checkout.name,
                    path,
                });
            }
            Err(TerminalError::Spawn(message)) => {
                self.notice = Some(TerminalNotice::SpawnFailed {
                    cwd: checkout.path,
                    message,
                });
            }
        }
    }

    pub fn close_active(&mut self) {
        self.panel.close_active();
        if self.panel.tabs().is_empty() {
            self.notice = None;
        }
    }

    pub fn close_tab(&mut self, id: TerminalId) {
        self.panel.close_tab(id);
        if self.panel.tabs().is_empty() {
            self.notice = None;
        }
    }

    pub fn select_next(&mut self) {
        self.panel.select_next();
    }

    pub fn select_prev(&mut self) {
        self.panel.select_prev();
    }

    pub fn select(&mut self, id: TerminalId) {
        self.panel.select(id);
    }

    /// Re-run the active shell in the same directory, keeping tab numbering
    /// monotonic. Used by the exited and failed states.
    pub fn restart_active(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.panel.active_tab() else {
            self.retry_notice(cx);
            return;
        };
        let cwd = tab.cwd().to_path_buf();
        let id = tab.id();
        let terminal_config = self.state.read(cx).terminal_config().clone();
        self.panel.close_tab(id);
        match self
            .panel
            .open_tab_with_config(Some(&cwd), &terminal_config)
        {
            Ok(_) => self.notice = None,
            Err(TerminalError::CwdNotLocal(path)) => {
                self.notice = Some(TerminalNotice::CwdNotLocal {
                    name: String::new(),
                    path,
                });
            }
            Err(error) => {
                self.notice = Some(TerminalNotice::SpawnFailed {
                    cwd,
                    message: error.to_string(),
                });
            }
        }
    }

    fn retry_notice(&mut self, cx: &mut Context<Self>) {
        let terminal_config = self.state.read(cx).terminal_config().clone();
        match self.notice.clone() {
            Some(TerminalNotice::CwdNotLocal { path, .. })
            | Some(TerminalNotice::SpawnFailed { cwd: path, .. }) => {
                match self
                    .panel
                    .open_tab_with_config(Some(&path), &terminal_config)
                {
                    Ok(_) => self.notice = None,
                    Err(TerminalError::CwdNotLocal(path)) => {
                        self.notice = Some(TerminalNotice::CwdNotLocal {
                            name: String::new(),
                            path,
                        });
                    }
                    Err(error) => {
                        self.notice = Some(TerminalNotice::SpawnFailed {
                            cwd: path,
                            message: error.to_string(),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    /// Forward one key press to the active shell.
    ///
    /// Reserved panel chords are handled by the keymap before this runs, so
    /// they are never also written to the PTY. Modals keep their own context
    /// and are handled by the shell.
    pub fn handle_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_open() || !self.is_focused(window) {
            return;
        }
        if reserved_chord(&event.keystroke) {
            return;
        }
        let Some(tab) = self.panel.active_tab() else {
            return;
        };
        if !tab.status().is_running() {
            return;
        }
        if let Some(bytes) = encode_key(&event.keystroke, tab.mode()) {
            if !bytes.is_empty() {
                tab.write(bytes);
                self.selection_anchor = None;
            }
        }
        cx.stop_propagation();
    }

    pub fn copy_selection(&mut self, cx: &mut App) {
        let Some(tab) = self.panel.active_tab() else {
            return;
        };
        let Some(term) = tab.term() else {
            return;
        };
        let text = term.lock().selection_to_string();
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
    }

    pub fn paste(&mut self, cx: &mut App) {
        let Some(tab) = self.panel.active_tab() else {
            return;
        };
        let Some(text) = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|text| !text.is_empty())
        else {
            return;
        };
        let bytes = encode_paste(&text, tab.mode());
        tab.write(bytes);
    }

    fn scroll(&mut self, delta: i32) {
        let Some(tab) = self.panel.active_tab() else {
            return;
        };
        let Some(term) = tab.term() else {
            return;
        };
        term.lock().scroll_display(Scroll::Delta(delta));
    }

    fn cell_at(&self, position: gpui::Point<Pixels>) -> Option<GridPoint> {
        let cache = self.cache.borrow();
        let geometry = cache.bounds.as_ref()?;
        if !geometry.bounds.contains(&position) {
            return None;
        }
        let x = f32::from(position.x - geometry.bounds.left()) - TERMINAL_PADDING;
        let y = f32::from(position.y - geometry.bounds.top()) - TERMINAL_PADDING;
        if x < 0.0 || y < 0.0 || geometry.cell_width <= 0.0 {
            return None;
        }
        let column = (x / geometry.cell_width).floor() as usize;
        let row = (y / geometry.line_height).floor() as usize;
        if column >= geometry.columns || row >= geometry.rows {
            return None;
        }
        Some(viewport_to_point(
            geometry.display_offset,
            GridPoint::new(row, Column(column)),
        ))
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(point) = self.cell_at(event.position) else {
            return false;
        };
        window.focus(&self.focus);
        if let Some(tab) = self.panel.active_tab() {
            if let Some(term) = tab.term() {
                term.lock().selection =
                    Some(Selection::new(SelectionType::Simple, point, Side::Left));
            }
        }
        self.selection_anchor = Some(point);
        cx.notify();
        true
    }

    fn handle_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let Some(anchor) = self.selection_anchor else {
            return false;
        };
        let Some(point) = self.cell_at(event.position) else {
            return false;
        };
        if anchor == point {
            return false;
        }
        if let Some(tab) = self.panel.active_tab() {
            if let Some(term) = tab.term() {
                let mut term = term.lock();
                if let Some(selection) = term.selection.as_mut() {
                    selection.update(point, Side::Right);
                }
            }
        }
        cx.notify();
        true
    }

    fn handle_mouse_up(&mut self) {
        self.selection_anchor = None;
    }

    fn tab_strip(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.panel.active_id();
        let tabs: Vec<_> = self
            .panel
            .tabs()
            .iter()
            .map(|tab| {
                let id = tab.id();
                let is_active = active == Some(id);
                let title = tab.title();
                div()
                    .id(("terminal-tab", id.get()))
                    .debug_selector(move || format!("terminal-tab-{}", id.get()))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .min_w(px(TERMINAL_MIN_TAB_WIDTH))
                    .max_w(px(260.0))
                    .h_full()
                    .px(px(theme.spacing.s2))
                    .bg(tab_background(theme, is_active))
                    .text_color(if is_active {
                        Hsla::from(theme.terminal.foreground)
                    } else {
                        Hsla::from(theme.terminal.foreground).opacity(0.72)
                    })
                    .cursor_pointer()
                    .when(is_active, |tab| tab.font_weight(FontWeight::BOLD))
                    .hover(|style| {
                        if is_active {
                            style
                        } else {
                            style.bg(Hsla::from(theme.terminal.foreground).opacity(0.08))
                        }
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(theme.font.sm))
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .id(("terminal-tab-close", id.get()))
                            .px(px(theme.spacing.s1))
                            .rounded(px(theme.radii.r4))
                            .text_size(px(theme.font.xs))
                            .hover(|style| style.bg(theme.terminal.background))
                            .child("×")
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.close_tab(id);
                                cx.notify();
                            })),
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.select(id);
                        window.focus(&this.focus);
                        cx.notify();
                    }))
            })
            .collect();

        components::panel_subheader_band(theme)
            .id("terminal-tab-strip")
            .debug_selector(|| "terminal-tab-strip".to_string())
            .px(px(0.0))
            .gap(px(0.0))
            .bg(theme.terminal.tab_bar)
            .child(
                div()
                    .id("terminal-tabs")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(
                div()
                    .id("terminal-new-tab")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .h_full()
                    .w(px(32.0))
                    .cursor_pointer()
                    .text_color(theme.terminal.foreground)
                    .hover(|style| style.bg(theme.terminal.background))
                    .child("+")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.new_tab(this.checkout_from_state(cx), cx);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("terminal-hide")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .h_full()
                    .w(px(32.0))
                    .cursor_pointer()
                    .text_color(theme.terminal.foreground)
                    .hover(|style| style.bg(theme.terminal.background))
                    .child("–")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.panel.hide();
                        cx.notify();
                    })),
            )
    }

    fn checkout_from_state(&self, cx: &App) -> Option<RepoCheckout> {
        self.state.read(cx).active_repo_checkout()
    }

    fn notice_body(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let notice = self.notice.clone();
        let (title, detail, retry, choose_repo) = match notice {
            Some(TerminalNotice::NoActiveRepo) | None => (
                "Choose a repository to start a terminal".to_string(),
                "The terminal starts in the active repository's main checkout. Pick one from the top bar first."
                    .to_string(),
                false,
                true,
            ),
            Some(TerminalNotice::CwdNotLocal { name, path }) => (
                "This checkout is not on this machine".to_string(),
                format!(
                    "The terminal runs locally, but {} is at {} on the daemon host. Switch to a local repository.",
                    if name.is_empty() { "the active repository" } else { &name },
                    path.display()
                ),
                false,
                true,
            ),
            Some(TerminalNotice::SpawnFailed { cwd, message }) => (
                "The shell could not start".to_string(),
                format!("{}: {message}", cwd.display()),
                true,
                false,
            ),
        };

        div()
            .flex()
            .flex_col()
            .items_start()
            .justify_center()
            .gap(px(theme.spacing.s2))
            .p(px(theme.spacing.s4))
            .child(
                div()
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.text)
                    .child(title),
            )
            .child(
                div()
                    .max_w(px(620.0))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(detail.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .when(retry, |row| {
                        row.child(components::with_focus(
                            div()
                                .id("terminal-retry")
                                .px(px(theme.spacing.s2))
                                .py(px(2.0))
                                .rounded(px(theme.radii.r4))
                                .border_1()
                                .border_color(theme.colors.border)
                                .cursor_pointer()
                                .text_size(px(theme.font.xs))
                                .child("Retry")
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.retry_notice(cx);
                                    cx.notify();
                                })),
                            theme,
                        ))
                    })
                    .when(retry, |row| {
                        row.child(
                            components::copy_button(
                                theme,
                                "terminal-copy-error",
                                "Copy error",
                                &cx.focus_handle(),
                            )
                            .on_click(cx.listener(
                                move |_this, _event, _window, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        detail.clone(),
                                    ));
                                },
                            )),
                        )
                    })
                    .when(choose_repo, |row| {
                        row.child(components::with_focus(
                            div()
                                .id("terminal-choose-repo")
                                .px(px(theme.spacing.s2))
                                .py(px(2.0))
                                .rounded(px(theme.radii.r4))
                                .border_1()
                                .border_color(theme.colors.border)
                                .cursor_pointer()
                                .text_size(px(theme.font.xs))
                                .child("Choose repository")
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    window.dispatch_action(
                                        Box::new(crate::actions::TerminalChooseRepo),
                                        cx,
                                    );
                                    let _ = this;
                                })),
                            theme,
                        ))
                    }),
            )
    }

    fn finished_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let tab = self.panel.active_tab()?;
        let status = match tab.status() {
            TerminalStatus::Running | TerminalStatus::Starting => return None,
            TerminalStatus::Exited(code) => format!("Exited ({code})"),
            TerminalStatus::Failed(message) => format!("Failed: {message}"),
        };
        let id = tab.id();
        let cwd = tab.cwd().display().to_string();
        Some(
            components::panel_footer_band(theme)
                .bg(theme.colors.surface)
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.muted)
                .debug_selector(|| "terminal-finished-footer".to_string())
                .child(status)
                .child(div().flex_1().min_w_0().truncate().child(cwd))
                .child(components::with_focus(
                    div()
                        .id("terminal-restart")
                        .px(px(theme.spacing.s2))
                        .py(px(2.0))
                        .rounded(px(theme.radii.r4))
                        .border_1()
                        .border_color(theme.colors.border)
                        .cursor_pointer()
                        .text_color(theme.colors.text)
                        .child("Restart")
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.restart_active(cx);
                            cx.notify();
                        })),
                    theme,
                ))
                .child(components::with_focus(
                    div()
                        .id("terminal-close-finished")
                        .px(px(theme.spacing.s2))
                        .py(px(2.0))
                        .rounded(px(theme.radii.r4))
                        .border_1()
                        .border_color(theme.colors.border)
                        .cursor_pointer()
                        .text_color(theme.colors.text)
                        .child("Close")
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.close_tab(id);
                            cx.notify();
                        })),
                    theme,
                )),
        )
    }
    fn resize_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("terminal-resize")
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(RESIZE_HANDLE))
            .cursor_row_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, _cx| {
                    this.resize = Some(ResizeStart::new_top_docked(
                        f32::from(event.position.y),
                        this.panel.height(),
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
                    let pointer_y = f32::from(event.event.position.y);
                    let desired = start.requested_height_top_docked(pointer_y);
                    let workspace_height =
                        WorkspaceGeometry::new(window.viewport_size().into()).workspace_height();
                    let height = crate::workspace::clamp_vertical_panel(
                        desired,
                        workspace_height,
                        TERMINAL_PANEL_MIN_HEIGHT,
                        WORKING_AREA_MIN_HEIGHT,
                    );
                    if this.panel.height() != height {
                        this.panel.set_height(height);
                        cx.notify();
                    }
                },
            ))
            .into_any_element()
    }
}

/// The active tab blends into the terminal surface; inactive tabs sit on the
/// greyed tab bar.
fn tab_background(theme: &Theme, active: bool) -> gpui::Rgba {
    if active {
        theme.terminal.background
    } else {
        theme.terminal.tab_bar
    }
}

/// Chords the shell keeps for itself; they must not also reach the PTY.
fn reserved_chord(keystroke: &gpui::Keystroke) -> bool {
    let key = keystroke.key.as_str();
    let control = keystroke.modifiers.control;
    let platform = keystroke.modifiers.platform;
    let shift = keystroke.modifiers.shift;
    if (control || platform) && shift && key.eq_ignore_ascii_case("p") {
        return true; // palette alias
    }
    let key_char = keystroke.key_char.as_deref();
    if control
        && (matches!(key, "`" | "~" | "²" | "³")
            || key_char.is_some_and(|ch| matches!(ch, "`" | "~" | "²" | "³")))
    {
        return true; // toggle / new tab (QWERTY and AZERTY)
    }
    if control && (key.eq_ignore_ascii_case("pageup") || key.eq_ignore_ascii_case("pagedown")) {
        return true;
    }
    if (control || platform) && shift && key.eq_ignore_ascii_case("w") {
        return true; // close tab
    }
    if (control || platform)
        && shift
        && (key.eq_ignore_ascii_case("c") || key.eq_ignore_ascii_case("v"))
    {
        return true; // copy / paste
    }
    if platform && (key.eq_ignore_ascii_case("c") || key.eq_ignore_ascii_case("v")) {
        return true; // macOS copy/paste
    }
    false
}

/// The terminal panel height after the workspace floor is honoured.
pub fn fit_terminal_height(desired: f32, viewport_height: f32) -> f32 {
    let workspace_height =
        WorkspaceGeometry::new(crate::workspace::Size::new(0.0, viewport_height))
            .workspace_height();
    crate::workspace::clamp_vertical_panel(
        desired,
        workspace_height,
        TERMINAL_PANEL_MIN_HEIGHT,
        WORKING_AREA_MIN_HEIGHT,
    )
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.hook_focus(window, cx);
        let theme = *self.state.read(cx).theme(window.appearance());
        let terminal_config = self.state.read(cx).terminal_config().clone();
        let font = TerminalFont::new(
            &self.cache,
            &terminal_config.font_family,
            terminal_config.font_size,
            window,
        );
        let line_height = font.line_height;
        let tab_strip = self.tab_strip(&theme, cx);
        let notice = self.notice_body(&theme, cx);
        let footer = self.finished_footer(&theme, cx);
        let has_live_tab = self
            .panel
            .tabs()
            .iter()
            .any(|tab| tab.status().is_running());
        let active = self.panel.active_id();
        let view = cx.entity();
        let prepaint_view = view.clone();
        let paint_view = view.clone();
        let input_view = view.clone();
        let prepaint_cache = self.cache.clone();
        let paint_cache = self.cache.clone();
        let focus = self.focus.clone();
        let prepaint_font = font.clone();

        let body = div()
            .flex_1()
            .min_h_0()
            .relative()
            .on_scroll_wheel(
                cx.listener(move |this, event: &ScrollWheelEvent, _window, cx| {
                    let delta = event.delta.pixel_delta(px(line_height));
                    let rows = (f32::from(delta.y) / line_height).round() as i32;
                    if rows != 0 {
                        // Wheel down returns toward the live tail (a smaller
                        // display offset), matching the document's scroll direction.
                        this.scroll(-rows);
                        cx.notify();
                    }
                    cx.stop_propagation();
                }),
            )
            .child(
                if has_live_tab || active.is_some() && self.notice.is_none() {
                    canvas(
                        move |bounds, window, cx| {
                            prepaint_terminal(
                                &prepaint_view,
                                &prepaint_cache,
                                bounds,
                                &theme,
                                &prepaint_font,
                                window,
                                cx,
                            )
                        },
                        move |bounds, frame, window, cx| {
                            register_mouse_handlers(
                                paint_view.clone(),
                                paint_cache.clone(),
                                window,
                            );
                            paint_terminal(bounds, &frame, window, cx);
                            if focus.is_focused(window) {
                                window.handle_input(
                                    &focus,
                                    ElementInputHandler::new(bounds, input_view.clone()),
                                    cx,
                                );
                            }
                        },
                    )
                    .size_full()
                    .into_any_element()
                } else {
                    notice.into_any_element()
                },
            );

        div()
            .id("terminal-panel")
            .debug_selector(|| "terminal-panel".to_string())
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme.terminal.background)
            .text_color(theme.terminal.foreground)
            .border_t_1()
            .border_color(components::structural_rule_color(&theme))
            .key_context("Terminal")
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, _cx| {
                    window.focus(&this.focus);
                }),
            )
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                this.handle_key(event, window, cx);
            }))
            .child(self.resize_handle(cx))
            .child(tab_strip)
            .child(body)
            .when_some(footer, |panel, footer| panel.child(footer))
    }
}

fn cursor_is_visible(focused: bool, display_offset: usize, shape: CursorShape) -> bool {
    focused && display_offset == 0 && shape != CursorShape::Hidden
}

fn prepaint_terminal(
    view: &Entity<TerminalView>,
    cache: &Rc<RefCell<TerminalCache>>,
    bounds: Bounds<Pixels>,
    theme: &Theme,
    font: &TerminalFont,
    window: &mut Window,
    cx: &mut App,
) -> TerminalFrame {
    let view = view.read(cx);
    let focused = view.focus.is_focused(window);
    let Some(tab) = view.panel.active_tab() else {
        return TerminalFrame {
            rows: Vec::new(),
            line_height: font.line_height,
        };
    };
    let Some(term) = tab.term() else {
        return TerminalFrame {
            rows: Vec::new(),
            line_height: font.line_height,
        };
    };

    let cell_width = measure_cell_width(window, theme, font);
    let line_height = font.line_height;
    let usable_width = (f32::from(bounds.size.width) - TERMINAL_PADDING * 2.0).max(cell_width);
    let usable_height = (f32::from(bounds.size.height) - TERMINAL_PADDING * 2.0).max(line_height);
    let columns = (usable_width / cell_width).floor().max(2.0) as usize;
    let rows = (usable_height / line_height).floor().max(1.0) as usize;
    let size_changed = {
        let cache = cache.borrow();
        cache.bounds.as_ref().is_none_or(|geometry| {
            geometry.tab != Some(tab.id())
                || geometry.columns != columns
                || geometry.rows != rows
                || (geometry.cell_width - cell_width).abs() > 0.01
                || (geometry.line_height - line_height).abs() > 0.01
        })
    };
    if size_changed {
        tab.resize(TerminalSize::new(columns, rows).with_cell_size(cell_width, line_height));
    }

    #[cfg(test)]
    let mut cursor_cells = 0usize;
    let (cells, screen_lines, display_offset) = {
        let term = term.lock();
        let mut content = term.renderable_content();
        let display_offset = content.display_offset;
        let selection = content.selection;
        let cursor = content.cursor;
        let screen_lines = alacritty_terminal::grid::Dimensions::screen_lines(&*term);
        let columns = alacritty_terminal::grid::Dimensions::columns(&*term);

        let mut cells: Vec<Vec<RenderCell>> = (0..screen_lines)
            .map(|_| Vec::with_capacity(columns))
            .collect();
        for indexed in content.display_iter.by_ref() {
            let row = indexed.point.line.0 + display_offset as i32;
            if row < 0 {
                continue;
            }
            let row = row as usize;
            let Some(row_cells) = cells.get_mut(row) else {
                continue;
            };
            let flags = indexed.cell.flags;
            let mut fg = resolve_color(indexed.cell.fg, content.colors, theme, true);
            let mut bg = resolve_color(indexed.cell.bg, content.colors, theme, false);
            if flags.contains(alacritty_terminal::term::cell::Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if let Some(range) = selection {
                if range.contains(indexed.point) {
                    bg = Hsla::from(theme.terminal.selection).opacity(0.34);
                }
            }
            let cursor_here = cursor_is_visible(focused, display_offset, cursor.shape)
                && cursor.point == indexed.point;
            #[cfg(test)]
            if cursor_here {
                cursor_cells += 1;
            }
            if cursor_here && cursor.shape == CursorShape::Block {
                bg = Hsla::from(theme.terminal.cursor);
                fg = Hsla::from(theme.terminal.background);
            }
            let is_spacer = flags.intersects(
                alacritty_terminal::term::cell::Flags::WIDE_CHAR_SPACER
                    | alacritty_terminal::term::cell::Flags::LEADING_WIDE_CHAR_SPACER,
            );
            let span = if is_spacer {
                0
            } else if flags.contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let text = if is_spacer || flags.contains(alacritty_terminal::term::cell::Flags::HIDDEN)
            {
                None
            } else {
                let mut text = String::new();
                text.push(indexed.cell.c);
                for character in indexed.cell.zerowidth().into_iter().flatten() {
                    text.push(*character);
                }
                Some(text)
            };
            row_cells.push(RenderCell {
                text,
                fg,
                bg,
                span,
                flags,
                cursor: cursor_here.then_some(cursor.shape),
            });
        }
        (cells, screen_lines, display_offset)
    };

    let mut frame_rows = Vec::with_capacity(screen_lines);
    for (index, row_cells) in cells.iter().enumerate() {
        let y = bounds.top() + px(TERMINAL_PADDING + index as f32 * line_height);
        let mut backgrounds = Vec::new();
        let mut overlays = Vec::new();
        let x = bounds.left() + px(TERMINAL_PADDING);
        let mut column = 0.0;
        let mut run_start = 0usize;
        while run_start < row_cells.len() {
            let bg = row_cells[run_start].bg;
            let mut run_end = run_start + 1;
            while run_end < row_cells.len() && row_cells[run_end].bg == bg {
                run_end += 1;
            }
            let width: f32 = row_cells[run_start..run_end]
                .iter()
                .map(|cell| cell.span as f32)
                .sum();
            backgrounds.push(fill(
                Bounds::from_corners(
                    point(x + px(column * cell_width), y),
                    point(
                        x + px((column + width.max(1.0)) * cell_width),
                        y + px(line_height),
                    ),
                ),
                bg,
            ));
            for cell in &row_cells[run_start..run_end] {
                if let Some(cursor_shape) = cell.cursor {
                    let left = x + px(column * cell_width);
                    let cursor_width = px(cell_width * cell.span as f32);
                    let (left, width, top, height) = match cursor_shape {
                        CursorShape::Underline => {
                            (left, cursor_width, y + px(line_height - 2.0), px(2.0))
                        }
                        CursorShape::Beam => (left, px(2.0), y, px(line_height)),
                        CursorShape::HollowBlock => (left, cursor_width, y, px(line_height)),
                        CursorShape::Block | CursorShape::Hidden => {
                            (left, cursor_width, y, px(0.0))
                        }
                    };
                    if height > px(0.0) {
                        overlays.push(fill(
                            Bounds::from_corners(
                                point(left, top),
                                point(left + width, top + height),
                            ),
                            Hsla::from(theme.terminal.cursor),
                        ));
                    }
                }
                column += cell.span as f32;
            }
            run_start = run_end;
        }

        let mut text = String::new();
        let mut runs: Vec<RunSpec> = Vec::new();
        for cell in row_cells {
            let Some(cell_text) = &cell.text else {
                continue;
            };
            let style = TextRunSpec {
                color: cell.fg,
                bold: cell
                    .flags
                    .intersects(alacritty_terminal::term::cell::Flags::BOLD),
                italic: cell.flags.intersects(
                    alacritty_terminal::term::cell::Flags::ITALIC
                        | alacritty_terminal::term::cell::Flags::BOLD_ITALIC,
                ),
                underline: cell
                    .flags
                    .intersects(alacritty_terminal::term::cell::Flags::ALL_UNDERLINES),
                strikeout: cell
                    .flags
                    .contains(alacritty_terminal::term::cell::Flags::STRIKEOUT),
            };
            let start = text.len();
            text.push_str(cell_text);
            let len = text.len() - start;
            match runs.last_mut() {
                Some(run) if run.style == style => run.len += len,
                _ => runs.push(RunSpec { style, len }),
            }
        }

        let line = if text.trim_end().is_empty() {
            None
        } else {
            shape_row(window, &text, &runs, theme, font)
        };
        frame_rows.push(FrameRow {
            y,
            backgrounds,
            line,
            x,
            overlays,
        });
    }

    {
        let mut cache = cache.borrow_mut();
        cache.bounds = Some(TerminalBounds {
            bounds,
            cell_width,
            line_height,
            columns,
            rows,
            display_offset,
            tab: Some(tab.id()),
        });
        #[cfg(test)]
        {
            cache.cursor_probe = Some(CursorProbe {
                cells: cursor_cells,
                overlays: frame_rows.iter().map(|row| row.overlays.len()).sum(),
            });
        }
    }

    TerminalFrame {
        rows: frame_rows,
        line_height,
    }
}

struct RenderCell {
    text: Option<String>,
    fg: Hsla,
    bg: Hsla,
    span: usize,
    flags: alacritty_terminal::term::cell::Flags,
    cursor: Option<CursorShape>,
}

#[derive(Clone, Copy, PartialEq)]
struct TextRunSpec {
    color: Hsla,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
}

struct RunSpec {
    style: TextRunSpec,
    len: usize,
}

fn shape_row(
    window: &mut Window,
    text: &str,
    runs: &[RunSpec],
    _theme: &Theme,
    font: &TerminalFont,
) -> Option<WrappedLine> {
    let text: SharedString = text.to_string().into();
    let text_runs: Vec<_> = runs
        .iter()
        .map(|run| {
            let mut style = TextStyle {
                font_family: font.family.clone(),
                font_size: px(font.size).into(),
                color: run.style.color,
                ..TextStyle::default()
            };
            if run.style.bold {
                style.font_weight = FontWeight::BOLD;
            }
            if run.style.italic {
                style.font_style = FontStyle::Italic;
            }
            if run.style.underline {
                style.underline = Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(run.style.color),
                    wavy: false,
                });
            }
            if run.style.strikeout {
                style.strikethrough = Some(gpui::StrikethroughStyle {
                    thickness: px(1.0),
                    color: Some(run.style.color),
                });
            }
            style.to_run(run.len)
        })
        .collect();
    window
        .text_system()
        .shape_text(text, px(font.size), &text_runs, None, None)
        .ok()?
        .into_iter()
        .next()
}

fn measure_cell_width(window: &mut Window, _theme: &Theme, font: &TerminalFont) -> f32 {
    let sample = "00000000";
    let style = TextStyle {
        font_family: font.family.clone(),
        font_size: px(font.size).into(),
        color: Hsla::black(),
        ..TextStyle::default()
    };
    let run = style.to_run(sample.len());
    let width = window
        .text_system()
        .shape_text(
            SharedString::from(sample),
            px(font.size),
            &[run],
            None,
            None,
        )
        .ok()
        .and_then(|mut lines| lines.pop())
        .map(|line| f32::from(line.width()) / sample.len() as f32)
        .unwrap_or(font.size * 0.6);
    if width.is_finite() && width > 1.0 {
        width
    } else {
        font.size * 0.6
    }
}

fn paint_terminal(
    _bounds: Bounds<Pixels>,
    frame: &TerminalFrame,
    window: &mut Window,
    cx: &mut App,
) {
    for row in &frame.rows {
        for quad in &row.backgrounds {
            window.paint_quad(quad.clone());
        }
        if let Some(line) = &row.line {
            line.paint(
                point(row.x, row.y),
                px(frame.line_height),
                TextAlign::Left,
                None,
                window,
                cx,
            )
            .ok();
        }
        for quad in &row.overlays {
            window.paint_quad(quad.clone());
        }
    }
}

fn register_mouse_handlers(
    view: Entity<TerminalView>,
    cache: Rc<RefCell<TerminalCache>>,
    window: &mut Window,
) {
    let down_view = view.clone();
    let down_cache = cache.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
            return;
        }
        let inside = down_cache
            .borrow()
            .bounds
            .as_ref()
            .is_some_and(|geometry| geometry.bounds.contains(&event.position));
        if !inside {
            return;
        }
        if down_view.update(cx, |view, cx| view.handle_mouse_down(event, window, cx)) {
            cx.stop_propagation();
        }
    });

    let drag_view = view.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, _phase, _window, cx| {
        if !event.dragging() {
            return;
        }
        if drag_view.update(cx, |view, cx| view.handle_mouse_move(event, cx)) {
            cx.stop_propagation();
        }
    });

    window.on_mouse_event(move |event: &MouseUpEvent, _phase, _window, cx| {
        if event.button != MouseButton::Left {
            return;
        }
        view.update(cx, |view, _cx| view.handle_mouse_up());
    });
}

fn resolve_color(
    color: Color,
    colors: &alacritty_terminal::term::color::Colors,
    theme: &Theme,
    foreground: bool,
) -> Hsla {
    let fallback = if foreground {
        theme.terminal.foreground
    } else {
        theme.terminal.background
    };
    match color {
        Color::Spec(rgb) => Hsla::from(rgba_from_rgb(rgb)),
        Color::Indexed(index) => colors[index as usize]
            .map(|rgb| Hsla::from(rgba_from_rgb(rgb)))
            .or_else(|| index_color(index, theme).map(Hsla::from))
            .unwrap_or_else(|| Hsla::from(fallback)),
        Color::Named(named) => {
            if let Some(rgb) = colors[named] {
                return Hsla::from(rgba_from_rgb(rgb));
            }
            Hsla::from(named_color(named, theme).unwrap_or(fallback))
        }
    }
}

fn rgba_from_rgb(rgb: Rgb) -> gpui::Rgba {
    gpui::rgba(((rgb.r as u32) << 24) | ((rgb.g as u32) << 16) | ((rgb.b as u32) << 8) | 0xFF)
}

fn named_color(named: NamedColor, theme: &Theme) -> Option<gpui::Rgba> {
    use NamedColor::*;
    let index = match named {
        Black => 0,
        Red => 1,
        Green => 2,
        Yellow => 3,
        Blue => 4,
        Magenta => 5,
        Cyan => 6,
        White => 7,
        BrightBlack => 8,
        BrightRed => 9,
        BrightGreen => 10,
        BrightYellow => 11,
        BrightBlue => 12,
        BrightMagenta => 13,
        BrightCyan => 14,
        BrightWhite => 15,
        Foreground | BrightForeground | DimForeground => return Some(theme.terminal.foreground),
        Background => return Some(theme.terminal.background),
        Cursor => return Some(theme.terminal.cursor),
        DimBlack => 0,
        DimRed => 1,
        DimGreen => 2,
        DimYellow => 3,
        DimBlue => 4,
        DimMagenta => 5,
        DimCyan => 6,
        DimWhite => 7,
    };
    Some(theme.terminal.ansi[index])
}

fn index_color(index: u8, theme: &Theme) -> Option<gpui::Rgba> {
    match index {
        0..=15 => Some(theme.terminal.ansi[index as usize]),
        16..=231 => {
            let index = index - 16;
            let r = index / 36;
            let g = (index % 36) / 6;
            let b = index % 6;
            let channel = |value: u8| if value == 0 { 0 } else { 55 + value * 40 };
            Some(gpui::rgb(
                ((channel(r) as u32) << 16) | ((channel(g) as u32) << 8) | channel(b) as u32,
            ))
        }
        232..=255 => {
            let level = 8 + (index - 232) * 10;
            Some(gpui::rgb(
                ((level as u32) << 16) | ((level as u32) << 8) | level as u32,
            ))
        }
    }
}

impl gpui::EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        _actual_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::UTF16Selection> {
        None
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.marked_text.as_ref().map(|text| 0..text.len())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.marked_text.take() {
            self.write_committed_text(&text);
        }
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        self.write_committed_text(text);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range_utf16: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = Some(new_text.to_string());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl TerminalView {
    fn write_committed_text(&mut self, text: &str) {
        let Some(tab) = self.panel.active_tab() else {
            return;
        };
        if tab.status().is_running() && !text.is_empty() {
            tab.write_str(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::TERMINAL_PANEL_DEFAULT_HEIGHT;
    use alacritty_terminal::vte::ansi::{Handler, Processor};
    use gpui::{
        point, size, Bounds, TestAppContext, VisualTestContext, Window, WindowBounds, WindowOptions,
    };

    struct Probe {
        view: Entity<TerminalView>,
    }

    impl Render for Probe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.view.clone())
        }
    }

    fn open_view(
        cx: &mut TestAppContext,
        window_size: (f32, f32),
    ) -> (Entity<TerminalView>, VisualTestContext) {
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));
        let view = cx.update(|cx| cx.new(|cx| TerminalView::new(state, cx)));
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
                        size(px(window_size.0), px(window_size.1)),
                    ))),
                    ..Default::default()
                },
                |_window, _cx| probe,
            )
            .expect("opening the test window")
        });
        let cx = VisualTestContext::from_window(*window, cx);
        cx.run_until_parked();
        (view, cx)
    }

    fn advance_term(cx: &mut VisualTestContext, view: &Entity<TerminalView>, bytes: &[u8]) {
        cx.update(|_window, cx| {
            let view = view.read(cx);
            let term = view
                .panel
                .active_tab()
                .and_then(|tab| tab.term())
                .expect("active terminal");
            let mut term = term.lock();
            let mut processor: Processor = Processor::new();
            processor.advance(&mut *term, bytes);
        });
    }

    fn set_cursor_shape(
        cx: &mut VisualTestContext,
        view: &Entity<TerminalView>,
        shape: CursorShape,
    ) {
        cx.update(|_window, cx| {
            let view = view.read(cx);
            let term = view
                .panel
                .active_tab()
                .and_then(|tab| tab.term())
                .expect("active terminal");
            let mut term = term.lock();
            term.set_cursor_shape(shape);
        });
    }

    fn redraw(cx: &mut VisualTestContext, view: &Entity<TerminalView>) {
        cx.update(|_window, cx| {
            view.update(cx, |_view, cx| cx.notify());
        });
        cx.run_until_parked();
    }

    fn cursor_probe(cx: &mut VisualTestContext, view: &Entity<TerminalView>) -> CursorProbe {
        cx.update(|_window, cx| {
            view.read(cx)
                .cache
                .borrow()
                .cursor_probe
                .expect("terminal frame was prepared")
        })
    }

    #[test]
    fn cursor_visibility_follows_focus_history_and_shape() {
        for shape in [
            CursorShape::Block,
            CursorShape::Beam,
            CursorShape::Underline,
            CursorShape::HollowBlock,
        ] {
            assert!(cursor_is_visible(true, 0, shape), "{shape:?}");
            assert!(!cursor_is_visible(false, 0, shape), "unfocused {shape:?}");
            assert!(
                !cursor_is_visible(true, 1, shape),
                "scrolled into history {shape:?}"
            );
        }
        assert!(!cursor_is_visible(true, 0, CursorShape::Hidden));
    }

    #[gpui::test]
    fn the_cursor_is_shown_only_while_the_terminal_is_focused(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!(
            "favetto-terminal-cursor-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp checkout");

        let (view, mut cx) = open_view(cx, (900.0, 640.0));
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.toggle(
                    Some(RepoCheckout {
                        name: "temp".to_string(),
                        path: dir.clone(),
                    }),
                    cx,
                );
                view.focus(window);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert!(cx.update(|window, cx| view.read(cx).is_focused(window)));

        for (shape, overlays) in [
            (CursorShape::Block, 0),
            (CursorShape::Beam, 1),
            (CursorShape::Underline, 1),
            (CursorShape::HollowBlock, 1),
        ] {
            set_cursor_shape(&mut cx, &view, shape);
            redraw(&mut cx, &view);
            assert_eq!(
                cursor_probe(&mut cx, &view),
                CursorProbe { cells: 1, overlays },
                "focused {shape:?}"
            );
        }

        set_cursor_shape(&mut cx, &view, CursorShape::Hidden);
        redraw(&mut cx, &view);
        assert_eq!(
            cursor_probe(&mut cx, &view),
            CursorProbe {
                cells: 0,
                overlays: 0,
            }
        );

        set_cursor_shape(&mut cx, &view, CursorShape::Beam);
        advance_term(&mut cx, &view, b"\x1b[6 q");
        redraw(&mut cx, &view);
        assert_eq!(
            cursor_probe(&mut cx, &view),
            CursorProbe {
                cells: 1,
                overlays: 1,
            }
        );

        cx.update(|window, _cx| window.blur());
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| view.read(cx).is_focused(window)));
        assert_eq!(
            cursor_probe(&mut cx, &view),
            CursorProbe {
                cells: 0,
                overlays: 0,
            }
        );

        cx.update(|window, cx| {
            view.update(cx, |view, _cx| view.focus(window));
        });
        cx.run_until_parked();
        assert!(cx.update(|window, cx| view.read(cx).is_focused(window)));
        assert_eq!(
            cursor_probe(&mut cx, &view),
            CursorProbe {
                cells: 1,
                overlays: 1,
            }
        );

        cx.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.close_active();
                cx.notify();
            })
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn the_no_repo_state_opens_without_spawning_a_shell(cx: &mut TestAppContext) {
        let (view, mut cx) = open_view(cx, (900.0, 640.0));
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.toggle(None, cx));
                view.focus(window);
                cx.notify();
            })
        });
        cx.run_until_parked();

        cx.update(|_window, cx| {
            let view = view.read(cx);
            assert!(view.is_open());
            assert_eq!(view.panel.tabs().len(), 0);
            assert_eq!(view.notice, Some(TerminalNotice::NoActiveRepo));
        });
        let bounds = cx
            .debug_bounds("terminal-panel")
            .expect("panel is rendered");
        assert!(bounds.size.height > px(0.0));
    }

    #[gpui::test]
    fn a_real_shell_renders_inside_the_dock_and_closes_cleanly(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!(
            "favetto-terminal-panel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp checkout");

        let (view, mut cx) = open_view(cx, (900.0, 640.0));
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.toggle(
                    Some(RepoCheckout {
                        name: "temp".to_string(),
                        path: dir.clone(),
                    }),
                    cx,
                );
                view.focus(window);
                cx.notify();
            })
        });
        cx.run_until_parked();

        cx.update(|_window, cx| {
            let view = view.read(cx);
            assert!(view.is_open());
            assert_eq!(view.panel.tabs().len(), 1);
        });
        assert!(cx.debug_bounds("terminal-panel").is_some());
        assert!(cx.debug_bounds("terminal-tab-strip").is_some());
        assert!(cx.debug_bounds("terminal-tab-1").is_some());

        cx.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.close_active();
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update(|_window, cx| {
            assert!(!view.read(cx).is_open());
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_terminal_height_never_squeezes_the_route_below_its_floor() {
        // A normal window keeps the default.
        assert_eq!(
            fit_terminal_height(TERMINAL_PANEL_DEFAULT_HEIGHT, 800.0),
            TERMINAL_PANEL_DEFAULT_HEIGHT
        );
        // A short window clamps to the workspace floor, then to the minimum.
        assert_eq!(
            fit_terminal_height(10_000.0, 600.0),
            600.0 - 52.0 - 28.0 - 160.0
        );
        assert_eq!(
            fit_terminal_height(10_000.0, 200.0),
            TERMINAL_PANEL_MIN_HEIGHT
        );
    }

    #[test]
    fn reserved_panel_chords_are_not_written_to_the_shell() {
        for chord in [
            "ctrl-`",
            "ctrl-~",
            "ctrl-²",
            "ctrl-³",
            "ctrl-shift-²",
            "ctrl-`->²",
            "ctrl-shift-p",
            "ctrl-shift-w",
            "ctrl-shift-c",
            "ctrl-shift-v",
            "ctrl-pagedown",
            "ctrl-pageup",
        ] {
            assert!(
                reserved_chord(&gpui::Keystroke::parse(chord).expect("chord parses")),
                "{chord}"
            );
        }
        for chord in [
            "ctrl-c", "ctrl-k", "ctrl-p", "enter", "tab", "escape", "r", "? ", "g",
        ] {
            assert!(
                !reserved_chord(&gpui::Keystroke::parse(chord.trim()).expect("chord parses")),
                "{chord}"
            );
        }
    }

    #[test]
    fn active_tab_uses_the_terminal_surface_and_inactive_tabs_the_grey_bar() {
        for appearance in [gpui::WindowAppearance::Dark, gpui::WindowAppearance::Light] {
            let theme = Theme::for_appearance(appearance);
            assert_eq!(tab_background(theme, true), theme.terminal.background);
            assert_eq!(tab_background(theme, false), theme.terminal.tab_bar);
            assert_ne!(tab_background(theme, true), tab_background(theme, false));
            assert_ne!(theme.terminal.tab_bar, theme.colors.bg);
        }
    }

    #[test]
    fn indexed_colors_cover_the_cube_and_grayscale_ramp() {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
        assert_eq!(index_color(1, theme), Some(theme.terminal.ansi[1]));
        let cube = index_color(16, theme).expect("cube start");
        assert_eq!(cube, gpui::rgb(0));
        let grayscale = index_color(232, theme).expect("grayscale start");
        assert_eq!(grayscale, gpui::rgb(0x080808));
    }
}
