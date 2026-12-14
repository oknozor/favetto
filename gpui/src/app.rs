//! Root view: the navigation frame from docs/design/gpui-client.md §1.
//!
//! The shell has three bounded regions (sidebar, working list, detail), a top
//! bar with the repo and connection pill, a status bar, the command palette
//! and the shortcut sheet. Routes are entities; the active route lives in
//! [`ClientState`] so the sidebar, palette and views never disagree.
//!
//! Responsive behaviour: wide windows render three columns; below
//! [`crate::theme::NARROW_BREAKPOINT`] the detail region is a pushed page. The
//! GPUI version pinned for this workspace has no container-query primitive, so
//! [`crate::layout::container_query`] reads the equivalent full-window width.

use gpui::{
    div, prelude::*, px, Animation, AnimationExt, AnyElement, App, Context, Div, Entity,
    FocusHandle, Hsla, IntoElement, MouseButton, Render, Stateful, Window,
};

use crate::actions::{
    self, AgentClose, AgentInterrupt, AgentNewSession, AgentSessionSearch, AgentSessions,
    CatalogChoiceNext, CatalogChoicePrev, CatalogFieldNext, CatalogFieldPrev, CatalogLaunchSubmit,
    CatalogNewOneshot, CatalogSearch, CatalogToggleFolder, CloseOverlay, DetailPromptComplete,
    DetailPromptNext, DetailPromptPrev, DetailPromptSend, DiffCopyPatch, DiffFilter, DiffNextFile,
    DiffPrevFile, DiffRefresh, DiffScrollDown, DiffScrollPageDown, DiffScrollPageUp, DiffScrollUp,
    DiffTargetCancel, DiffTargetConfirm, DiffTargetDown, DiffTargetUp, ElicitationCancel,
    ElicitationConfirm, ElicitationDecline, ElicitationEdit, ElicitationLeft, ElicitationNext,
    ElicitationPrev, ElicitationRight, ElicitationToggle, FileViewerClose, FocusNext, FocusPrev,
    GoAgent, GoCatalog, GoChanges, GoInbox, GoSchedules, GoSettings, GoTasks, GoWorkflows,
    ListDown, ListEnd, ListHome, ListOpen, ListPageDown, ListPageUp, ListUp, OpenFile,
    PaletteConfirm, PaletteDown, PaletteUp, QuickLaunchTask, QuickTaskConfirm, QuickTaskDown,
    QuickTaskUp, Refresh, RepoPickerConfirm, RepoPickerDown, RepoPickerUp, RevealFile,
    ScheduleDelete, ScheduleEdit, ScheduleFieldNext, ScheduleFieldPrev, ScheduleNew,
    ScheduleSubmit, ScheduleToggleEnabled, SettingsActivate, SettingsFieldNext, SettingsFieldPrev,
    SettingsSave, SettingsSectionNext, SettingsSectionPrev, SettingsTest, SwitchRepository,
    TaskCancel, TaskConfirmAccept, TaskConfirmReject, TaskDismissLaunch, TaskFilterNext,
    TaskFilterPrev, TaskRetry, TaskSearch, TerminalChooseRepo, TerminalCloseTab, TerminalNewTab,
    TerminalNextTab, TerminalPrevTab, TextBackspace, TextCopy, TextCut, TextDelete,
    TextDeleteWordBackward, TextDeleteWordForward, TextMoveDown, TextMoveEnd, TextMoveHome,
    TextMoveLeft, TextMoveRight, TextMoveUp, TextMoveWordLeft, TextMoveWordRight, TextNewline,
    TextPaste, TextSelectAll, TextSelectDown, TextSelectEnd, TextSelectHome, TextSelectLeft,
    TextSelectRight, TextSelectUp, TextSelectWordLeft, TextSelectWordRight, ToggleFilesPanel,
    TogglePalette, ToggleShortcuts, ToggleTerminal, WorkflowCancelRoot, WorkflowOpenInInbox,
    WorkflowRetryInstance, WorkflowRootNext, WorkflowRootPrev,
};
use crate::catalog::{CatalogStatus, OneShotFocus};
use crate::components;
use crate::layout::{container_query, shortcut_sheet_layout, DetailWidth, LayoutMode};
use crate::palette::{CommandKind, CommandPalette};
use crate::repos::RepoOption;
use crate::resize::{ResizeDrag, ResizePreview, ResizeStart};
use crate::routes::Route;
use crate::schedules::ScheduleField;
use crate::state::{ClientState, TaskConfirm, Toast, ToastKind};
use crate::tasks::TaskCommand;
use crate::text_element::{TextEditState, TextElement, TextHost};
use crate::text_input::{TextInput, TextTarget};
use crate::theme::{
    Theme, DETAIL_MIN_WIDTH, FILES_PANEL_MIN_WIDTH, RESIZE_HANDLE, SIDEBAR_WIDTH, STATUS_BAR_HEIGHT,
};
use crate::views::{
    AgentView, CatalogView, DetailView, DiffView, FileViewerView, FilesView, InboxView,
    SchedulesView, SettingsView, TerminalView, WorkflowsView,
};
use crate::workflow::WorkflowCancelConfirm;
use crate::workspace::{DockSide, PanelSizing, WorkspaceGeometry};

/// A Home/End/Page key, routed to the active list.
enum ListJump {
    Home,
    End,
    PageUp,
    PageDown,
}

/// What Escape does once no modal, sheet, search field or confirmation consumed
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EscapeFallback {
    /// Release the follow-up composer (its picker first, then focus).
    Composer,
    /// Dismiss the narrow session drawer and return focus to its toggle.
    SessionDrawer,
    /// A docked session panel is persistent, so Escape closes nothing.
    DockedSessionPanel,
    /// Leave a pushed detail page.
    DetailPage,
    /// Nothing owns the key.
    None,
}

/// Where keyboard focus should go when a panel or modal closes.
#[derive(Clone, Debug)]
enum FocusOwner {
    /// The route content anchor.
    Root,
    /// The focused terminal panel.
    Terminal,
    /// The Files tree.
    Files,
    /// Any other concrete focus handle (a top-bar control, diff selector, ...).
    Handle(FocusHandle),
}

/// Decide the post-overlay Escape fallback.
///
/// The session panel belongs to the Agent surface. Only its narrow drawer is a
/// topmost layer; the docked panel is persistent and must never consume Escape
/// from a composer, a pushed page or another route (issue #602). The composer
/// comes before the pushed detail so `Esc` releases the picker/composer before
/// it steps back (docs/guide/desktop-client.md).
fn escape_fallback(
    route: Route,
    layout: LayoutMode,
    session_panel_open: bool,
    composer_active: bool,
    detail_open: bool,
) -> EscapeFallback {
    if session_panel_open && route == Route::Agent && layout == LayoutMode::Narrow {
        EscapeFallback::SessionDrawer
    } else if composer_active {
        EscapeFallback::Composer
    } else if detail_open {
        EscapeFallback::DetailPage
    } else if session_panel_open && route == Route::Agent {
        EscapeFallback::DockedSessionPanel
    } else {
        EscapeFallback::None
    }
}

/// The route entities, created once with the shell.
struct RouteViews {
    inbox: Entity<InboxView>,
    diff: Entity<DiffView>,
    agent: Entity<AgentView>,
    catalog: Entity<CatalogView>,
    workflows: Entity<WorkflowsView>,
    schedules: Entity<SchedulesView>,
    settings: Entity<SettingsView>,
}

/// One arrow-key step in the Changes diff body.
const DIFF_SCROLL_STEP: f32 = 20.0;

/// The editing commands the keymap and text actions share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextCommand {
    MoveLeft,
    MoveRight,
    MoveWordLeft,
    MoveWordRight,
    MoveHome,
    MoveEnd,
    MoveUp,
    MoveDown,
    SelectLeft,
    SelectRight,
    SelectWordLeft,
    SelectWordRight,
    SelectHome,
    SelectEnd,
    SelectUp,
    SelectDown,
    SelectAll,
    Backspace,
    Delete,
    DeleteWordBackward,
    DeleteWordForward,
    Newline,
}

fn apply_text_command(input: &mut TextInput, command: TextCommand, multiline: bool) -> bool {
    match command {
        TextCommand::MoveLeft => input.move_left(),
        TextCommand::MoveRight => input.move_right(),
        TextCommand::MoveWordLeft => input.move_word_left(),
        TextCommand::MoveWordRight => input.move_word_right(),
        TextCommand::MoveHome => input.move_home(),
        TextCommand::MoveEnd => input.move_end(),
        TextCommand::MoveUp => input.move_line_up(),
        TextCommand::MoveDown => input.move_line_down(),
        TextCommand::SelectLeft => input.select_left(),
        TextCommand::SelectRight => input.select_right(),
        TextCommand::SelectWordLeft => input.select_word_left(),
        TextCommand::SelectWordRight => input.select_word_right(),
        TextCommand::SelectHome => input.select_home(),
        TextCommand::SelectEnd => input.select_end(),
        TextCommand::SelectUp => input.select_line_up(),
        TextCommand::SelectDown => input.select_line_down(),
        TextCommand::SelectAll => input.select_all(),
        TextCommand::Backspace => input.backspace(),
        TextCommand::Delete => input.delete(),
        TextCommand::DeleteWordBackward => input.delete_word_backwards(),
        TextCommand::DeleteWordForward => input.delete_word_forwards(),
        TextCommand::Newline => {
            if !multiline {
                return false;
            }
            input.insert("\n");
        }
    }
    true
}

/// The root shell view.
pub struct RootView {
    state: Entity<ClientState>,
    views: RouteViews,
    detail: Entity<DetailView>,
    terminal: Entity<TerminalView>,
    modal_return_focus: Option<FocusOwner>,
    terminal_return_focus: Option<FocusOwner>,
    files_return_focus: Option<FocusOwner>,
    repo_picker_return_focus: Option<FocusOwner>,
    terminal_was_open: bool,
    files: Entity<FilesView>,
    file_viewer: Entity<FileViewerView>,
    file_viewer_was_open: bool,
    palette: CommandPalette,
    shortcuts_open: bool,
    root_focus: FocusHandle,
    nav_focus: Vec<FocusHandle>,
    palette_focus: FocusHandle,
    palette_button_focus: FocusHandle,
    repo_button_focus: FocusHandle,
    files_button_focus: FocusHandle,
    repo_picker_focus: FocusHandle,
    repo_picker_was_open: bool,
    quick_task_focus: FocusHandle,
    settings_button_focus: FocusHandle,
    shortcuts_button_focus: FocusHandle,
    reconnect_button_focus: FocusHandle,
    terminal_button_focus: FocusHandle,
    toast_dismiss_focus: FocusHandle,
    confirm_back_focus: FocusHandle,
    confirm_accept_focus: FocusHandle,
    confirm_copy_focus: FocusHandle,
    toast_copy_focus: FocusHandle,
    shortcuts_close_focus: FocusHandle,
    detail_width: DetailWidth,
    detail_resize: Option<ResizeStart>,
    /// Shaped palette lines for click-to-place-caret and drag selection.
    palette_text: TextEditState,
}

/// The full-window frame every route lives in.
///
/// `w_full()` is not redundant with `h_full()`: GPUI lays a root view out at
/// its content width when no width is requested. A window wider than that
/// content would then leave the surplus columns unpainted (the black strip
/// from issue #441) and the working list would never receive its share of the
/// extra space. Keeping both axes explicit makes the resize contract testable.
fn shell_root() -> Div {
    div().relative().flex().flex_col().w_full().h_full()
}

impl RootView {
    /// Build the shell, create the route entities, and focus the root anchor so
    /// `⌘K` and `g`-jumps work from launch.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(ClientState::new);
        Self::new_with_state(state, window, cx)
    }

    /// Build the shell around an existing state entity. Tests use this to seed
    /// the workspace without starting a daemon runtime.
    #[cfg(test)]
    fn new_for_test(
        state: Entity<ClientState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_state(state, window, cx)
    }
    fn new_with_state(
        state: Entity<ClientState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&state, |_this, _state, cx| cx.notify()).detach();

        let views = RouteViews {
            inbox: cx.new(|cx| InboxView::new(state.clone(), cx)),
            diff: cx.new(|cx| DiffView::new(state.clone(), cx)),
            agent: cx.new(|cx| AgentView::new(state.clone(), window, cx)),
            catalog: cx.new(|cx| CatalogView::new(state.clone(), window, cx)),
            workflows: cx.new(|cx| WorkflowsView::new(state.clone(), cx)),
            schedules: cx.new(|cx| SchedulesView::new(state.clone(), cx)),
            settings: cx.new(|cx| SettingsView::new(state.clone(), cx)),
        };
        let detail = cx.new(|cx| DetailView::new(state.clone(), cx));
        let terminal = cx.new(|cx| TerminalView::new(state.clone(), cx));
        cx.observe(&terminal, |_this, _terminal, cx| cx.notify())
            .detach();
        let files = cx.new(|cx| FilesView::new(state.clone(), cx));
        let file_viewer = cx.new(|cx| FileViewerView::new(state.clone(), cx));

        let root_focus = cx.focus_handle();
        let palette_focus = cx.focus_handle().tab_index(100).tab_stop(true);
        let palette_button_focus = cx.focus_handle().tab_index(1).tab_stop(true);
        let repo_button_focus = cx.focus_handle().tab_index(2).tab_stop(true);
        let files_button_focus = cx.focus_handle().tab_index(4).tab_stop(true);
        let repo_picker_focus = cx.focus_handle().tab_index(100).tab_stop(true);
        let quick_task_focus = cx.focus_handle().tab_index(100).tab_stop(true);
        let settings_button_focus = cx.focus_handle().tab_index(3).tab_stop(true);
        let nav_focus = Route::ALL
            .iter()
            .map(|route| {
                cx.focus_handle()
                    .tab_index(10 + route.index() as isize)
                    .tab_stop(true)
            })
            .collect();
        let shortcuts_button_focus = cx.focus_handle().tab_index(70).tab_stop(true);
        let reconnect_button_focus = cx.focus_handle().tab_index(71).tab_stop(true);
        let terminal_button_focus = cx.focus_handle().tab_index(72).tab_stop(true);
        let toast_dismiss_focus = cx.focus_handle().tab_index(73).tab_stop(true);
        let confirm_back_focus = cx.focus_handle().tab_index(74).tab_stop(true);
        let confirm_accept_focus = cx.focus_handle().tab_index(75).tab_stop(true);
        let confirm_copy_focus = cx.focus_handle().tab_index(76).tab_stop(true);
        let toast_copy_focus = cx.focus_handle().tab_index(77).tab_stop(true);
        let shortcuts_close_focus = cx.focus_handle().tab_index(100).tab_stop(true);

        state.update(cx, |state, _| state.set_shell_focus(root_focus.clone()));
        window.focus(&root_focus);

        Self {
            state,
            views,
            detail,
            terminal,
            modal_return_focus: None,
            terminal_return_focus: None,
            files_return_focus: None,
            repo_picker_return_focus: None,
            terminal_was_open: false,
            files,
            file_viewer,
            file_viewer_was_open: false,
            palette: CommandPalette::default(),
            shortcuts_open: false,
            root_focus,
            nav_focus,
            palette_focus,
            palette_button_focus,
            repo_button_focus,
            files_button_focus,
            repo_picker_focus,
            repo_picker_was_open: false,
            quick_task_focus,
            settings_button_focus,
            shortcuts_button_focus,
            reconnect_button_focus,
            terminal_button_focus,
            toast_dismiss_focus,
            confirm_back_focus,
            confirm_accept_focus,
            confirm_copy_focus,
            toast_copy_focus,
            shortcuts_close_focus,
            detail_width: DetailWidth::new(f32::from(window.viewport_size().width)),
            detail_resize: None,
            palette_text: TextEditState::default(),
        }
    }

    fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.close_repo_picker();
            state.navigate(route);
            cx.notify();
        });
        // `ClientState::navigate` closes the viewer; clear the shell's
        // open/closed bookkeeping so render does not restore focus to the
        // Files tree and override navigation's root focus.
        self.file_viewer_was_open = false;
        self.palette.close();
        self.shortcuts_open = false;
        cx.notify();
    }

    fn active_terminal_checkout(&self, cx: &App) -> Option<crate::repos::RepoCheckout> {
        self.state.read(cx).active_repo_checkout()
    }

    fn capture_focus(&self, window: &Window, cx: &App) -> FocusOwner {
        if self.terminal.read(cx).is_focused(window) {
            FocusOwner::Terminal
        } else if self.files.read(cx).tree_focused(window, cx) {
            FocusOwner::Files
        } else if self.root_focus.is_focused(window) {
            FocusOwner::Root
        } else if let Some(handle) = window.focused(cx) {
            FocusOwner::Handle(handle)
        } else {
            FocusOwner::Root
        }
    }

    fn focus_owner(&self, owner: FocusOwner, window: &mut Window, cx: &App) -> bool {
        match owner {
            FocusOwner::Root => {
                window.focus(&self.root_focus);
                true
            }
            FocusOwner::Terminal if self.terminal.read(cx).is_open() => {
                self.terminal.read(cx).focus(window);
                true
            }
            FocusOwner::Files if self.state.read(cx).files_panel_open() => {
                self.files.read(cx).focus_tree(window);
                true
            }
            FocusOwner::Handle(handle) => {
                window.focus(&handle);
                true
            }
            _ => false,
        }
    }

    fn restore_owner(
        &self,
        owner: Option<FocusOwner>,
        fallback: FocusOwner,
        window: &mut Window,
        cx: &App,
    ) {
        if let Some(owner) = owner {
            if self.focus_owner(owner, window, cx) {
                return;
            }
        }
        if !self.focus_owner(fallback, window, cx) {
            window.focus(&self.root_focus);
        }
    }

    fn remember_focus(&mut self, window: &Window, cx: &App) {
        self.modal_return_focus = Some(self.capture_focus(window, cx));
    }

    fn restore_shell_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.modal_return_focus.take();
        self.restore_owner(owner, FocusOwner::Root, window, cx);
        cx.notify();
    }

    fn restore_modal_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.modal_return_focus.take();
        self.restore_owner(owner, FocusOwner::Root, window, cx);
    }

    fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal.read(cx).is_open() {
            let was_focused = self.terminal.read(cx).is_focused(window);
            self.terminal.update(cx, |terminal, cx| {
                terminal.toggle(None, cx);
            });
            if was_focused {
                let owner = self.terminal_return_focus.take();
                self.restore_owner(owner, FocusOwner::Root, window, cx);
            } else {
                self.terminal_return_focus = None;
            }
        } else {
            self.terminal_return_focus = Some(self.capture_focus(window, cx));
            let checkout = self.active_terminal_checkout(cx);
            self.terminal.update(cx, |terminal, cx| {
                terminal.toggle(checkout, cx);
            });
            self.terminal.read(cx).focus(window);
        }
        cx.notify();
    }

    fn new_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.terminal.read(cx).is_focused(window) {
            self.terminal_return_focus = Some(self.capture_focus(window, cx));
        }
        let checkout = self.active_terminal_checkout(cx);
        self.terminal
            .update(cx, |terminal, cx| terminal.new_tab(checkout, cx));
        self.terminal.read(cx).focus(window);
        cx.notify();
    }

    fn close_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_focused = self.terminal.read(cx).is_focused(window);
        self.terminal
            .update(cx, |terminal, _cx| terminal.close_active());
        if self.terminal.read(cx).is_open() {
            self.terminal.read(cx).focus(window);
        } else if was_focused {
            let owner = self.terminal_return_focus.take();
            self.restore_owner(owner, FocusOwner::Root, window, cx);
        } else {
            self.terminal_return_focus = None;
        }
        cx.notify();
    }

    fn open_files_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.files_return_focus = Some(self.capture_focus(window, cx));
        self.state.update(cx, |state, cx| {
            state.open_files_panel(true);
            cx.notify();
        });
        self.files.read(cx).focus_tree(window);
        cx.notify();
    }

    fn close_files_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        fallback: FocusOwner,
    ) {
        let owned = self.files.read(cx).tree_focused(window, cx)
            || (self.state.read(cx).files_filter_active() && self.root_focus.is_focused(window));
        self.state.update(cx, |state, cx| {
            state.open_files_panel(false);
            cx.notify();
        });
        if owned {
            let owner = self.files_return_focus.take();
            self.restore_owner(owner, fallback, window, cx);
        } else {
            self.files_return_focus = None;
        }
        cx.notify();
    }

    /// Open or close the global Files dock and move focus with it.
    ///
    /// Opening focuses the tree; closing returns focus to its previous owner
    /// (or the route content when opened from there). Closing never steals
    /// focus from another surface such as the terminal.
    fn toggle_files_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.read(cx).files_panel_open() {
            self.close_files_panel(window, cx, FocusOwner::Root);
        } else {
            self.open_files_panel(window, cx);
        }
    }

    /// Close the read-only file viewer and restore focus to the Files tree or
    /// the shell control that opened it.
    fn close_file_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let was_open = self.state.read(cx).file_viewer_open();
        if was_open {
            self.state.update(cx, |state, cx| {
                state.close_file_viewer(cx);
                cx.notify();
            });
        }
        self.file_viewer_was_open = false;
        if was_open {
            if self.state.read(cx).files_panel_open() {
                self.files.read(cx).focus_tree(window);
            } else {
                window.focus(&self.root_focus);
            }
            cx.notify();
        }
        was_open
    }

    fn select_next_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal
            .update(cx, |terminal, _cx| terminal.select_next());
        if self.terminal.read(cx).is_open() {
            self.terminal.read(cx).focus(window);
        }
        cx.notify();
    }

    fn select_prev_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal
            .update(cx, |terminal, _cx| terminal.select_prev());
        if self.terminal.read(cx).is_open() {
            self.terminal.read(cx).focus(window);
        }
        cx.notify();
    }

    /// Whether the Files panel currently docks rather than floating.
    fn files_panel_docked(&self, window: &Window, cx: &gpui::App) -> bool {
        let state = self.state.read(cx);
        let route = state.active_route();
        let detail_open = state.is_detail_open() && route.shows_detail();
        let width = state.files_panel_width().width();
        let mut probe = WorkspaceGeometry::new(window.viewport_size().into())
            .with_left(PanelSizing::new(width, FILES_PANEL_MIN_WIDTH, f32::MAX));
        if container_query(window.viewport_size().width) == LayoutMode::Wide
            && route.shows_detail()
            && (route.always_reserves_detail_column() || detail_open)
        {
            probe = probe.with_right(PanelSizing::new(
                self.detail_width.width(),
                DETAIL_MIN_WIDTH,
                f32::MAX,
            ));
        }
        probe.dock_or_drawer(DockSide::Left, width).is_docked()
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_focus(window, cx);
        self.shortcuts_open = false;
        self.state.update(cx, |state, cx| {
            state.cancel_task_confirm();
            state.close_repo_picker();
            state.close_quick_tasks();
            cx.notify();
        });
        self.palette.open();
        window.focus(&self.palette_focus);
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette.close();
        self.restore_shell_focus(window, cx);
    }

    fn toggle_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shortcuts_open {
            self.remember_focus(window, cx);
        }
        self.shortcuts_open = !self.shortcuts_open;
        if self.shortcuts_open {
            self.palette.close();
            self.state.update(cx, |state, cx| {
                state.cancel_task_confirm();
                state.close_repo_picker();
                state.close_quick_tasks();
                cx.notify();
            });
            window.focus(&self.shortcuts_close_focus);
        } else {
            self.restore_shell_focus(window, cx);
        }
        cx.notify();
    }

    /// Open the searchable repository switcher (the top-bar button or palette).
    fn open_repo_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self
            .modal_return_focus
            .take()
            .unwrap_or_else(|| self.capture_focus(window, cx));
        self.repo_picker_return_focus = Some(owner);
        self.palette.close();
        self.shortcuts_open = false;
        self.state.update(cx, |state, cx| {
            state.cancel_task_confirm();
            state.cancel_workflow_confirm();
            if state.active_route() == Route::Schedules {
                state.cancel_schedule_confirm();
            }
            state.close_quick_tasks();
            state.open_repo_picker();
            cx.notify();
        });
        window.focus(&self.repo_picker_focus);
        cx.notify();
    }

    fn close_repo_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.repo_picker_was_open = false;
        self.state.update(cx, |state, cx| {
            state.close_repo_picker();
            cx.notify();
        });
        let owner = self.repo_picker_return_focus.take();
        self.restore_owner(
            owner,
            FocusOwner::Handle(self.repo_button_focus.clone()),
            window,
            cx,
        );
        cx.notify();
    }

    fn move_repo_picker(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.move_repo_picker_selection(delta);
            cx.notify();
        });
    }

    fn accept_repo_picker(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.activate_repo_selected();
            cx.notify();
        });
    }

    /// Open the Ctrl+P quick-launch picker from any surface.
    fn open_quick_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_focus(window, cx);
        self.palette.close();
        self.shortcuts_open = false;
        self.state.update(cx, |state, cx| {
            state.cancel_task_confirm();
            state.close_repo_picker();
            state.open_quick_tasks();
            cx.notify();
        });
        window.focus(&self.quick_task_focus);
        cx.notify();
    }

    fn close_quick_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.close_quick_tasks();
            cx.notify();
        });
        self.restore_shell_focus(window, cx);
    }

    fn toggle_quick_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.read(cx).quick_tasks_open() {
            self.close_quick_tasks(window, cx);
        } else {
            self.open_quick_tasks(window, cx);
        }
    }

    fn move_quick_task(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.move_quick_task_selection(delta);
            cx.notify();
        });
    }

    /// Enter/click: open the Catalog launch sheet for the highlighted task.
    fn accept_quick_task(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opened = self.state.update(cx, |state, cx| {
            if let Some(index) = index {
                state.select_quick_task(index);
            }
            let opened = state.open_highlighted_quick_task(cx);
            cx.notify();
            opened
        });
        if opened {
            window.focus(&self.root_focus);
        } else if !self.state.read(cx).quick_tasks_open() {
            self.restore_modal_focus(window, cx);
        }
        cx.notify();
    }

    /// Escape closes the topmost transient overlay: the quick picker, palette,
    /// shortcut sheet, repo picker, confirmation, route editor/search field or
    /// focused Settings control. Returns whether it consumed the key, so the
    /// caller can then fall back to the composer, session panel or pushed
    /// detail page.
    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.state.read(cx).quick_tasks_open() {
            self.close_quick_tasks(window, cx);
            true
        } else if self.palette.is_open() {
            self.close_palette(window, cx);
            true
        } else if self.shortcuts_open {
            self.shortcuts_open = false;
            self.restore_shell_focus(window, cx);
            true
        } else if self.state.read(cx).repo_picker_open() {
            self.close_repo_picker(window, cx);
            true
        } else {
            let (had_dialog, had_catalog_form, had_schedule_sheet) = {
                let state = self.state.read(cx);
                (
                    state.task_confirm().is_some()
                        || state.workflow_confirm().is_some()
                        || (state.active_route() == Route::Schedules
                            && state.schedule_confirm().is_some()),
                    state.active_route() == Route::Catalog && state.catalog().any_form_open(),
                    state.active_route() == Route::Schedules && state.schedule_editor_open(),
                )
            };
            let consumed = self.state.update(cx, |state, cx| {
                let consumed = if state.task_confirm().is_some() {
                    state.cancel_task_confirm();
                    true
                } else if state.workflow_confirm().is_some() {
                    state.cancel_workflow_confirm();
                    true
                } else if state.active_route() == Route::Schedules
                    && state.schedule_confirm().is_some()
                {
                    state.cancel_schedule_confirm();
                    true
                } else if state.active_route() == Route::Inbox && state.close_needs_lens() {
                    // Esc first releases the Needs you lens, then the search
                    // field; a later Esc can still step back from a detail.
                    true
                } else if state.active_route() == Route::Inbox && state.clear_tasks_search() {
                    // Esc is consumed by the search field; a later Esc can
                    // release the composer or step back from a pushed detail.
                    true
                } else if state.active_route() == Route::Catalog && state.close_catalog_overlay() {
                    // The launch sheet, then the one-shot sheet, then the
                    // search field consume Esc in that order.
                    true
                } else if state.active_route() == Route::Schedules && state.schedule_editor_open() {
                    state.close_schedule_editor();
                    true
                } else if state.active_route() == Route::Changes && state.close_diff_overlay() {
                    // The target picker, then the file filter, consume Esc.
                    true
                } else if state.active_route() == Route::Settings && state.settings_blur() {
                    // Esc leaves the focused connection field first.
                    true
                } else {
                    false
                };
                cx.notify();
                consumed
            });
            if consumed {
                let (dialog_closed, catalog_form_closed, schedule_sheet_closed) = {
                    let state = self.state.read(cx);
                    (
                        had_dialog
                            && state.task_confirm().is_none()
                            && state.workflow_confirm().is_none()
                            && state.schedule_confirm().is_none(),
                        had_catalog_form && !state.catalog().any_form_open(),
                        had_schedule_sheet && !state.schedule_editor_open(),
                    )
                };
                if dialog_closed || catalog_form_closed || schedule_sheet_closed {
                    self.restore_modal_focus(window, cx);
                } else {
                    window.focus(&self.root_focus);
                }
            }
            consumed
        }
    }

    /// Escape steps back from a pushed detail page. Returns whether one was
    /// open.
    fn close_detail_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let closed = self.state.update(cx, |state, cx| {
            let open = state.is_detail_open();
            if open {
                state.close_detail();
                cx.notify();
            }
            open
        });
        if closed {
            window.focus(&self.root_focus);
        }
        closed
    }

    fn on_jump(&mut self, action: &dyn gpui::Action, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(route) = actions::route_for_action(action) {
            self.navigate(route, cx);
            window.focus(&self.root_focus);
        }
    }

    fn move_palette(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.palette.move_selection(delta);
        cx.notify();
    }

    /// Move the active list highlight. The shell keeps focus, so the list stays
    /// one keystroke away.
    fn move_list(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        let route = self.state.read(cx).active_route();
        let session_panel_active = route == Route::Agent
            && self.state.read(cx).agent_sessions_menu_open()
            && (self.state.read(cx).agent_session_search_active()
                || self.views.agent.read(cx).session_panel_focused(window, cx));
        match route {
            Route::Inbox => self.state.update(cx, |state, cx| {
                state.move_inbox_selection(delta);
                cx.notify();
            }),
            Route::Agent => self.state.update(cx, |state, cx| {
                if session_panel_active {
                    state.move_agent_session_selection(delta);
                } else if !state.agent_sessions_menu_open()
                    && state.standalone_agent().session_id.is_none()
                {
                    state.cycle_standalone_agent(delta);
                }
                cx.notify();
            }),
            Route::Catalog => self.state.update(cx, |state, cx| {
                if state.catalog().launch().is_some() {
                    state.cycle_catalog_form_focus(delta);
                } else if state
                    .catalog()
                    .oneshot()
                    .is_some_and(|form| form.focused == OneShotFocus::Agent)
                {
                    state.cycle_oneshot_agent(delta);
                } else if state.catalog().oneshot().is_none() {
                    state.move_catalog_selection(delta);
                }
                cx.notify();
            }),
            Route::Workflows => self.state.update(cx, |state, cx| {
                state.move_workflow_selection(delta);
                cx.notify();
            }),
            Route::Schedules => self.state.update(cx, |state, cx| {
                if state.schedule_editor_open() {
                    // The sheet owns ↑/↓ while its task picker is focused;
                    // otherwise the keys do not move the table behind the modal.
                    if state.schedule_focus() == Some(ScheduleField::Task) {
                        state.cycle_schedule_task(delta);
                    }
                } else {
                    state.move_schedule_selection(delta);
                }
                cx.notify();
            }),
            Route::Changes | Route::Settings => {}
        }
    }

    /// Home/End/PageUp/PageDown on the active list.
    fn jump_list(&mut self, jump: ListJump, window: &Window, cx: &mut Context<Self>) {
        let route = self.state.read(cx).active_route();
        if route == Route::Agent {
            let panel_active = self.state.read(cx).agent_sessions_menu_open()
                && (self.state.read(cx).agent_session_search_active()
                    || self.views.agent.read(cx).session_panel_focused(window, cx));
            if panel_active {
                self.state.update(cx, |state, cx| {
                    match jump {
                        ListJump::Home => state.jump_agent_session_selection(false),
                        ListJump::End => state.jump_agent_session_selection(true),
                        ListJump::PageUp => state.page_agent_session_selection(-1),
                        ListJump::PageDown => state.page_agent_session_selection(1),
                    }
                    cx.notify();
                });
            }
            return;
        }
        if route == Route::Workflows {
            self.state.update(cx, |state, cx| {
                match jump {
                    ListJump::Home => state.workflow_selection_edge(false),
                    ListJump::End => state.workflow_selection_edge(true),
                    ListJump::PageUp => state.workflow_selection_page(-1),
                    ListJump::PageDown => state.workflow_selection_page(1),
                }
                cx.notify();
            });
            return;
        }
        if route == Route::Schedules {
            self.state.update(cx, |state, cx| {
                match jump {
                    ListJump::Home | ListJump::PageUp => state.schedule_selection_edge(false),
                    ListJump::End | ListJump::PageDown => state.schedule_selection_edge(true),
                }
                cx.notify();
            });
            return;
        }
        if route != Route::Inbox {
            return;
        }
        self.state.update(cx, |state, cx| {
            match jump {
                ListJump::Home => state.inbox_home(),
                ListJump::End => state.inbox_end(),
                ListJump::PageUp => state.inbox_page(-1),
                ListJump::PageDown => state.inbox_page(1),
            }
            cx.notify();
        });
    }

    /// Open the highlighted row's detail (step 06 fills the detail).
    fn open_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let route = self.state.read(cx).active_route();
        // The session panel is a real focus target, so Enter belongs to it
        // whenever the panel or one of its rows owns focus.
        if route == Route::Agent
            && self.state.read(cx).agent_sessions_menu_open()
            && (self.state.read(cx).agent_session_search_active()
                || self.views.agent.read(cx).session_panel_focused(window, cx))
        {
            self.state.update(cx, |state, cx| {
                state.open_highlighted_agent_session(cx);
                cx.notify();
            });
            return;
        }
        // Tab focus can land on a real button. Enter then belongs to that
        // button (GPUI activates it on key-up), not to the list underneath.
        if window.focused(cx).as_ref() != Some(&self.root_focus) {
            return;
        }
        match route {
            Route::Inbox => self.state.update(cx, |state, cx| {
                state.open_inbox_selected();
                cx.notify();
            }),
            Route::Agent => {
                let panel_active = self.state.read(cx).agent_sessions_menu_open()
                    && (self.state.read(cx).agent_session_search_active()
                        || self.views.agent.read(cx).session_panel_focused(window, cx));
                self.state.update(cx, |state, cx| {
                    if panel_active {
                        state.open_highlighted_agent_session(cx);
                    } else if !state.agent_sessions_menu_open() {
                        state.start_standalone_agent(cx);
                    }
                    cx.notify();
                });
            }
            Route::Catalog => {
                let owner = self.capture_focus(window, cx);
                let opened = self.state.update(cx, |state, cx| {
                    state.open_catalog_selected();
                    cx.notify();
                    state.catalog().launch().is_some()
                });
                if opened && self.modal_return_focus.is_none() {
                    self.modal_return_focus = Some(owner);
                }
            }
            Route::Workflows => self.state.update(cx, |state, cx| {
                state.open_workflow_selected_in_place();
                cx.notify();
            }),
            Route::Schedules => self.state.update(cx, |state, cx| {
                state.open_schedule_selected(cx);
                cx.notify();
            }),
            Route::Changes | Route::Settings => {}
        }
    }

    /// `[` / `]` on the Inbox status segmented control.
    fn cycle_task_filter(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.cycle_tasks_filter(delta);
            cx.notify();
        });
    }

    /// `c` / `r`: open the confirmation, explaining when the action cannot
    /// apply (a live run cannot be retried, a finished one cannot be cancelled).
    fn request_task_action(
        &mut self,
        action: TaskCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = self.capture_focus(window, cx);
        let opened = self.state.update(cx, |state, cx| {
            state.request_task_action(action, cx);
            cx.notify();
            state.task_confirm().is_some()
        });
        if opened && self.modal_return_focus.is_none() {
            self.modal_return_focus = Some(owner);
        }
    }

    /// Enter/Space on the confirmation: apply optimistically and reconcile.
    fn accept_task_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The Back button owns Enter while it is focused; otherwise the shell's
        // confirm action would contradict the visible focus.
        if window.focused(cx).as_ref() == Some(&self.confirm_back_focus) {
            return;
        }
        let route = self.state.read(cx).active_route();
        self.state.update(cx, |state, cx| {
            if route == Route::Workflows {
                state.accept_workflow_confirm(cx);
            } else if route == Route::Schedules {
                state.accept_schedule_confirm(cx);
            } else {
                state.accept_task_confirm(cx);
            }
            cx.notify();
        });
        let still_open = {
            let state = self.state.read(cx);
            state.task_confirm().is_some()
                || state.workflow_confirm().is_some()
                || state.schedule_confirm().is_some()
        };
        if still_open {
            window.focus(&self.confirm_back_focus);
        } else {
            self.restore_modal_focus(window, cx);
        }
    }

    /// Esc on the confirmation.
    fn dismiss_task_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let route = self.state.read(cx).active_route();
        self.state.update(cx, |state, cx| {
            if route == Route::Workflows {
                state.cancel_workflow_confirm();
            } else if route == Route::Schedules {
                state.cancel_schedule_confirm();
            } else {
                state.cancel_task_confirm();
            }
            cx.notify();
        });
        self.restore_modal_focus(window, cx);
    }

    fn focus_task_search(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.activate_tasks_search();
            cx.notify();
        });
    }

    fn focus_catalog_search(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.activate_catalog_search();
            cx.notify();
        });
    }

    fn open_oneshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.capture_focus(window, cx);
        let opened = self.state.update(cx, |state, cx| {
            state.open_oneshot();
            cx.notify();
            state.catalog().oneshot().is_some()
        });
        if opened && self.modal_return_focus.is_none() {
            self.modal_return_focus = Some(owner);
        }
    }

    /// The sheet's submit chord. Validation stays inline; the action is a
    /// no-op when no sheet is open.
    fn submit_catalog_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_form = self.state.read(cx).catalog().any_form_open();
        self.state.update(cx, |state, cx| {
            if state.catalog().launch().is_some() {
                state.submit_catalog_launch();
            } else if state.catalog().oneshot().is_some() {
                state.submit_oneshot();
            }
            cx.notify();
        });
        if had_form && !self.state.read(cx).catalog().any_form_open() {
            self.restore_modal_focus(window, cx);
        }
    }

    fn cycle_catalog_form_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.cycle_catalog_form_focus(delta);
            cx.notify();
        });
    }

    fn new_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.capture_focus(window, cx);
        let opened = self.state.update(cx, |state, cx| {
            state.open_schedule_new();
            cx.notify();
            state.schedule_editor_open()
        });
        if opened && self.modal_return_focus.is_none() {
            self.modal_return_focus = Some(owner);
        }
    }

    fn edit_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.capture_focus(window, cx);
        let opened = self.state.update(cx, |state, cx| {
            state.open_schedule_selected(cx);
            cx.notify();
            state.schedule_editor_open()
        });
        if opened && self.modal_return_focus.is_none() {
            self.modal_return_focus = Some(owner);
        }
    }

    fn delete_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.capture_focus(window, cx);
        let opened = self.state.update(cx, |state, cx| {
            state.request_schedule_delete_selected(cx);
            cx.notify();
            state.schedule_confirm().is_some()
        });
        if opened && self.modal_return_focus.is_none() {
            self.modal_return_focus = Some(owner);
        }
    }

    fn cycle_schedule_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.cycle_schedule_focus(delta);
            cx.notify();
        });
    }

    fn submit_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_sheet = self.state.read(cx).schedule_editor_open();
        self.state.update(cx, |state, cx| {
            state.submit_schedule();
            cx.notify();
        });
        if had_sheet && !self.state.read(cx).schedule_editor_open() {
            self.restore_modal_focus(window, cx);
        }
    }

    fn toggle_schedule_enabled(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.toggle_schedule_enabled();
            cx.notify();
        });
    }

    fn cycle_settings_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.settings_cycle_focus(delta);
            cx.notify();
        });
    }

    fn activate_settings(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.settings_activate(cx);
            cx.notify();
        });
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.settings_save(cx);
            cx.notify();
        });
    }

    fn test_settings(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.test_connection(cx);
            cx.notify();
        });
    }

    fn cycle_settings_section(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.settings_cycle_section(delta);
            cx.notify();
        });
    }

    fn select_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(kind) = self.palette.activate() {
            self.execute(kind, window, cx);
        }
    }

    fn execute(&mut self, kind: CommandKind, window: &mut Window, cx: &mut Context<Self>) {
        self.palette.close();
        self.shortcuts_open = false;
        if matches!(kind, CommandKind::SwitchRepo) {
            // The repository picker inherits the focus owner from before the
            // palette opened, so closing it returns there too.
            self.open_repo_picker(window, cx);
            cx.notify();
            return;
        }
        self.modal_return_focus = None;
        window.focus(&self.root_focus);
        match kind {
            CommandKind::Navigate(route) => {
                self.navigate(route, cx);
            }
            CommandKind::Reconnect => {
                self.state.update(cx, |state, cx| {
                    state.reconnect();
                    cx.notify();
                });
            }
            CommandKind::Refresh => {
                self.state.update(cx, |state, cx| {
                    state.refresh_active();
                    cx.notify();
                });
            }
            CommandKind::SwitchRepo => {}
            CommandKind::ToggleTerminal => {
                self.toggle_terminal(window, cx);
            }
            CommandKind::TerminalNewTab => {
                self.new_terminal_tab(window, cx);
            }
            CommandKind::TerminalCloseTab => {
                self.close_terminal_tab(window, cx);
            }
            CommandKind::TerminalNextTab => {
                self.select_next_terminal_tab(window, cx);
            }
            CommandKind::TerminalPrevTab => {
                self.select_prev_terminal_tab(window, cx);
            }
            CommandKind::ToggleFiles => {
                self.toggle_files_panel(window, cx);
            }
        }
        cx.notify();
    }

    fn activate_command(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(kind) = self.palette.activate_id(id) {
            self.execute(kind, window, cx);
        }
    }

    /// The active route entity, as one element for the working-list region.
    fn active_content(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.state.read(cx).active_route() {
            Route::Inbox => self.views.inbox.clone().into_any_element(),
            Route::Changes => self.views.diff.clone().into_any_element(),
            Route::Agent => self.views.agent.clone().into_any_element(),
            Route::Catalog => self.views.catalog.clone().into_any_element(),
            Route::Workflows => self.views.workflows.clone().into_any_element(),
            Route::Schedules => self.views.schedules.clone().into_any_element(),
            Route::Settings => self.views.settings.clone().into_any_element(),
        }
    }

    fn top_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (repo, connection) = {
            let state = self.state.read(cx);
            (state.repo_label(), state.connection().clone())
        };
        let files_open = self.state.read(cx).files_panel_open();

        let repo_button = components::with_focus(
            div()
                .id("switch-repo")
                .h(px(32.0))
                .px(px(theme.spacing.s2))
                .flex()
                .items_center()
                .gap(px(theme.spacing.s1))
                .rounded(px(theme.radii.r4))
                .bg(theme.colors.surface)
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.repo_button_focus)
                .child(div().min_w_0().truncate().child(repo))
                .child(div().text_color(theme.colors.muted).child("▾"))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.open_repo_picker(window, cx);
                })),
            theme,
        );

        let files_button = components::with_focus(
            div()
                .id("toggle-files")
                .h(px(32.0))
                .px(px(theme.spacing.s2))
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .bg(if files_open {
                    Hsla::from(theme.colors.accent).opacity(0.14)
                } else {
                    Hsla::from(theme.colors.surface)
                })
                .text_color(if files_open {
                    theme.colors.accent
                } else {
                    theme.colors.text
                })
                .text_size(px(theme.font.xs))
                .cursor_pointer()
                .track_focus(&self.files_button_focus)
                .child(components::keycap(theme, "⇧⌘E"))
                .child("Files")
                .on_click(cx.listener(|this, _event, window, cx| {
                    if this.state.read(cx).files_panel_open() {
                        let fallback = FocusOwner::Handle(this.files_button_focus.clone());
                        this.close_files_panel(window, cx, fallback);
                    } else {
                        window.focus(&this.files_button_focus);
                        this.open_files_panel(window, cx);
                    }
                })),
            theme,
        );

        let palette_button = components::with_focus(
            div()
                .id("open-palette")
                .h(px(32.0))
                .px(px(theme.spacing.s2))
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .bg(theme.colors.surface)
                .text_color(theme.colors.muted)
                .text_size(px(theme.font.xs))
                .cursor_pointer()
                .track_focus(&self.palette_button_focus)
                .child(components::keycap(theme, "⌘K"))
                .child("Commands")
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.open_palette(window, cx);
                })),
            theme,
        );

        let settings_button = components::with_focus(
            div()
                .id("open-settings")
                .debug_selector(|| "open-settings".to_string())
                .h(px(32.0))
                .px(px(theme.spacing.s2))
                .flex()
                .items_center()
                .gap(px(theme.spacing.s1))
                .rounded(px(theme.radii.r4))
                .bg(theme.colors.surface)
                .text_color(theme.colors.text)
                .text_size(px(theme.font.xs))
                .cursor_pointer()
                .track_focus(&self.settings_button_focus)
                .child(Route::Settings.icon())
                .child("Settings")
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.navigate(Route::Settings, cx);
                    window.focus(&this.root_focus);
                })),
            theme,
        );

        components::top_bar(theme)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s3))
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(theme.font.lg))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.colors.text)
                            .child("favetto"),
                    )
                    .child(div().w(px(1.0)).h(px(20.0)).bg(theme.colors.border))
                    .child(repo_button)
                    .child(files_button),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(components::connection_pill(theme, &connection))
                    .child(palette_button)
                    .child(settings_button),
            )
    }

    fn sidebar(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let active = self.state.read(cx).active_route();
        let needs = self.state.read(cx).needs_count();
        div()
            .flex_col()
            .w(px(SIDEBAR_WIDTH))
            .flex_shrink_0()
            .p(px(theme.spacing.s4))
            .gap(px(theme.spacing.s2))
            .border_r_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .child(
                div()
                    .px(px(theme.spacing.s2))
                    .pb(px(theme.spacing.s1))
                    .child(components::section_label(theme, "NAVIGATION")),
            )
            .children(
                Route::ALL
                    .iter()
                    .map(|route| self.nav_entry(*route, needs, theme, cx)),
            )
            .child(div().flex_1())
            .child(
                div()
                    .px(px(theme.spacing.s2))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(active.subtitle()),
            )
            .child(
                div()
                    .px(px(theme.spacing.s2))
                    .py(px(theme.spacing.s1))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child("⌘K  Commands"),
            )
    }

    fn nav_entry(
        &self,
        route: Route,
        needs: u32,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self.state.read(cx).active_route() == route;
        let badge = (route == Route::Inbox && needs > 0).then(|| {
            div()
                .flex()
                .items_center()
                .justify_center()
                .min_w(px(20.0))
                .h(px(18.0))
                .px(px(theme.spacing.s1))
                .rounded(px(theme.radii.r12))
                .border_1()
                .border_color(theme.colors.warning)
                .text_color(theme.colors.warning)
                .text_size(px(theme.font.xs))
                .child(needs.to_string())
        });

        components::with_focus(
            div()
                .id(("nav", route.index()))
                .debug_selector(move || format!("nav-{}", route.label().to_lowercase()))
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .w_full()
                .h(px(36.0))
                .px(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .cursor_pointer()
                .text_size(px(theme.font.sm))
                .text_color(if active {
                    theme.colors.text
                } else {
                    theme.colors.muted
                })
                .when(active, |entry| {
                    entry.bg(Hsla::from(theme.colors.accent).opacity(0.16))
                })
                .when(!active, |entry| {
                    entry.hover(|style| style.bg(theme.colors.bg))
                })
                .track_focus(&self.nav_focus[route.index()])
                .child(
                    div()
                        .w(px(20.0))
                        .text_center()
                        .text_color(if active {
                            theme.colors.accent
                        } else {
                            theme.colors.muted
                        })
                        .child(route.icon()),
                )
                .child(div().flex_1().child(route.label()))
                .when_some(route.jump_shortcut(), |entry, hint| {
                    entry.child(
                        div()
                            .font_family("monospace")
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(hint),
                    )
                })
                .when_some(badge, |entry, badge| entry.child(badge))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.navigate(route, cx);
                    window.focus(&this.root_focus);
                })),
            theme,
        )
    }

    fn status_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (endpoint, ping_status, ping_detail, error, connection) = {
            let state = self.state.read(cx);
            (
                state.config().endpoint.clone(),
                state.ping_status(),
                state.ping_label(),
                state.last_error().map(str::to_string),
                state.connection().clone(),
            )
        };

        let shortcuts = components::with_focus(
            div()
                .id("open-shortcuts")
                .debug_selector(|| "status-shortcuts".to_string())
                .flex()
                .items_center()
                .gap(px(theme.spacing.s1))
                .h(px(theme.controls.min))
                .px(px(theme.spacing.s1))
                .rounded(px(theme.radii.r4))
                .text_color(theme.colors.muted)
                .cursor_pointer()
                .track_focus(&self.shortcuts_button_focus)
                .child(components::keycap(theme, "?"))
                .child("Shortcuts")
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.toggle_shortcuts(window, cx);
                })),
            theme,
        );

        let reconnect_state = self.state.clone();
        let reconnect = components::with_focus(
            div()
                .id("status-reconnect")
                .debug_selector(|| "status-reconnect".to_string())
                .flex()
                .items_center()
                .justify_center()
                .h(px(theme.controls.min))
                .px(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.reconnect_button_focus)
                .child("Reconnect")
                .on_click(cx.listener(move |_this, _event, _window, cx| {
                    reconnect_state.update(cx, |state, cx| {
                        state.reconnect();
                        cx.notify();
                    });
                })),
            theme,
        );

        let terminal_open = self.terminal.read(cx).is_open();
        let terminal_color = if terminal_open {
            theme.colors.accent
        } else {
            theme.colors.muted
        };
        let terminal_toggle = components::with_focus(
            div()
                .id("status-toggle-terminal")
                .debug_selector(|| "status-toggle-terminal".to_string())
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .w(px(theme.controls.min))
                .h(px(theme.controls.min))
                .rounded(px(theme.radii.r4))
                .bg(if terminal_open {
                    Hsla::from(theme.colors.accent).opacity(0.14)
                } else {
                    Hsla::transparent_black()
                })
                .text_color(terminal_color)
                .cursor_pointer()
                .track_focus(&self.terminal_button_focus)
                .tooltip(components::tooltip(theme, "Toggle terminal"))
                .child(
                    gpui::svg()
                        .path(crate::terminal::TERMINAL_ICON_PATH)
                        .size(px(16.0))
                        .flex_shrink_0()
                        .text_color(terminal_color),
                )
                .when(terminal_open, |toggle| {
                    toggle.child(
                        div()
                            .debug_selector(|| "status-terminal-open-indicator".to_string())
                            .absolute()
                            .bottom(px(2.0))
                            .left(px(theme.spacing.s2))
                            .right(px(theme.spacing.s2))
                            .h(px(2.0))
                            .rounded_full()
                            .bg(theme.colors.accent),
                    )
                })
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.toggle_terminal(window, cx);
                })),
            theme,
        );

        let separator = div()
            .debug_selector(|| "status-separator".to_string())
            .w(px(1.0))
            .h(px(16.0))
            .flex_shrink_0()
            .bg(components::structural_rule_color(theme));

        let connected = connection.is_connected();
        let status_color = match connection {
            crate::state::ConnectionState::Unauthorized { .. }
            | crate::state::ConnectionState::Disconnected { .. } => theme.colors.danger,
            _ => theme.colors.warning,
        };
        let status_label = connection.label();

        let left = if connected {
            let ping_color = components::ping_status_color(theme, ping_status);
            div()
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .min_w_0()
                .child(
                    div()
                        .font_family("monospace")
                        .truncate()
                        .debug_selector(|| "status-endpoint".to_string())
                        .child(endpoint),
                )
                .child(
                    div()
                        .id("status-ping-dot")
                        .debug_selector(|| "status-ping-dot".to_string())
                        .w(px(8.0))
                        .h(px(8.0))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(ping_color)
                        .tooltip(components::tooltip(theme, ping_detail)),
                )
                .when_some(error, |left, error| {
                    left.child(div().text_color(theme.colors.danger).child(error))
                })
        } else {
            // The ping/endpoint are noise while disconnected; the state label
            // already names the fix (including the token path).
            div()
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_color(status_color)
                        .child(status_label),
                )
                .child("·")
                .child(
                    div()
                        .font_family("monospace")
                        .truncate()
                        .debug_selector(|| "status-endpoint".to_string())
                        .child(endpoint),
                )
        };

        components::status_bar(theme)
            .debug_selector(|| "status-bar".to_string())
            .child(left)
            .child(
                div()
                    .debug_selector(|| "status-actions".to_string())
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(shortcuts)
                    .child(reconnect)
                    .child(separator)
                    .child(terminal_toggle),
            )
    }

    /// Which buffer owns the keyboard/caret. Modals and the palette come first,
    /// matching the old typed-character routing.
    fn active_text_target(&self, cx: &gpui::App) -> Option<TextTarget> {
        if self.shortcuts_open {
            return None;
        }
        if self.palette.is_open() {
            return Some(TextTarget::Palette);
        }
        self.state.read(cx).active_text_target()
    }

    fn text_is_multiline(&self, target: TextTarget, cx: &gpui::App) -> bool {
        match target {
            TextTarget::Palette => false,
            _ => self.state.read(cx).text_target_is_multiline(target),
        }
    }

    fn edit_active_text(&mut self, command: TextCommand, cx: &mut Context<Self>) {
        let Some(target) = self.active_text_target(cx) else {
            return;
        };
        let multiline = self.text_is_multiline(target, cx);
        if target == TextTarget::Palette {
            if apply_text_command(self.palette.input_mut(), command, multiline) {
                self.palette.after_edit();
                cx.notify();
            }
        } else {
            self.state.update(cx, |state, cx| {
                let changed = state
                    .text_input_mut(target)
                    .is_some_and(|input| apply_text_command(input, command, multiline));
                if changed {
                    state.after_text_edit(target);
                    cx.notify();
                }
            });
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn copy_active_text(&mut self, cut: bool, cx: &mut Context<Self>) {
        if !cut {
            // A read-only selection wins when the last click was on output; a
            // focused field clears it, so the field path below stays intact.
            let copied = self.state.update(cx, |state, cx| {
                let copied = state.copy_selection(cx);
                if copied {
                    cx.notify();
                }
                copied
            });
            if copied {
                cx.stop_propagation();
                return;
            }
        }
        let Some(target) = self.active_text_target(cx) else {
            return;
        };
        let selected = if target == TextTarget::Palette {
            let input = self.palette.input();
            input
                .has_selection()
                .then(|| input.selection_text().to_string())
        } else {
            self.state.read(cx).text_input(target).and_then(|input| {
                input
                    .has_selection()
                    .then(|| input.selection_text().to_string())
            })
        };
        let Some(selected) = selected else {
            return;
        };
        self.state.update(cx, |state, cx| {
            state.copy_to_clipboard(selected, cx);
            cx.notify();
        });
        if cut {
            if target == TextTarget::Palette {
                self.palette.input_mut().delete_selection();
                self.palette.after_edit();
            } else {
                self.state.update(cx, |state, cx| {
                    if let Some(input) = state.text_input_mut(target) {
                        input.delete_selection();
                    }
                    state.after_text_edit(target);
                    cx.notify();
                });
            }
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn select_all_active(&mut self, cx: &mut Context<Self>) {
        let selected = self.state.update(cx, |state, cx| {
            let selected = state.select_all_read_only();
            if selected {
                cx.notify();
            }
            selected
        });
        if !selected {
            self.edit_active_text(TextCommand::SelectAll, cx);
        }
    }

    fn paste_active_text(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.active_text_target(cx) else {
            return;
        };
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let multiline = self.text_is_multiline(target, cx);
        let text = if multiline {
            text
        } else {
            text.replace(['\n', '\r'], " ")
        };
        if text.is_empty() {
            return;
        }
        if target == TextTarget::Palette {
            self.palette.input_mut().insert(&text);
            self.palette.after_edit();
        } else {
            self.state.update(cx, |state, cx| {
                if let Some(input) = state.text_input_mut(target) {
                    input.insert(&text);
                }
                state.after_text_edit(target);
                cx.notify();
            });
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn insert_active_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let mut target = self.active_text_target(cx);
        if target.is_none() {
            // The one-shot picker keeps the agent chip focused until the user
            // types; typing has always edited the cwd and moved focus there.
            self.state.update(cx, |state, cx| {
                if state
                    .catalog()
                    .oneshot()
                    .is_some_and(|form| form.focused == OneShotFocus::Agent)
                {
                    state.focus_oneshot(OneShotFocus::Cwd);
                    target = Some(TextTarget::CatalogOneShotCwd);
                    cx.notify();
                }
            });
        }
        let Some(target) = target else {
            return;
        };
        let multiline = self.text_is_multiline(target, cx);
        let text: String = if multiline {
            text.chars()
                .filter(|character| !character.is_control() || *character == '\n')
                .collect()
        } else {
            text.chars()
                .filter(|character| !character.is_control())
                .collect()
        };
        if text.is_empty() {
            return;
        }
        if target == TextTarget::Palette {
            self.palette.input_mut().insert(&text);
            self.palette.after_edit();
        } else {
            self.state.update(cx, |state, cx| {
                if let Some(input) = state.text_input_mut(target) {
                    input.insert(&text);
                }
                state.after_text_edit(target);
                cx.notify();
            });
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn palette_overlay(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
        entity: Entity<Self>,
    ) -> Div {
        let focused = self.palette_focus.is_focused(window);
        let selected = self.palette.selected();
        let results = self.palette.filtered();

        let input = div()
            .id("palette-input")
            .flex()
            .items_center()
            .gap(px(theme.spacing.s2))
            .flex_1()
            .h(px(36.0))
            .px(px(theme.spacing.s3))
            .rounded(px(theme.radii.r8))
            .border_1()
            .border_color(if focused {
                theme.colors.accent
            } else {
                theme.colors.border
            })
            .bg(theme.colors.bg)
            .track_focus(&self.palette_focus)
            .cursor_text()
            .on_click(cx.listener(|this, _event, window, _cx| {
                window.focus(&this.palette_focus);
            }))
            .child(
                div()
                    .text_color(theme.colors.accent)
                    .text_size(px(theme.font.base))
                    .child("⌕"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme.font.base))
                    .child(
                        TextElement::new(
                            entity,
                            TextTarget::Palette,
                            self.palette_focus.clone(),
                            theme,
                        )
                        .placeholder("Type a command…"),
                    ),
            )
            .child(components::keycap(theme, "esc"));

        let rows: Vec<AnyElement> = if results.is_empty() {
            vec![div()
                .flex()
                .flex_col()
                .gap(px(theme.spacing.s1))
                .px(px(theme.spacing.s3))
                .py(px(theme.spacing.s4))
                .child(
                    div()
                        .text_size(px(theme.font.sm))
                        .text_color(theme.colors.text)
                        .child("No matching commands"),
                )
                .child(
                    div()
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.muted)
                        .child("Try inbox, settings, reconnect or refresh."),
                )
                .into_any_element()]
        } else {
            results
                .iter()
                .enumerate()
                .map(|(index, command)| {
                    let is_selected = index == selected;
                    let is_recent = self.palette.is_recent(command.id);
                    let id = command.id;
                    div()
                        .id(("palette-row", index))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(theme.spacing.s3))
                        .h(px(38.0))
                        .px(px(theme.spacing.s2))
                        .rounded(px(theme.radii.r4))
                        .border_2()
                        .border_color(if is_selected {
                            theme.colors.accent
                        } else {
                            theme.colors.surface
                        })
                        .when(is_selected, |row| {
                            row.bg(Hsla::from(theme.colors.accent).opacity(0.12))
                        })
                        .when(!is_selected, |row| {
                            row.hover(|style| style.bg(theme.colors.bg))
                        })
                        .cursor_pointer()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(theme.spacing.s2))
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(theme.font.sm))
                                        .text_color(theme.colors.text)
                                        .child(command.label),
                                )
                                .when(is_recent, |label| {
                                    label.child(
                                        div()
                                            .text_size(px(theme.font.xs))
                                            .text_color(theme.colors.muted)
                                            .child("recent"),
                                    )
                                }),
                        )
                        .child(
                            command
                                .shortcut
                                .map(|keys| components::keycap(theme, keys))
                                .unwrap_or_else(|| div()),
                        )
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.activate_command(id, window, cx);
                        }))
                        .into_any_element()
                })
                .collect()
        };

        let panel = div()
            .w(px(560.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(theme.radii.r12))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .shadow_lg()
            .child(components::overlay_search_header(theme).child(input))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .p(px(theme.spacing.s2))
                    .children(rows),
            )
            .child(
                components::overlay_footer(theme)
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child("↑↓")
                    .child("move")
                    .child("↵")
                    .child("open")
                    .child("esc")
                    .child("close"),
            );

        div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(96.0))
            .bg(Hsla::from(theme.colors.bg).opacity(0.86))
            .key_context("Palette")
            .child(panel)
    }

    fn shortcuts_overlay(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let viewport = window.viewport_size();
        let layout = shortcut_sheet_layout(f32::from(viewport.width), f32::from(viewport.height));

        let close = components::with_focus(
            div()
                .id("shortcuts-close")
                .px(px(theme.spacing.s2))
                .py(px(2.0))
                .rounded(px(theme.radii.r4))
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.shortcuts_close_focus)
                .child("Close")
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.shortcuts_open = false;
                    this.restore_shell_focus(window, cx);
                })),
            theme,
        );

        let commands = [
            ("Command palette", "⌘K"),
            ("Command palette (in terminal)", "⌘⇧P"),
            ("Quick-launch a task", "⌘P"),
            ("Toggle terminal", "Ctrl+` / Ctrl+²"),
            ("Toggle Files panel", "⇧⌘E"),
        ];
        let navigation: [(&'static str, &'static str); 7] =
            Route::ALL.map(|route| (route.label(), route.shortcut()));
        let anywhere = [
            ("Shortcut sheet", "?"),
            ("Close overlay / back", "Esc"),
            ("Move palette selection", "↑ ↓"),
            ("Run palette command", "↵"),
            ("Move focus", "Tab"),
        ];
        let terminal = [
            ("Toggle the panel", "Ctrl+` / Ctrl+²"),
            ("New tab in the active repo", "Ctrl+~ / Ctrl+³"),
            ("Next / previous tab", "Ctrl+PgDn PgUp"),
            ("Close the tab", "Ctrl+⇧W"),
            ("Copy / paste", "Ctrl+⇧C V"),
            ("Send interrupt", "Ctrl+C"),
        ];
        let tasks = [
            ("Move the list", "↑ ↓"),
            ("First / last", "Home End"),
            ("Page up / down", "PgUp PgDn"),
            ("Open the run", "↵"),
            ("Search task names", "/"),
            ("Isolate Needs you", "click"),
            ("Cancel a run", "c"),
            ("Retry a finished run", "r"),
            ("Refresh data", "F5"),
            ("Dismiss the spawn failure", "d"),
            ("Previous / next filter", "[ ]"),
            ("Confirm a dialog", "↵"),
        ];
        let catalog = [
            ("Move the definition", "↑ ↓"),
            ("Open the launch sheet", "↵"),
            ("Search definitions", "/"),
            ("Collapse the folder", "h"),
            ("Test connection", "⌘T"),
            ("Save settings", "⌘↵"),
        ];
        let changes = [
            ("Previous / next file", "[ ]"),
            ("Scroll the diff", "↑ ↓"),
            ("Page up / down", "PgUp PgDn"),
            ("Refresh targets and diff", "r"),
            ("Copy the selected patch", "c"),
            ("Filter files", "f"),
            ("Choose the highlighted target", "↵"),
        ];
        let workflows = [
            ("Move the instance", "↑ ↓"),
            ("Previous / next root", "[ ]"),
            ("Open the run", "↵"),
            ("Cancel the root", "c"),
            ("Retry a failed instance", "r"),
        ];
        let schedules = [
            ("New schedule", "n"),
            ("Edit the row", "↵"),
            ("Delete the row", "d"),
            ("Next / previous field", "tab"),
            ("Toggle enabled", "⌘E"),
            ("Save schedule", "⌘↵"),
        ];
        let agent = [
            ("New session", "n"),
            ("Switch live / history session", "s"),
            ("Search session titles", "/"),
            ("Interrupt the turn", "i"),
            ("Close the session", "x"),
            ("Send the prompt", "↵"),
            ("Complete / accept a picker row", "tab ↵"),
            ("Mention a file", "@"),
            ("Browse skills", "/skills"),
        ];
        let detail = [
            ("Send the prompt", "↵"),
            ("Complete / accept a picker row", "tab ↵"),
            ("Select a command, file or skill", "↑ ↓"),
            ("Mention a file / browse skills", "@ · /skills"),
            ("Close the picker", "esc"),
            ("Leave the composer", "esc"),
        ];
        let text_fields = [
            ("Move by character", "← →"),
            ("Move by word", "⌥← ⌥→"),
            ("Line start / end", "Home End"),
            ("Extend the selection", "⇧← ⇧→"),
            ("Delete a word", "⌥⌫"),
            ("Copy / cut / paste", "⌘C ⌘X ⌘V"),
            ("Select all", "⌘A"),
            ("Newline (multiline)", "⇧↵"),
        ];
        let files_keys = [
            ("Toggle the Files panel", "⇧⌘E"),
            ("Move the row", "↑ ↓"),
            ("First / last row", "Home End"),
            ("Page up / down", "PgUp PgDn"),
            ("Expand / collapse", "→ ←"),
            ("Expand / collapse all", "⌘→ ⌘←"),
            ("Toggle / copy the path", "↵"),
            ("Copy the path", "c"),
            ("Focus the filter", "/"),
            ("Refresh", "r"),
            ("Dismiss the drawer", "Esc"),
        ];

        let body = div()
            .id("shortcut-sheet-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s3))
            .p(px(theme.spacing.s4))
            .child(shortcut_group(
                theme,
                layout.columns,
                shortcut_section(theme, "COMMANDS", &commands),
                shortcut_section(theme, "NAVIGATION", &navigation),
            ))
            .child(shortcut_group(
                theme,
                layout.columns,
                shortcut_section(theme, "INBOX", &tasks),
                shortcut_section(theme, "CATALOG", &catalog),
            ))
            .child(shortcut_group(
                theme,
                layout.columns,
                shortcut_section(theme, "CHANGES", &changes),
                shortcut_section(theme, "WORKFLOWS", &workflows),
            ))
            .child(shortcut_group(
                theme,
                layout.columns,
                shortcut_section(theme, "SCHEDULES", &schedules),
                shortcut_section(theme, "AGENT", &agent),
            ))
            .child(shortcut_group(
                theme,
                layout.columns,
                shortcut_section(theme, "TERMINAL", &terminal),
                shortcut_section(theme, "DETAIL", &detail),
            ))
            .child(shortcut_section(theme, "ANYWHERE", &anywhere))
            .child(shortcut_group(
                theme,
                layout.columns,
                shortcut_section(theme, "FILES", &files_keys),
                shortcut_section(theme, "TEXT FIELDS", &text_fields),
            ));

        let panel = div()
            .w(px(layout.width))
            .max_h(px(layout.max_height))
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(theme.radii.r12))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .shadow_lg()
            .child(
                components::header_band(theme)
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(theme.font.lg))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.colors.text)
                            .child("Keyboard shortcuts"),
                    )
                    .child(close),
            )
            .child(body);

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(theme.colors.bg).opacity(0.86))
            .key_context("Shortcuts")
            .child(panel)
    }
    /// The cancel/retry confirmation. It names the task and spells out the
    /// consequence; the destructive action is the only danger-colored control
    /// on the surface (docs §2, Von Restorff).
    fn confirm_overlay(&self, theme: &Theme, confirm: &TaskConfirm, cx: &mut Context<Self>) -> Div {
        let (primary_bg, primary_fg) = if confirm.danger() {
            (
                Hsla::from(theme.colors.danger).opacity(0.16),
                theme.colors.danger,
            )
        } else {
            (
                Hsla::from(theme.colors.accent).opacity(0.16),
                theme.colors.accent,
            )
        };

        let back = components::with_focus(
            div()
                .id("task-confirm-back")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .h(px(36.0))
                .px(px(theme.spacing.s3))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.confirm_back_focus)
                .child("Back")
                .child(components::keycap(theme, "esc"))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.dismiss_task_confirm(window, cx);
                })),
            theme,
        );

        let accept = components::with_focus(
            div()
                .id("task-confirm-accept")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .h(px(40.0))
                .px(px(theme.spacing.s4))
                .rounded(px(theme.radii.r8))
                .bg(primary_bg)
                .text_size(px(theme.font.sm))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(primary_fg)
                .cursor_pointer()
                .track_focus(&self.confirm_accept_focus)
                .child(confirm.confirm_label())
                .child(components::keycap(theme, "↵"))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.accept_task_confirm(window, cx);
                })),
            theme,
        );

        let panel = div()
            .w(px(440.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(theme.radii.r12))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .shadow_lg()
            .child(
                components::header_band(theme)
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(theme.font.lg))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.colors.text)
                            .child(confirm.title()),
                    )
                    .child(components::keycap(theme, "esc")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme.spacing.s3))
                    .p(px(theme.spacing.s4))
                    .child(
                        div()
                            .text_size(px(theme.font.sm))
                            .text_color(theme.colors.text)
                            .child(confirm.body()),
                    )
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(
                                "The row updates immediately; if the daemon rejects the call it is rolled back.",
                            ),
                    ),
            )
            .child(
                components::overlay_footer(theme)
                    .justify_end()
                    .gap(px(theme.spacing.s2))
                    .child(backend_hint(theme))
                    .child(back)
                    .child(accept),
            );

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(theme.colors.bg).opacity(0.86))
            .key_context("Confirm")
            .child(panel)
    }

    /// The root-cancel confirmation. It names the root and the exact number of
    /// non-terminal instances the RPC will transition (docs §2, Von Restorff:
    /// it is the only danger control on the surface).
    fn workflow_confirm_overlay(
        &self,
        theme: &Theme,
        confirm: &WorkflowCancelConfirm,
        cx: &mut Context<Self>,
    ) -> Div {
        let back = components::with_focus(
            div()
                .id("workflow-confirm-back")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .h(px(36.0))
                .px(px(theme.spacing.s3))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.confirm_back_focus)
                .child("Back")
                .child(components::keycap(theme, "esc"))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.dismiss_task_confirm(window, cx);
                })),
            theme,
        );

        let danger = confirm.danger();
        let accept_color = if danger {
            theme.colors.danger
        } else {
            theme.colors.accent
        };
        let accept = components::with_focus(
            div()
                .id("workflow-confirm-accept")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .h(px(40.0))
                .px(px(theme.spacing.s4))
                .rounded(px(theme.radii.r8))
                .bg(Hsla::from(accept_color).opacity(0.16))
                .text_size(px(theme.font.sm))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(accept_color)
                .cursor_pointer()
                .track_focus(&self.confirm_accept_focus)
                .child(confirm.confirm_label())
                .child(components::keycap(theme, "↵"))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.accept_task_confirm(window, cx);
                })),
            theme,
        );

        let panel = div()
            .w(px(460.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(theme.radii.r12))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .shadow_lg()
            .child(
                components::header_band(theme)
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(theme.font.lg))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.colors.text)
                            .child(confirm.title()),
                    )
                    .child(components::keycap(theme, "esc")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme.spacing.s3))
                    .p(px(theme.spacing.s4))
                    .child(
                        div()
                            .text_size(px(theme.font.sm))
                            .text_color(theme.colors.text)
                            .child(confirm.body()),
                    )
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(
                                "Every non-terminal row updates immediately; if the daemon rejects the call it is rolled back.",
                            ),
                    ),
            )
            .child(
                components::overlay_footer(theme)
                    .justify_end()
                    .gap(px(theme.spacing.s2))
                    .child(backend_hint(theme))
                    .child(back)
                    .child(accept),
            );

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(theme.colors.bg).opacity(0.86))
            .key_context("Confirm")
            .child(panel)
    }

    /// The schedule-delete confirmation: names the task and cadence and keeps
    /// the daemon's rejection attached to the dialog.
    fn schedule_confirm_overlay(
        &self,
        theme: &Theme,
        confirm: &crate::schedules::ScheduleDeleteConfirm,
        cx: &mut Context<Self>,
    ) -> Div {
        let back = components::with_focus(
            div()
                .id("schedule-confirm-back")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .h(px(36.0))
                .px(px(theme.spacing.s3))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.confirm_back_focus)
                .child("Back")
                .child(components::keycap(theme, "esc"))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.dismiss_task_confirm(window, cx);
                })),
            theme,
        );

        let accept_color = if confirm.danger() {
            theme.colors.danger
        } else {
            theme.colors.accent
        };
        let accept = components::with_focus(
            div()
                .id("schedule-confirm-accept")
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .h(px(40.0))
                .px(px(theme.spacing.s4))
                .rounded(px(theme.radii.r8))
                .bg(Hsla::from(accept_color).opacity(0.16))
                .text_size(px(theme.font.sm))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(accept_color)
                .cursor_pointer()
                .track_focus(&self.confirm_accept_focus)
                .child(confirm.confirm_label())
                .child(components::keycap(theme, "↵"))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.accept_task_confirm(window, cx);
                })),
            theme,
        );

        let error = confirm.error.clone().map(|message| {
            let copy_text = message.clone();
            let copy = components::copy_button(
                theme,
                "schedule-confirm-error-copy",
                "Copy error",
                &self.confirm_copy_focus,
            )
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.copy_text(copy_text.clone(), cx);
                    cx.notify();
                });
            }));
            div()
                .flex()
                .items_center()
                .gap(px(theme.spacing.s2))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(theme.font.xs))
                        .text_color(theme.colors.danger)
                        .child(message),
                )
                .child(copy)
        });

        let panel = div()
            .w(px(460.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(theme.radii.r12))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .shadow_lg()
            .child(
                components::header_band(theme)
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(theme.font.lg))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.colors.text)
                            .child(confirm.title()),
                    )
                    .child(components::keycap(theme, "esc")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme.spacing.s3))
                    .p(px(theme.spacing.s4))
                    .child(
                        div()
                            .text_size(px(theme.font.sm))
                            .text_color(theme.colors.text)
                            .child(confirm.body()),
                    )
                    .when_some(error, |body, error| body.child(error)),
            )
            .child(
                components::overlay_footer(theme)
                    .justify_end()
                    .gap(px(theme.spacing.s2))
                    .child(backend_hint(theme))
                    .child(back)
                    .child(accept),
            );

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(theme.colors.bg).opacity(0.86))
            .key_context("Confirm")
            .child(panel)
    }

    /// The Ctrl+P quick-launch overlay: a scoped task list with the shared fuzzy
    /// search. Confirming opens the Catalog launch sheet for the highlighted
    /// definition, so there is one `LaunchForm` and one submit path.
    fn quick_task_overlay(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (rows, selected, status, query_empty) = {
            let state = self.state.read(cx);
            (
                state.quick_task_rows(),
                state.quick_tasks().selected(),
                state.catalog().status().clone(),
                state.quick_tasks().query().trim().is_empty(),
            )
        };
        let focused = self.quick_task_focus.is_focused(window);

        let input = div()
            .id("quick-task-input")
            .flex()
            .items_center()
            .gap(px(theme.spacing.s2))
            .flex_1()
            .h(px(36.0))
            .px(px(theme.spacing.s3))
            .rounded(px(theme.radii.r8))
            .border_1()
            .border_color(if focused {
                theme.colors.accent
            } else {
                theme.colors.border
            })
            .bg(theme.colors.bg)
            .track_focus(&self.quick_task_focus)
            .cursor_text()
            .on_click(cx.listener(|this, _event, window, _cx| {
                window.focus(&this.quick_task_focus);
            }))
            .child(
                div()
                    .text_color(theme.colors.accent)
                    .text_size(px(theme.font.base))
                    .child("⌕"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme.font.base))
                    .child(
                        TextElement::new(
                            self.state.clone(),
                            TextTarget::QuickTaskPicker,
                            self.quick_task_focus.clone(),
                            theme,
                        )
                        .placeholder("Search tasks in this repo and global…"),
                    ),
            )
            .child(components::keycap(theme, "esc"));

        let mut list = div().flex().flex_col().gap(px(2.0)).p(px(theme.spacing.s2));

        if let CatalogStatus::Failed { message } = &status {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme.spacing.s2))
                    .mx(px(theme.spacing.s1))
                    .mb(px(theme.spacing.s1))
                    .px(px(theme.spacing.s2))
                    .py(px(theme.spacing.s1))
                    .rounded(px(theme.radii.r4))
                    .bg(Hsla::from(theme.colors.danger).opacity(0.12))
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.danger)
                    .child(message.clone())
                    .child(
                        div()
                            .id("quick-task-retry")
                            .px(px(theme.spacing.s2))
                            .py(px(2.0))
                            .rounded(px(theme.radii.r4))
                            .border_1()
                            .border_color(Hsla::from(theme.colors.danger).opacity(0.5))
                            .cursor_pointer()
                            .text_color(theme.colors.danger)
                            .child("Retry")
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.update(cx, |state, cx| {
                                    state.refresh_catalog();
                                    cx.notify();
                                });
                            })),
                    ),
            );
        }

        if rows.is_empty() {
            let (title, detail) = if !query_empty {
                (
                    "No matching tasks".to_string(),
                    "Try a shorter name or a different term.".to_string(),
                )
            } else {
                match &status {
                    CatalogStatus::Loading => (
                        "Loading catalog…".to_string(),
                        "Tasks appear as soon as the daemon answers.".to_string(),
                    ),
                    CatalogStatus::Failed { .. } => (
                        "The catalog failed to load".to_string(),
                        "Retry above, or reopen the picker with Ctrl+P.".to_string(),
                    ),
                    CatalogStatus::Loaded => (
                        "No tasks in this repo".to_string(),
                        "This repo and the global catalog have no definitions.".to_string(),
                    ),
                }
            };
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme.spacing.s1))
                    .px(px(theme.spacing.s3))
                    .py(px(theme.spacing.s4))
                    .child(
                        div()
                            .text_size(px(theme.font.sm))
                            .text_color(theme.colors.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(detail),
                    ),
            );
        } else {
            let row_elements: Vec<AnyElement> = rows
                .into_iter()
                .enumerate()
                .map(|(index, row)| {
                    let is_selected = index == selected;
                    let glyph = crate::catalog::entry_glyph(&row.kind);
                    let hint = row.hint;
                    div()
                        .id(("quick-task-row", index))
                        .flex()
                        .items_center()
                        .gap(px(theme.spacing.s2))
                        .h(px(38.0))
                        .px(px(theme.spacing.s2))
                        .rounded(px(theme.radii.r4))
                        .border_2()
                        .border_color(if is_selected {
                            theme.colors.accent
                        } else {
                            theme.colors.surface
                        })
                        .when(is_selected, |row| {
                            row.bg(Hsla::from(theme.colors.accent).opacity(0.12))
                        })
                        .when(!is_selected, |row| {
                            row.hover(|style| style.bg(theme.colors.bg))
                        })
                        .cursor_pointer()
                        .child(
                            div()
                                .text_color(theme.colors.accent)
                                .text_size(px(theme.font.xs))
                                .child(glyph),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme.font.sm))
                                .text_color(theme.colors.text)
                                .child(row.label),
                        )
                        .when_some(hint, |row, hint| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(theme.font.xs))
                                    .text_color(theme.colors.muted)
                                    .child(hint),
                            )
                        })
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.accept_quick_task(Some(index), window, cx);
                        }))
                        .into_any_element()
                })
                .collect();
            list = list.children(row_elements);
        }

        let panel = div()
            .w(px(560.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(theme.radii.r12))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .shadow_lg()
            .child(components::overlay_search_header(theme).child(input))
            .child(list)
            .child(
                components::overlay_footer(theme)
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child("↑↓")
                    .child("move")
                    .child("↵")
                    .child("launch")
                    .child("esc")
                    .child("close"),
            );

        div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(96.0))
            .bg(Hsla::from(theme.colors.bg).opacity(0.86))
            .key_context("QuickTaskPicker")
            .child(panel)
    }

    /// The searchable repository switcher, modelled on the TUI Ctrl+P picker.
    /// The global row is always first; unavailable
    /// checkouts stay visible but inert and marked `(missing)`.
    fn repo_overlay(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
        entity: Entity<Self>,
    ) -> Div {
        let (entries, selected, error, submitting) = {
            let state = self.state.read(cx);
            let picker = state.repo_picker();
            (
                state.repo_picker_entries(),
                picker.selected(),
                picker.error().map(str::to_string),
                picker.is_submitting(),
            )
        };
        let focused = self.repo_picker_focus.is_focused(window);
        let no_matches =
            !self.state.read(cx).repo_picker().filter().trim().is_empty() && entries.len() == 1;

        let input = div()
            .id("repo-picker-input")
            .flex()
            .items_center()
            .gap(px(theme.spacing.s2))
            .flex_1()
            .h(px(36.0))
            .px(px(theme.spacing.s3))
            .rounded(px(theme.radii.r8))
            .border_1()
            .border_color(if focused {
                theme.colors.accent
            } else {
                theme.colors.border
            })
            .bg(theme.colors.bg)
            .track_focus(&self.repo_picker_focus)
            .cursor_text()
            .on_click(cx.listener(|this, _event, window, _cx| {
                window.focus(&this.repo_picker_focus);
            }))
            .child(
                div()
                    .text_color(theme.colors.accent)
                    .text_size(px(theme.font.base))
                    .child("⌕"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme.font.base))
                    .child(
                        TextElement::new(
                            entity,
                            TextTarget::RepoPicker,
                            self.repo_picker_focus.clone(),
                            theme,
                        )
                        .placeholder("Search repositories by name or path…"),
                    ),
            )
            .child(components::keycap(theme, "esc"));

        let rows: Vec<AnyElement> = entries
            .into_iter()
            .enumerate()
            .map(|(index, option)| {
                let is_selected = index == selected;
                let RepoOption {
                    name,
                    label,
                    selectable,
                    active,
                } = option;
                let mut row = div()
                    .id(("repo-picker-row", index))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme.spacing.s3))
                    .h(px(38.0))
                    .px(px(theme.spacing.s2))
                    .rounded(px(theme.radii.r4))
                    .border_2()
                    .border_color(if is_selected {
                        theme.colors.accent
                    } else {
                        theme.colors.surface
                    })
                    .when(is_selected, |row| {
                        row.bg(Hsla::from(theme.colors.accent).opacity(0.12))
                    })
                    .text_size(px(theme.font.sm))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(if selectable {
                                theme.colors.text
                            } else {
                                theme.colors.muted
                            })
                            .child(label),
                    )
                    .when(active, |row| {
                        row.child(
                            div()
                                .text_size(px(theme.font.xs))
                                .text_color(theme.colors.accent)
                                .child("active"),
                        )
                    });
                if !selectable {
                    row = row.opacity(0.6);
                } else if !submitting {
                    row = row
                        .cursor_pointer()
                        .when(!is_selected, |row| {
                            row.hover(|style| style.bg(theme.colors.bg))
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.state.update(cx, |state, cx| {
                                state.select_repo_picker_row(index);
                                state.activate_repo(name.clone());
                                cx.notify();
                            });
                        }));
                }
                row.into_any_element()
            })
            .collect();

        let empty = no_matches.then(|| {
            div()
                .px(px(theme.spacing.s3))
                .py(px(theme.spacing.s2))
                .text_size(px(theme.font.sm))
                .text_color(theme.colors.muted)
                .child("No repositories match.")
        });

        let error = error.map(|message| {
            div()
                .px(px(theme.spacing.s3))
                .py(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .bg(Hsla::from(theme.colors.danger).opacity(0.12))
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.danger)
                .child(message)
        });

        let footer_hint = if submitting {
            "Switching…".to_string()
        } else {
            "↑↓ move · ↵ switch · esc close".to_string()
        };

        let panel = div()
            .w(px(520.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(theme.radii.r12))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .shadow_lg()
            .child(components::overlay_search_header(theme).child(input))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .p(px(theme.spacing.s2))
                    .when_some(empty, |list, empty| list.child(empty))
                    .children(rows),
            )
            .when_some(error, |panel, error| {
                panel.child(
                    div()
                        .px(px(theme.spacing.s2))
                        .pb(px(theme.spacing.s2))
                        .child(error),
                )
            })
            .child(
                components::overlay_footer(theme)
                    .justify_between()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(footer_hint)
                    .child("global clears the active repo"),
            );

        div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(96.0))
            .bg(Hsla::from(theme.colors.bg).opacity(0.86))
            .key_context("RepoPicker")
            .child(panel)
    }

    /// The self-dismissing toast above the status bar.
    fn toast_overlay(&self, theme: &Theme, toast: &Toast, cx: &mut Context<Self>) -> AnyElement {
        let (icon, color) = match toast.kind {
            ToastKind::Info => ("ℹ", theme.colors.accent),
            ToastKind::Success => ("✓", theme.colors.success),
            ToastKind::Error => ("⚠", theme.colors.danger),
        };
        let dismiss = components::with_focus(
            div()
                .id("toast-dismiss")
                .flex()
                .items_center()
                .justify_center()
                .gap(px(theme.spacing.s1))
                .px(px(theme.spacing.s2))
                .h(px(theme.controls.min))
                .rounded(px(theme.radii.r4))
                .text_color(theme.colors.muted)
                .cursor_pointer()
                .track_focus(&self.toast_dismiss_focus)
                .hover(|style| style.bg(theme.colors.bg))
                .child("Dismiss")
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.dismiss_toast();
                        cx.notify();
                    });
                })),
            theme,
        );

        let copy = (toast.kind == ToastKind::Error).then(|| {
            let message = toast.message.clone();
            components::copy_button(theme, "toast-copy", "Copy error", &self.toast_copy_focus)
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.state.update(cx, |state, cx| {
                        state.copy_text(message.clone(), cx);
                        cx.notify();
                    });
                }))
        });
        let panel = div()
            .absolute()
            .bottom(px(STATUS_BAR_HEIGHT + theme.spacing.s3))
            .right(px(theme.spacing.s4))
            .w(px(380.0))
            .flex()
            .items_start()
            .gap(px(theme.spacing.s2))
            .p(px(theme.spacing.s3))
            .rounded(px(theme.radii.r8))
            .border_1()
            .border_color(Hsla::from(color).opacity(0.5))
            .bg(theme.colors.surface)
            .shadow_lg()
            .child(
                div()
                    .text_size(px(theme.font.sm))
                    .text_color(color)
                    .child(icon),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.text)
                    .child(toast.message.clone()),
            )
            .when_some(copy, |panel, copy| panel.child(copy))
            .child(dismiss);

        // The toast is the one decorative entrance in the client. Reduced motion
        // removes the fade but keeps the same final state; the icon and message
        // are already present, so nothing is conveyed by the motion alone.
        if crate::motion::prefers_reduced_motion() {
            panel.into_any_element()
        } else {
            panel
                .with_animation(
                    "toast-in",
                    Animation::new(crate::motion::duration(140)),
                    |panel, delta| panel.opacity(delta),
                )
                .into_any_element()
        }
    }

    /// The invisible 8 px hit area on the detail column's left border. Drag
    /// moves are handled by `on_drag_move` so the width keeps following the
    /// pointer after it leaves the handle.
    fn detail_resize_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("detail-resize")
            .absolute()
            .left(px(-(RESIZE_HANDLE / 2.0)))
            .top_0()
            .h_full()
            .w(px(RESIZE_HANDLE))
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _window, _cx| {
                    this.detail_resize = Some(ResizeStart::new(
                        f32::from(event.position.x),
                        this.detail_width.width(),
                    ));
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.detail_resize = None;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.detail_resize = None;
                }),
            )
            .on_drag(ResizeDrag, |_drag, _offset, _window, cx| {
                cx.new(|_| ResizePreview)
            })
            .on_drag_move::<ResizeDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<ResizeDrag>, window, cx| {
                    let Some(start) = this.detail_resize else {
                        return;
                    };
                    let pointer_x = f32::from(event.event.position.x);
                    let desired = start.requested_width(pointer_x);
                    let content_width = WorkspaceGeometry::new(window.viewport_size().into())
                        .content_rect()
                        .width;
                    let next = this.detail_width.dragged_content(desired, content_width);
                    if next.width() != this.detail_width.width() {
                        cx.notify();
                    }
                    this.detail_width = next;
                },
            ))
            .into_any_element()
    }
}

/// A tiny hint in the confirmation footer (kept out of the title row so the
/// task name is the first thing read).
fn backend_hint(theme: &Theme) -> Div {
    div()
        .text_size(px(theme.font.xs))
        .text_color(theme.colors.muted)
        .child("↵ confirm · esc back")
}

/// One column of the shortcut sheet.
fn shortcut_section(theme: &Theme, title: &str, rows: &[(&str, &str)]) -> Div {
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(components::section_label(theme, title))
        .children(
            rows.iter()
                .map(|(label, keys)| components::shortcut_row(theme, label, keys)),
        )
}

/// Place a pair of shortcut sections side by side, or stack them when the
/// sheet is too narrow for two readable columns.
fn shortcut_group(theme: &Theme, columns: usize, left: Div, right: Div) -> Div {
    let group = div().flex().gap(px(theme.spacing.s6));
    if columns == 1 {
        group.flex_col().child(left).child(right)
    } else {
        group
            .items_start()
            .child(div().flex_1().min_w_0().child(left))
            .child(div().flex_1().min_w_0().child(right))
    }
}

impl TextHost for RootView {
    fn text_input(&self, target: TextTarget) -> Option<&TextInput> {
        (target == TextTarget::Palette).then(|| self.palette.input())
    }

    fn text_input_mut(&mut self, target: TextTarget) -> Option<&mut TextInput> {
        (target == TextTarget::Palette).then(|| self.palette.input_mut())
    }

    fn active_text_target(&self) -> Option<TextTarget> {
        (self.palette.is_open() && !self.shortcuts_open).then_some(TextTarget::Palette)
    }

    fn focus_text_target(&mut self, _target: TextTarget) {}

    fn after_text_edit(&mut self, _target: TextTarget) {
        self.palette.after_edit();
    }

    fn text_edit_state(&self) -> &TextEditState {
        &self.palette_text
    }

    fn text_edit_state_mut(&mut self) -> &mut TextEditState {
        &mut self.palette_text
    }
}

impl gpui::EntityInputHandler for RootView {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        actual_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        crate::text_element::text_for_range(self.palette.input(), range_utf16, actual_range)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::UTF16Selection> {
        Some(crate::text_element::selected_text_range(
            self.palette.input(),
        ))
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        crate::text_element::marked_text_range(self.palette.input())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.palette.input_mut().unmark_text();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::text_element::replace_text_in_range(
            self.palette.input_mut(),
            range_utf16,
            text,
            false,
        );
        self.palette.after_edit();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::text_element::replace_and_mark_text_in_range(
            self.palette.input_mut(),
            range_utf16,
            new_text,
            new_selected_range_utf16,
            false,
        );
        self.palette.after_edit();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        _element_bounds: gpui::Bounds<gpui::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        crate::text_element::bounds_for_range(
            self.palette.input(),
            self.palette_text.layout(TextTarget::Palette),
            range_utf16,
        )
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<gpui::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        crate::text_element::character_index_for_point(
            self.palette.input(),
            self.palette_text.layout(TextTarget::Palette),
            point,
        )
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.state.read(cx).theme(window.appearance());
        let mode = container_query(window.viewport_size().width);
        let route = self.state.read(cx).active_route();
        let file_viewer_open = self.state.read(cx).file_viewer_open();
        if file_viewer_open && !self.file_viewer_was_open {
            self.file_viewer.read(cx).focus(window);
        } else if !file_viewer_open && self.file_viewer_was_open {
            if self.state.read(cx).files_panel_open() {
                self.files.read(cx).focus_tree(window);
            } else {
                window.focus(&self.root_focus);
            }
        }
        self.file_viewer_was_open = file_viewer_open;
        let detail_open = self.state.read(cx).is_detail_open() && route.shows_detail();
        let detail_reserved = mode == LayoutMode::Wide
            && route.shows_detail()
            && (route.always_reserves_detail_column() || detail_open);
        let files_open = self.state.read(cx).files_panel_open();
        let base_geometry = WorkspaceGeometry::new(window.viewport_size().into());
        let base_content_width = base_geometry.content_rect().width;

        // Fit the Files panel to the workspace first, then decide whether the
        // Files dock, the Detail column and a usable working area can coexist.
        let files_fitted = if files_open && mode == LayoutMode::Wide {
            self.state
                .read(cx)
                .files_panel_width()
                .fit_content(base_content_width)
        } else {
            self.state.read(cx).files_panel_width()
        };
        if files_open
            && mode == LayoutMode::Wide
            && files_fitted != self.state.read(cx).files_panel_width()
        {
            self.state
                .update(cx, |state, _cx| state.set_files_panel_width(files_fitted));
        }
        let files_desired = files_fitted.width();
        let mut probe = base_geometry;
        if files_open {
            probe = probe.with_left(PanelSizing::new(
                files_desired,
                FILES_PANEL_MIN_WIDTH,
                f32::MAX,
            ));
        }
        if detail_reserved {
            probe = probe.with_right(PanelSizing::new(
                self.detail_width.width(),
                DETAIL_MIN_WIDTH,
                f32::MAX,
            ));
        }
        let files_decision = if files_open {
            Some(probe.dock_or_drawer(DockSide::Left, files_desired))
        } else {
            None
        };
        let files_docked = files_decision.is_some_and(|decision| decision.is_docked());
        let files_dock_width = if files_docked {
            files_decision
                .map(|decision| decision.size())
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let content_width = (base_content_width - files_dock_width).max(0.0);
        if detail_reserved {
            self.detail_width = self.detail_width.fit_content(content_width);
        }
        let detail_width = self.detail_width.width();
        let docked_left = files_dock_width.max(0.0);
        if (self.state.read(cx).workspace_left_dock() - docked_left).abs() > f32::EPSILON {
            self.state
                .update(cx, |state, _cx| state.set_workspace_left_dock(docked_left));
        }
        // Only the run lists have a detail page to push or a column to fill.
        let palette_open = self.palette.is_open();
        let shortcuts_open = self.shortcuts_open;
        let repo_picker_open = self.state.read(cx).repo_picker_open();
        // A repos response closes the modal asynchronously once the requested
        // repo is active; return focus once it is gone, unless another overlay
        // already took it.
        if self.repo_picker_was_open && !repo_picker_open && !palette_open && !shortcuts_open {
            self.repo_picker_was_open = false;
            if self.repo_picker_focus.is_focused(window) {
                let owner = self.repo_picker_return_focus.take();
                self.restore_owner(
                    owner,
                    FocusOwner::Handle(self.repo_button_focus.clone()),
                    window,
                    cx,
                );
            }
        } else {
            self.repo_picker_was_open = repo_picker_open;
        }

        let sidebar = self.sidebar(theme, cx);
        let top_bar = self.top_bar(theme, cx);
        let status_bar = self.status_bar(theme, cx);
        let content = self.active_content(cx);
        let file_viewer = self.file_viewer.clone();
        let detail = self.detail.clone();
        let terminal = self.terminal.clone();
        let terminal_open = self.terminal.read(cx).is_open();
        if self.terminal_was_open && !terminal_open {
            if let Some(owner) = self.terminal_return_focus.take() {
                self.restore_owner(Some(owner), FocusOwner::Root, window, cx);
            } else if window.focused(cx).is_none() {
                window.focus(&self.root_focus);
            }
        }
        self.terminal_was_open = terminal_open;
        let terminal_height = if terminal_open {
            crate::views::terminal::fit_terminal_height(
                self.terminal.read(cx).height(),
                f32::from(window.viewport_size().height),
            )
        } else {
            0.0
        };
        let files = self.files.clone();
        let files_drawer_width = files_decision
            .map(|decision| decision.size())
            .unwrap_or(files_desired);
        let files_drawer = (files_open && !files_docked).then(|| {
            div()
                .debug_selector(|| "files-drawer".to_string())
                .absolute()
                .left(px(SIDEBAR_WIDTH))
                .top_0()
                .bottom_0()
                .w(px(files_drawer_width))
                .border_r_1()
                .border_color(theme.colors.border)
                .shadow_lg()
                .child(files.clone())
        });

        let route_content = if file_viewer_open {
            match mode {
                LayoutMode::Narrow => div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(div().flex_1().min_w_0().child(file_viewer)),
                LayoutMode::Wide => div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .when(files_docked, |body| {
                        body.child(
                            div()
                                .debug_selector(|| "files-dock".to_string())
                                .relative()
                                .w(px(files_dock_width))
                                .h_full()
                                .flex_shrink_0()
                                .border_r_1()
                                .border_color(theme.colors.border)
                                .child(files),
                        )
                    })
                    .child(
                        div()
                            .debug_selector(|| "workspace-route".to_string())
                            .flex_1()
                            .min_w_0()
                            .child(file_viewer),
                    ),
            }
        } else {
            match (mode, detail_open) {
                (LayoutMode::Narrow, true) => div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(div().flex_1().min_w_0().child(detail)),
                (LayoutMode::Narrow, false) => div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(div().flex_1().min_w_0().child(content)),
                (LayoutMode::Wide, _) => div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .when(files_docked, |body| {
                        body.child(
                            div()
                                .debug_selector(|| "files-dock".to_string())
                                .relative()
                                .w(px(files_dock_width))
                                .h_full()
                                .flex_shrink_0()
                                .border_r_1()
                                .border_color(theme.colors.border)
                                .child(files),
                        )
                    })
                    .child(
                        div()
                            .debug_selector(|| "workspace-route".to_string())
                            .flex_1()
                            .min_w_0()
                            .child(content),
                    )
                    .when(
                        route.shows_detail()
                            && (route.always_reserves_detail_column() || detail_open),
                        |row| {
                            row.child(
                                div()
                                    .debug_selector(|| "detail-column".to_string())
                                    .relative()
                                    .w(px(detail_width))
                                    .flex_shrink_0()
                                    .border_l_1()
                                    .border_color(theme.colors.border)
                                    .child(detail)
                                    .child(self.detail_resize_handle(cx)),
                            )
                        },
                    ),
            }
        }
        .debug_selector(|| "route-content".to_string());

        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(sidebar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex_col()
                    .child(route_content)
                    .when(terminal_open, |workspace| {
                        workspace.child(
                            div()
                                .debug_selector(|| "terminal-dock".to_string())
                                .h(px(terminal_height))
                                .min_h_0()
                                .flex_shrink_0()
                                .child(terminal),
                        )
                    }),
            )
            .relative()
            .when_some(files_drawer, |body, drawer| body.child(drawer));

        let (
            route,
            confirm_open,
            search_active,
            confirm,
            workflow_confirm,
            schedule_confirm,
            toast,
            catalog_search_active,
            catalog_launch_open,
            catalog_oneshot_open,
            schedule_sheet_open,
            settings_typing,
            detail_prompt_active,
            detail_elicitation_active,
            quick_tasks_open,
            agent_session_search_active,
            diff_picker_open,
            diff_filter_active,
        ) = {
            let state = self.state.read(cx);
            (
                state.active_route(),
                state.task_confirm().is_some(),
                state.is_tasks_search_active(),
                state.task_confirm().cloned(),
                state.workflow_confirm().cloned(),
                state.schedule_confirm().cloned(),
                state.toast().cloned(),
                state.is_catalog_search_active(),
                state.catalog().launch().is_some(),
                state.catalog().oneshot().is_some(),
                state.schedule_editor_open(),
                state.settings().is_editing_text(),
                state.detail_prompt_active(),
                state.detail_elicitation().is_some(),
                state.quick_tasks_open(),
                state.agent_session_search_active(),
                state.diff().is_picker_open(),
                state.diff().is_filter_active(),
            )
        };
        let mut key_context = String::from("Root");
        if route == Route::Inbox {
            key_context.push_str(" Inbox");
            if search_active {
                // Typed characters reach the query instead of the g/r/? bindings.
                key_context.push_str(" Search");
            }
            if confirm_open {
                key_context.push_str(" Confirm");
            }
        } else if route == Route::Changes {
            key_context.push_str(" Changes");
            if diff_picker_open {
                // The target picker owns arrows and Enter; `Search` keeps its
                // filter text from firing the shell's single-key shortcuts.
                key_context.push_str(" TargetPicker Search");
            } else if diff_filter_active {
                key_context.push_str(" Search");
            }
        } else if route == Route::Agent {
            key_context.push_str(" Agent");
            // The session panel is persistent, so it must not suppress the
            // Agent's `n`/`i`/`x` shortcuts merely because it is visible. Its
            // own `Sessions` context is attached to the focused panel element.
            // A focused search field, like the composer, owns typed text.
            if detail_prompt_active || agent_session_search_active {
                key_context.push_str(" Search");
            }
        } else if route == Route::Workflows {
            key_context.push_str(" Workflows");
            if workflow_confirm.is_some() {
                key_context.push_str(" Confirm");
            }
        } else if route == Route::Catalog {
            key_context.push_str(" Catalog");
            // A focused form owns typed text exactly like the search field; the
            // shared `Search` context keeps `g`-jumps, `r` and `?` from firing
            // while a var or cwd is being typed.
            if catalog_search_active || catalog_launch_open || catalog_oneshot_open {
                key_context.push_str(" Search");
            }
            if catalog_launch_open {
                key_context.push_str(" Launch");
            }
            if catalog_oneshot_open {
                key_context.push_str(" Oneshot");
            }
        } else if route == Route::Schedules {
            key_context.push_str(" Schedules");
            if schedule_confirm.is_some() {
                key_context.push_str(" Confirm");
            }
            if schedule_sheet_open {
                // A sheet owns typed text (the cron expression uses spaces),
                // so single-key shortcuts must not fire while it is open.
                key_context.push_str(" Sheet Search");
            }
        } else if route == Route::Settings {
            key_context.push_str(" Settings");
            if settings_typing {
                // The endpoint/token field owns typed characters; g-jumps and
                // other single-key shortcuts must not fire mid-address.
                key_context.push_str(" Search");
            }
        }
        if file_viewer_open {
            // The viewer replaces the route surface, so route-scoped keys
            // (Inbox `r`/`c`, Changes keys, …) must not leak into its
            // read-only header/document while it is open.
            key_context = String::from("Root FileViewer");
        }
        if repo_picker_open {
            // The modal owns the keyboard; `Search` keeps typed text from
            // triggering the global single-key shortcuts.
            key_context.push_str(" RepoPicker Search");
        }
        if detail_prompt_active {
            // The composer owns typed text and key navigation; keep the generic
            // `Search` suppression so single-key jumps never fire mid-prompt.
            key_context.push_str(" DetailPrompt Search");
        }
        if detail_elicitation_active {
            // The form modal owns typed text and every navigation key.
            key_context.push_str(" Elicitation Search");
        }
        if quick_tasks_open {
            // The global quick-launch picker owns typed text; `Search` keeps
            // the single-key route jumps from firing mid-query.
            key_context.push_str(" QuickTaskPicker Search");
        }

        // The text-editing bindings are registered last in `actions.rs`; the
        // `TextField`/`Multiline` contexts make which surface wins explicit.
        let text_target = if self.shortcuts_open {
            None
        } else if self.palette.is_open() {
            Some(TextTarget::Palette)
        } else {
            self.state.read(cx).active_text_target()
        };
        if text_target.is_some() {
            // Any focused editable field, including the Files filter and the
            // Changes filter, suppresses the shell's single-key shortcuts.
            key_context.push_str(" Search TextField");
        }
        if text_target.is_some_and(|target| {
            target != TextTarget::Palette && self.state.read(cx).text_target_is_multiline(target)
        }) {
            key_context.push_str(" Multiline");
        }
        if self.terminal.read(cx).is_focused(window) {
            // A focused terminal owns shell input. `Search` suppresses the
            // plain route/single-key bindings; `Terminal` is the explicit
            // exclusion on the remaining global chords.
            key_context.push_str(" Terminal Search");
        }

        let root = shell_root()
            .bg(theme.colors.bg)
            .text_color(theme.colors.text)
            .text_size(px(theme.font.base))
            .key_context(key_context.as_str())
            .track_focus(&self.root_focus)
            .on_action(cx.listener(|this, _: &TogglePalette, window, cx| {
                if this.palette.is_open() {
                    this.close_palette(window, cx);
                } else {
                    this.open_palette(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &QuickLaunchTask, window, cx| {
                this.toggle_quick_tasks(window, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickTaskUp, _window, cx| {
                this.move_quick_task(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickTaskDown, _window, cx| {
                this.move_quick_task(1, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickTaskConfirm, window, cx| {
                this.accept_quick_task(None, window, cx);
            }))
            .on_action(cx.listener(|_this, _: &FocusNext, window, cx| {
                window.focus_next();
                cx.notify();
            }))
            .on_action(cx.listener(|_this, _: &FocusPrev, window, cx| {
                window.focus_prev();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                // Modals and other transient overlays always win. Only when
                // they leave the key alone does the shell consider the
                // composer, the session panel or a pushed detail page.
                if this.close_overlay(window, cx) {
                    return;
                }
                // The Files dock/filter is persistent across routes. Escape
                // clears a non-empty filter, leaves filter mode on the next
                // press, and only dismisses a floating drawer; a wide dock
                // stays open until its toggle closes it.
                let (files_open, filter_active, filter_text) = {
                    let state = this.state.read(cx);
                    (
                        state.files_panel_open(),
                        state.files_filter_active(),
                        state.files_filter_has_text(),
                    )
                };
                if files_open && filter_active {
                    this.state.update(cx, |state, cx| {
                        if filter_text {
                            state.clear_files_filter();
                        } else {
                            state.deactivate_files_filter();
                        }
                        cx.notify();
                    });
                    if !filter_text {
                        this.files.read(cx).focus_tree(window);
                    }
                    cx.stop_propagation();
                    return;
                }
                if this.state.read(cx).file_viewer_open() {
                    this.close_file_viewer(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if files_open && !this.files_panel_docked(window, cx) {
                    let fallback = FocusOwner::Handle(this.files_button_focus.clone());
                    this.close_files_panel(window, cx, fallback);
                    cx.stop_propagation();
                    return;
                }
                if files_open && this.files.read(cx).tree_focused(window, cx) {
                    cx.stop_propagation();
                    return;
                }
                let (route, panel_open, composer_active, detail_open) = {
                    let state = this.state.read(cx);
                    (
                        state.active_route(),
                        state.agent_sessions_menu_open(),
                        state.detail_prompt_active(),
                        state.is_detail_open(),
                    )
                };
                if route == Route::Agent && panel_open {
                    // The title filter consumes Esc before the drawer/route
                    // does, mirroring the Inbox search field.
                    let cleared = this.state.update(cx, |state, cx| {
                        let changed = state.clear_agent_session_search();
                        if changed {
                            cx.notify();
                        }
                        changed
                    });
                    if cleared {
                        cx.stop_propagation();
                        return;
                    }
                }
                match escape_fallback(
                    route,
                    container_query(window.viewport_size().width),
                    panel_open,
                    composer_active,
                    detail_open,
                ) {
                    EscapeFallback::SessionDrawer => {
                        this.state.update(cx, |state, _cx| {
                            state.close_agent_sessions_menu();
                        });
                        this.views.agent.read(cx).focus_sessions_button(window);
                        cx.stop_propagation();
                    }
                    EscapeFallback::Composer => {
                        let closed_picker = this.state.update(cx, |state, cx| {
                            let closed = state.close_detail_prompt_picker();
                            if !closed {
                                state.blur_detail_prompt();
                            }
                            cx.notify();
                            closed
                        });
                        if !closed_picker {
                            window.focus(&this.root_focus);
                        }
                        cx.stop_propagation();
                    }
                    EscapeFallback::DockedSessionPanel => {
                        // A docked panel is persistent: Esc only dismisses the
                        // narrow drawer, and the composer/detail were handled
                        // above. Consume the key on its own surface.
                        cx.stop_propagation();
                    }
                    EscapeFallback::DetailPage => {
                        this.close_detail_page(window, cx);
                        cx.stop_propagation();
                    }
                    EscapeFallback::None => {
                        // Nothing was open; keep the shell focus predictable
                        // (the pre-overlay behaviour always returned it here).
                        window.focus(&this.root_focus);
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleShortcuts, window, cx| {
                this.toggle_shortcuts(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| {
                this.toggle_terminal(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalNewTab, window, cx| {
                this.new_terminal_tab(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalCloseTab, window, cx| {
                this.close_terminal_tab(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalNextTab, window, cx| {
                this.select_next_terminal_tab(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalPrevTab, window, cx| {
                this.select_prev_terminal_tab(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TerminalChooseRepo, window, cx| {
                this.open_repo_picker(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFilesPanel, window, cx| {
                this.toggle_files_panel(window, cx);
            }))
            .on_action(cx.listener(|this, _: &FileViewerClose, window, cx| {
                this.close_file_viewer(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchRepository, window, cx| {
                this.open_repo_picker(window, cx);
            }))
            .on_action(cx.listener(|this, action: &GoInbox, window, cx| {
                this.on_jump(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &GoTasks, window, cx| {
                this.on_jump(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &GoChanges, window, cx| {
                this.on_jump(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &GoAgent, window, cx| {
                this.on_jump(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &GoCatalog, window, cx| {
                this.on_jump(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &GoWorkflows, window, cx| {
                this.on_jump(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &GoSchedules, window, cx| {
                this.on_jump(action, window, cx);
            }))
            .on_action(cx.listener(|this, action: &GoSettings, window, cx| {
                this.on_jump(action, window, cx);
            }))
            // The file-reference vocabulary is shared by Files, Changes and
            // (later) terminal hyperlinks. `OpenFile` opens the read-only
            // viewer with the repo-qualified path; `RevealFile` only selects it
            // in the Files tree.
            .on_action(cx.listener(|this, action: &OpenFile, window, cx| {
                this.state.update(cx, |state, cx| {
                    state.open_file(action.request.clone(), cx);
                    cx.notify();
                });
                if this.state.read(cx).file_viewer_open() {
                    this.file_viewer.read(cx).focus(window);
                    this.file_viewer_was_open = true;
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, action: &RevealFile, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.reveal_file(action.request.clone(), cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DiffPrevFile, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.move_diff_file(-1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DiffNextFile, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.move_diff_file(1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DiffScrollUp, _window, cx| {
                this.views
                    .diff
                    .update(cx, |view, cx| view.scroll_body(0.0, -DIFF_SCROLL_STEP, cx));
            }))
            .on_action(cx.listener(|this, _: &DiffScrollDown, _window, cx| {
                this.views
                    .diff
                    .update(cx, |view, cx| view.scroll_body(0.0, DIFF_SCROLL_STEP, cx));
            }))
            .on_action(cx.listener(|this, _: &DiffScrollPageUp, _window, cx| {
                this.views
                    .diff
                    .update(cx, |view, cx| view.scroll_page(-1.0, cx));
            }))
            .on_action(cx.listener(|this, _: &DiffScrollPageDown, _window, cx| {
                this.views
                    .diff
                    .update(cx, |view, cx| view.scroll_page(1.0, cx));
            }))
            .on_action(cx.listener(|this, _: &DiffRefresh, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.refresh_diff();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DiffCopyPatch, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.copy_diff_patch(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DiffFilter, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.focus_diff_filter();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DiffTargetUp, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.move_diff_picker(-1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DiffTargetDown, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.move_diff_picker(1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DiffTargetConfirm, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.confirm_diff_picker();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DiffTargetCancel, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.close_diff_picker();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ListUp, window, cx| {
                this.move_list(-1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ListDown, window, cx| {
                this.move_list(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ListHome, window, cx| {
                this.jump_list(ListJump::Home, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ListEnd, window, cx| {
                this.jump_list(ListJump::End, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ListPageUp, window, cx| {
                this.jump_list(ListJump::PageUp, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ListPageDown, window, cx| {
                this.jump_list(ListJump::PageDown, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ListOpen, window, cx| {
                this.open_list(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TaskSearch, _window, cx| {
                this.focus_task_search(cx);
            }))
            .on_action(cx.listener(|this, _: &CatalogSearch, _window, cx| {
                this.focus_catalog_search(cx);
            }))
            .on_action(cx.listener(|this, _: &CatalogNewOneshot, window, cx| {
                this.open_oneshot(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CatalogLaunchSubmit, window, cx| {
                this.submit_catalog_form(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CatalogFieldNext, _window, cx| {
                this.cycle_catalog_form_focus(1, cx);
            }))
            .on_action(cx.listener(|this, _: &CatalogFieldPrev, _window, cx| {
                this.cycle_catalog_form_focus(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &CatalogChoicePrev, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.cycle_catalog_choice(-1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &CatalogChoiceNext, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.cycle_catalog_choice(1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ScheduleNew, window, cx| {
                this.new_schedule(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ScheduleEdit, window, cx| {
                this.edit_schedule(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ScheduleDelete, window, cx| {
                this.delete_schedule(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ScheduleFieldNext, _window, cx| {
                this.cycle_schedule_focus(1, cx);
            }))
            .on_action(cx.listener(|this, _: &ScheduleFieldPrev, _window, cx| {
                this.cycle_schedule_focus(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &ScheduleSubmit, window, cx| {
                this.submit_schedule(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ScheduleToggleEnabled, _window, cx| {
                this.toggle_schedule_enabled(cx);
            }))
            .on_action(cx.listener(|this, _: &SettingsFieldNext, _window, cx| {
                this.cycle_settings_focus(1, cx);
            }))
            .on_action(cx.listener(|this, _: &SettingsFieldPrev, _window, cx| {
                this.cycle_settings_focus(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &SettingsActivate, _window, cx| {
                this.activate_settings(cx);
            }))
            .on_action(cx.listener(|this, _: &SettingsSave, _window, cx| {
                this.save_settings(cx);
            }))
            .on_action(cx.listener(|this, _: &SettingsTest, _window, cx| {
                this.test_settings(cx);
            }))
            .on_action(cx.listener(|this, _: &SettingsSectionNext, _window, cx| {
                this.cycle_settings_section(1, cx);
            }))
            .on_action(cx.listener(|this, _: &SettingsSectionPrev, _window, cx| {
                this.cycle_settings_section(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &TaskCancel, window, cx| {
                this.request_task_action(TaskCommand::Cancel, window, cx);
            }))
            .on_action(cx.listener(|this, _: &TaskRetry, window, cx| {
                this.request_task_action(TaskCommand::Retry, window, cx);
            }))
            .on_action(cx.listener(|this, _: &TaskDismissLaunch, _window, cx| {
                this.state.update(cx, |state, cx| {
                    let failures = state.launch_failures();
                    if state.dismiss_launch_failures(&failures) {
                        cx.notify();
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &WorkflowCancelRoot, window, cx| {
                let owner = this.capture_focus(window, cx);
                let opened = this.state.update(cx, |state, cx| {
                    state.request_workflow_cancel(cx);
                    cx.notify();
                    state.workflow_confirm().is_some()
                });
                if opened && this.modal_return_focus.is_none() {
                    this.modal_return_focus = Some(owner);
                }
            }))
            .on_action(cx.listener(|this, _: &WorkflowRetryInstance, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.retry_workflow_selected(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &WorkflowOpenInInbox, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.open_workflow_selected();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &WorkflowRootPrev, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.move_workflow_root(-1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &WorkflowRootNext, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.move_workflow_root(1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &CatalogToggleFolder, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.toggle_catalog_selected_folder();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &TaskFilterPrev, _window, cx| {
                this.cycle_task_filter(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &TaskFilterNext, _window, cx| {
                this.cycle_task_filter(1, cx);
            }))
            .on_action(cx.listener(|this, _: &TaskConfirmAccept, window, cx| {
                this.accept_task_confirm(window, cx);
            }))
            .on_action(cx.listener(|this, _: &TaskConfirmReject, window, cx| {
                this.dismiss_task_confirm(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Refresh, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.refresh_active();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &AgentNewSession, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.start_standalone_agent(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &AgentSessions, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.toggle_agent_sessions_menu(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &AgentSessionSearch, window, cx| {
                this.state.update(cx, |state, cx| {
                    state.focus_agent_session_search();
                    cx.notify();
                });
                window.focus(&this.root_focus);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &AgentInterrupt, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.interrupt_detail_turn(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &AgentClose, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.close_standalone_agent(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DetailPromptSend, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.send_detail_prompt(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DetailPromptComplete, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.detail_prompt_complete_command();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DetailPromptNext, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.detail_prompt_move_command(1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &DetailPromptPrev, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.detail_prompt_move_command(-1);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ElicitationNext, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_next();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ElicitationPrev, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_prev();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ElicitationLeft, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_adjust(true);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ElicitationRight, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_adjust(false);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ElicitationToggle, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_toggle();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ElicitationConfirm, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_confirm(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ElicitationDecline, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_decline(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ElicitationEdit, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_edit();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ElicitationCancel, _window, cx| {
                this.state.update(cx, |state, cx| {
                    state.elicitation_cancel(cx);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &PaletteUp, _window, cx| {
                this.move_palette(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &PaletteDown, _window, cx| {
                this.move_palette(1, cx);
            }))
            .on_action(cx.listener(|this, _: &PaletteConfirm, window, cx| {
                this.select_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RepoPickerUp, _window, cx| {
                this.move_repo_picker(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &RepoPickerDown, _window, cx| {
                this.move_repo_picker(1, cx);
            }))
            .on_action(cx.listener(|this, _: &RepoPickerConfirm, _window, cx| {
                this.accept_repo_picker(cx);
            }))
            .on_action(cx.listener(|this, _: &TextMoveLeft, _window, cx| {
                this.edit_active_text(TextCommand::MoveLeft, cx);
            }))
            .on_action(cx.listener(|this, _: &TextMoveRight, _window, cx| {
                this.edit_active_text(TextCommand::MoveRight, cx);
            }))
            .on_action(cx.listener(|this, _: &TextMoveWordLeft, _window, cx| {
                this.edit_active_text(TextCommand::MoveWordLeft, cx);
            }))
            .on_action(cx.listener(|this, _: &TextMoveWordRight, _window, cx| {
                this.edit_active_text(TextCommand::MoveWordRight, cx);
            }))
            .on_action(cx.listener(|this, _: &TextMoveHome, _window, cx| {
                this.edit_active_text(TextCommand::MoveHome, cx);
            }))
            .on_action(cx.listener(|this, _: &TextMoveEnd, _window, cx| {
                this.edit_active_text(TextCommand::MoveEnd, cx);
            }))
            .on_action(cx.listener(|this, _: &TextMoveUp, _window, cx| {
                this.edit_active_text(TextCommand::MoveUp, cx);
            }))
            .on_action(cx.listener(|this, _: &TextMoveDown, _window, cx| {
                this.edit_active_text(TextCommand::MoveDown, cx);
            }))
            .on_action(cx.listener(|this, _: &TextSelectLeft, _window, cx| {
                this.edit_active_text(TextCommand::SelectLeft, cx);
            }))
            .on_action(cx.listener(|this, _: &TextSelectRight, _window, cx| {
                this.edit_active_text(TextCommand::SelectRight, cx);
            }))
            .on_action(cx.listener(|this, _: &TextSelectWordLeft, _window, cx| {
                this.edit_active_text(TextCommand::SelectWordLeft, cx);
            }))
            .on_action(cx.listener(|this, _: &TextSelectWordRight, _window, cx| {
                this.edit_active_text(TextCommand::SelectWordRight, cx);
            }))
            .on_action(cx.listener(|this, _: &TextSelectHome, _window, cx| {
                this.edit_active_text(TextCommand::SelectHome, cx);
            }))
            .on_action(cx.listener(|this, _: &TextSelectEnd, _window, cx| {
                this.edit_active_text(TextCommand::SelectEnd, cx);
            }))
            .on_action(cx.listener(|this, _: &TextSelectUp, _window, cx| {
                this.edit_active_text(TextCommand::SelectUp, cx);
            }))
            .on_action(cx.listener(|this, _: &TextSelectDown, _window, cx| {
                this.edit_active_text(TextCommand::SelectDown, cx);
            }))
            .on_action(cx.listener(|this, _: &TextSelectAll, _window, cx| {
                this.select_all_active(cx);
            }))
            .on_action(cx.listener(|this, _: &TextBackspace, _window, cx| {
                this.edit_active_text(TextCommand::Backspace, cx);
            }))
            .on_action(cx.listener(|this, _: &TextDelete, _window, cx| {
                this.edit_active_text(TextCommand::Delete, cx);
            }))
            .on_action(
                cx.listener(|this, _: &TextDeleteWordBackward, _window, cx| {
                    this.edit_active_text(TextCommand::DeleteWordBackward, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &TextDeleteWordForward, _window, cx| {
                this.edit_active_text(TextCommand::DeleteWordForward, cx);
            }))
            .on_action(cx.listener(|this, _: &TextNewline, _window, cx| {
                this.edit_active_text(TextCommand::Newline, cx);
            }))
            .on_action(cx.listener(|this, _: &TextCopy, window, cx| {
                if this.terminal.read(cx).is_focused(window) {
                    this.terminal
                        .update(cx, |terminal, cx| terminal.copy_selection(cx));
                } else {
                    this.copy_active_text(false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TextCut, _window, cx| {
                this.copy_active_text(true, cx);
            }))
            .on_action(cx.listener(|this, _: &TextPaste, window, cx| {
                if this.terminal.read(cx).is_focused(window) {
                    this.terminal.update(cx, |terminal, cx| terminal.paste(cx));
                } else {
                    this.paste_active_text(cx);
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                if this.shortcuts_open {
                    return;
                }
                // A focused terminal writes every non-reserved key to its
                // PTY; the shell must not also insert it into a text target.
                if this.terminal.read(cx).is_focused(window) {
                    return;
                }
                // Modifier chords are declared as text-editing actions in
                // `crate::actions`; only plain typed characters reach here.
                if keystroke.modifiers.control
                    || keystroke.modifiers.platform
                    || keystroke.modifiers.alt
                {
                    return;
                }
                let Some(text) = keystroke.key_char.as_deref() else {
                    return;
                };
                this.insert_active_text(text, cx);
            }))
            .child(top_bar)
            .child(body)
            .child(status_bar);

        if palette_open {
            root.child(self.palette_overlay(theme, window, cx, cx.entity()))
        } else if shortcuts_open {
            root.child(self.shortcuts_overlay(theme, window, cx))
        } else {
            let mut root = root;
            if let Some(toast) = &toast {
                root = root.child(self.toast_overlay(theme, toast, cx));
            }
            if quick_tasks_open {
                root = root.child(self.quick_task_overlay(theme, window, cx));
            }
            if repo_picker_open {
                root = root.child(self.repo_overlay(theme, window, cx, cx.entity()));
            }
            if let Some(confirm) = &confirm {
                root = root.child(self.confirm_overlay(theme, confirm, cx));
            }
            if let Some(confirm) = &workflow_confirm {
                root = root.child(self.workflow_confirm_overlay(theme, confirm, cx));
            }
            if let Some(confirm) = &schedule_confirm {
                root = root.child(self.schedule_confirm_overlay(theme, confirm, cx));
            }
            root
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        point, px, size, Bounds, Pixels, Size, TestAppContext, VisualTestContext, WindowBounds,
        WindowHandle, WindowOptions,
    };

    use crate::files::RepoFilesSnapshot;
    use crate::theme::NARROW_BREAKPOINT;

    /// A minimal stand-in for the shell: the same root helper, a fixed sidebar
    /// and a flexible working list. Rendering the real `RootView` would start
    /// the daemon runtime, so the resize contract is tested on the frame the
    /// shell uses.
    struct ShellProbe;

    impl Render for ShellProbe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            shell_root()
                .debug_selector(|| "shell-root".to_string())
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div()
                                .w(px(240.0))
                                .h_full()
                                .debug_selector(|| "shell-sidebar".to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "shell-list".to_string()),
                        ),
                )
        }
    }

    fn open_probe(cx: &mut TestAppContext, window_size: Size<Pixels>) -> &mut VisualTestContext {
        let window = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: point(px(0.0), px(0.0)),
                        size: window_size,
                    })),
                    ..Default::default()
                },
                |_window, cx| cx.new(|_cx| ShellProbe),
            )
            .expect("opening the test window must succeed")
        });
        let cx = VisualTestContext::from_window(*window, cx).into_mut();
        cx.run_until_parked();
        cx
    }

    #[gpui::test]
    fn the_shell_root_and_working_list_follow_a_window_resize(cx: &mut TestAppContext) {
        let cx = open_probe(cx, size(px(900.0), px(700.0)));

        let before = cx.debug_bounds("shell-root").expect("root is rendered");
        let before_list = cx.debug_bounds("shell-list").expect("list is rendered");
        assert_eq!(before.size, size(px(900.0), px(700.0)));
        assert_eq!(before_list.size.width, px(660.0));

        cx.simulate_resize(size(px(1400.0), px(900.0)));
        cx.run_until_parked();

        let after = cx
            .debug_bounds("shell-root")
            .expect("root is rendered after the resize");
        let after_list = cx
            .debug_bounds("shell-list")
            .expect("list is rendered after the resize");
        assert_eq!(after.size, size(px(1400.0), px(900.0)));
        assert_eq!(after_list.size.width, px(1160.0));
        assert!(after_list.size.width > before_list.size.width);
    }

    #[test]
    fn a_docked_session_panel_never_swallows_escape_on_another_route() {
        // The panel's visibility survives route changes, but it is only drawn
        // on the Agent surface. On Inbox it must not consume Esc ahead of a
        // composer, a pushed detail page or the shell.
        assert_eq!(
            escape_fallback(Route::Inbox, LayoutMode::Wide, true, false, false),
            EscapeFallback::None
        );
        assert_eq!(
            escape_fallback(Route::Inbox, LayoutMode::Wide, true, true, false),
            EscapeFallback::Composer
        );
        assert_eq!(
            escape_fallback(Route::Inbox, LayoutMode::Wide, true, false, true),
            EscapeFallback::DetailPage
        );
    }

    #[test]
    fn the_docked_agent_panel_leaves_the_composer_and_detail_page_alone() {
        // A docked panel is persistent, but it must not outrank the composer
        // or a pushed page. With neither open it consumes Esc without hiding.
        assert_eq!(
            escape_fallback(Route::Agent, LayoutMode::Wide, true, true, false),
            EscapeFallback::Composer
        );
        assert_eq!(
            escape_fallback(Route::Agent, LayoutMode::Wide, true, false, true),
            EscapeFallback::DetailPage
        );
        assert_eq!(
            escape_fallback(Route::Agent, LayoutMode::Wide, true, false, false),
            EscapeFallback::DockedSessionPanel
        );
        assert_eq!(
            escape_fallback(Route::Agent, LayoutMode::Wide, false, false, false),
            EscapeFallback::None
        );
    }

    #[test]
    fn the_narrow_session_drawer_precedes_the_composer() {
        // On narrow windows the drawer is an overlay, so it dismisses first.
        assert_eq!(
            escape_fallback(Route::Agent, LayoutMode::Narrow, true, true, false),
            EscapeFallback::SessionDrawer
        );
        assert_eq!(
            escape_fallback(Route::Agent, LayoutMode::Narrow, true, false, false),
            EscapeFallback::SessionDrawer
        );
        assert_eq!(
            escape_fallback(Route::Agent, LayoutMode::Narrow, false, true, false),
            EscapeFallback::Composer
        );
    }

    #[gpui::test]
    fn the_status_bar_terminal_button_toggles_the_panel(cx: &mut TestAppContext) {
        let (root, cx) = cx.add_window_view(|window, cx| {
            let state = cx.new(|_| ClientState::test_instance());
            RootView::new_with_state(state, window, cx)
        });
        for _ in 0..3 {
            cx.run_until_parked();
        }
        let bounds = cx
            .debug_bounds("status-toggle-terminal")
            .expect("the terminal toggle is laid out in the status bar");
        assert!(bounds.size.width >= px(32.0), "{:?}", bounds.size);
        assert!(bounds.size.height >= px(32.0), "{:?}", bounds.size);
        assert!(
            bounds.size.width <= px(40.0),
            "the terminal toggle is icon-only, not a text button: {:?}",
            bounds.size
        );
        assert!(cx.debug_bounds("status-terminal-open-indicator").is_none());
        assert!(cx.update(|_window, cx| !root.read(cx).terminal.read(cx).is_open()));

        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.refresh().expect("refresh the test window");
        cx.run_until_parked();
        assert!(cx.update(|_window, cx| root.read(cx).terminal.read(cx).is_open()));
        assert!(cx.debug_bounds("terminal-panel").is_some());
        assert!(
            cx.debug_bounds("status-terminal-open-indicator").is_some(),
            "the open state has a non-color-only indicator"
        );

        let bounds = cx
            .debug_bounds("status-toggle-terminal")
            .expect("the toggle stays laid out while the panel is open");
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.refresh().expect("refresh the test window");
        cx.run_until_parked();
        assert!(cx.update(|_window, cx| !root.read(cx).terminal.read(cx).is_open()));
        assert!(cx.debug_bounds("status-toggle-terminal").is_some());
    }

    #[gpui::test]
    fn the_status_bar_footer_centers_reconnect_and_separates_controls(cx: &mut TestAppContext) {
        let (root, cx) = cx.add_window_view(|window, cx| {
            let state = cx.new(|_| ClientState::test_instance());
            RootView::new_with_state(state, window, cx)
        });
        for _ in 0..3 {
            cx.run_until_parked();
        }
        let _ = root;
        let status_bar = cx.debug_bounds("status-bar").expect("status bar renders");
        let reconnect = cx
            .debug_bounds("status-reconnect")
            .expect("Reconnect is laid out");
        let separator = cx
            .debug_bounds("status-separator")
            .expect("separator is laid out");
        let terminal = cx
            .debug_bounds("status-toggle-terminal")
            .expect("terminal toggle is laid out");

        assert!(reconnect.size.width >= px(32.0), "{:?}", reconnect.size);
        assert!(reconnect.size.height >= px(32.0), "{:?}", reconnect.size);
        let bar_mid = f32::from(status_bar.origin.y) + f32::from(status_bar.size.height) / 2.0;
        let reconnect_mid = f32::from(reconnect.origin.y) + f32::from(reconnect.size.height) / 2.0;
        let terminal_mid = f32::from(terminal.origin.y) + f32::from(terminal.size.height) / 2.0;
        let separator_mid = f32::from(separator.origin.y) + f32::from(separator.size.height) / 2.0;
        assert!(
            (reconnect_mid - bar_mid).abs() <= 0.5,
            "Reconnect must be vertically centered on the bar: {reconnect_mid} vs {bar_mid}"
        );
        assert!((terminal_mid - bar_mid).abs() <= 0.5);
        assert!((separator_mid - bar_mid).abs() <= 0.5);
        assert_eq!(separator.size.width, px(1.0));
        assert!(separator.size.height > px(0.0));
        assert!(separator.size.height <= status_bar.size.height);

        let reconnect_right = f32::from(reconnect.origin.x) + f32::from(reconnect.size.width);
        let separator_left = f32::from(separator.origin.x);
        let separator_right = separator_left + f32::from(separator.size.width);
        let terminal_left = f32::from(terminal.origin.x);
        assert!(
            reconnect_right <= separator_left,
            "Reconnect is before the separator"
        );
        assert!(
            separator_right <= terminal_left,
            "the separator is before the terminal icon"
        );
        let left_gap = separator_left - reconnect_right;
        let right_gap = terminal_left - separator_right;
        assert!(
            (left_gap - right_gap).abs() <= 0.5,
            "the separator has balanced gaps: {left_gap} vs {right_gap}"
        );
    }

    #[gpui::test]
    fn the_status_bar_shows_a_ping_dot_only_when_connected(cx: &mut TestAppContext) {
        use crate::runtime::PingSnapshot;
        use crate::state::ConnectionState;
        use crate::transport::ClientError;
        use std::time::Duration;

        let state = cx.new(|_| {
            let mut state = ClientState::test_instance();
            state.set_connection_for_test(ConnectionState::Reconnecting {
                attempt: 2,
                delay_ms: 2_000,
            });
            state
        });
        let (root, cx) =
            cx.add_window_view(|window, cx| RootView::new_with_state(state.clone(), window, cx));
        for _ in 0..3 {
            cx.run_until_parked();
        }
        let _ = root;
        assert!(cx.debug_bounds("status-endpoint").is_some());
        assert!(
            cx.debug_bounds("status-ping-dot").is_none(),
            "disconnected status keeps the explicit label instead of the ping dot"
        );

        state.update(cx, |state, cx| {
            state.set_connection_for_test(ConnectionState::Connected);
            cx.notify();
        });
        cx.run_until_parked();
        let dot = cx
            .debug_bounds("status-ping-dot")
            .expect("the connected footer shows a ping dot");
        assert_eq!(dot.size.width, px(8.0));
        assert_eq!(dot.size.height, px(8.0));

        for snapshot in [
            PingSnapshot {
                result: Ok(favetto_wire::rpc::PingResult {
                    pong: true,
                    cwd: "/tmp/work".to_string(),
                }),
                round_trip: Duration::from_millis(4),
            },
            PingSnapshot {
                result: Err(ClientError::Network("offline".to_string())),
                round_trip: Duration::from_millis(20),
            },
        ] {
            state.update(cx, |state, cx| {
                state.set_last_ping_for_test(Some(snapshot));
                cx.notify();
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("status-ping-dot").is_some());
        }
    }

    fn open_shell(
        cx: &mut TestAppContext,
        state: Entity<ClientState>,
        width: f32,
        height: f32,
    ) -> (WindowHandle<RootView>, VisualTestContext) {
        cx.update(|cx| cx.bind_keys(actions::bindings()));
        let window_state = state;
        let window = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(width), px(height)),
                    ))),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| RootView::new_for_test(window_state, window, cx)),
            )
            .expect("opening the shell window")
        });
        let cx = VisualTestContext::from_window(*window, cx);
        for _ in 0..3 {
            cx.run_until_parked();
        }
        (window, cx)
    }

    fn workspace_state(cx: &mut TestAppContext, route: Route) -> Entity<ClientState> {
        cx.update(|cx| {
            cx.new(|_| {
                let mut state = ClientState::test_instance();
                state.set_repo_files_for_test(RepoFilesSnapshot::new(
                    "favetto",
                    "/code/favetto",
                    vec!["README.md".into(), "src/lib.rs".into()],
                    false,
                ));
                state.set_active_route_for_test(route);
                if route == Route::Changes {
                    seed_diff(&mut state);
                }
                state
            })
        })
    }

    fn diff_target(kind: favetto_wire::rpc::DiffTargetKind) -> favetto_wire::rpc::DiffTarget {
        let (name, label) = match kind {
            favetto_wire::rpc::DiffTargetKind::Worktree => ("main", "main"),
            _ => ("heads/main", "main"),
        };
        favetto_wire::rpc::DiffTarget {
            id: match kind {
                favetto_wire::rpc::DiffTargetKind::Worktree => {
                    favetto_wire::rpc::DiffTargetId::Worktree {
                        path: "/code/favetto".into(),
                    }
                }
                _ => favetto_wire::rpc::DiffTargetId::Ref {
                    name: format!("refs/{name}"),
                },
            },
            kind,
            label: label.to_string(),
            commit: "1234567".to_string(),
            short_commit: "1234567".to_string(),
            branch: (kind == favetto_wire::rpc::DiffTargetKind::Worktree)
                .then(|| "main".to_string()),
            path: (kind == favetto_wire::rpc::DiffTargetKind::Worktree)
                .then(|| "/code/favetto".to_string()),
            dirty: kind == favetto_wire::rpc::DiffTargetKind::Worktree,
            unavailable: false,
            reason: None,
        }
    }

    fn seed_diff(state: &mut ClientState) {
        use favetto_wire::rpc::{
            DiffFileSummary, DiffHunk, DiffLine, DiffLineKind, DiffStatus, DiffTargetKind,
            ReposDiffFileResult, ReposDiffResult, ReposDiffTargetsResult,
        };

        let targets = ReposDiffTargetsResult {
            repo: "favetto".to_string(),
            path: "/code/favetto".to_string(),
            available: true,
            reason: None,
            head: Some("1234567".to_string()),
            branch: Some("main".to_string()),
            targets: vec![
                diff_target(DiffTargetKind::Worktree),
                diff_target(DiffTargetKind::Branch),
            ],
        };
        let summary = ReposDiffResult {
            repo: "favetto".to_string(),
            available: true,
            reason: None,
            revision: "r1".to_string(),
            base: Some(diff_target(DiffTargetKind::Branch)),
            compare: Some(diff_target(DiffTargetKind::Worktree)),
            files: vec![DiffFileSummary {
                path: "src/lib.rs".to_string(),
                old_path: None,
                status: DiffStatus::Modified,
                binary: false,
                additions: 1,
                deletions: 1,
                mode_changed: false,
                non_utf8: false,
                symlink: false,
                submodule: false,
                truncated: false,
            }],
            additions: 1,
            deletions: 1,
            truncated: false,
        };
        let file = ReposDiffFileResult {
            repo: "favetto".to_string(),
            revision: "r1".to_string(),
            path: "src/lib.rs".to_string(),
            available: true,
            stale: false,
            reason: None,
            file: Some(summary.files[0].clone()),
            hunks: vec![DiffHunk {
                old_start: 1,
                old_len: 1,
                new_start: 1,
                new_len: 1,
                section: None,
                lines: vec![
                    DiffLine {
                        kind: DiffLineKind::Removed,
                        old_lineno: Some(1),
                        new_lineno: None,
                        text: "old".to_string(),
                        no_newline: false,
                    },
                    DiffLine {
                        kind: DiffLineKind::Added,
                        old_lineno: None,
                        new_lineno: Some(1),
                        text: "new".to_string(),
                        no_newline: false,
                    },
                ],
            }],
            crlf: false,
            truncated: false,
        };

        let diff = state.diff_mut();
        diff.set_repo(Some("favetto".to_string()));
        let request = diff.begin_targets().expect("targets request");
        assert!(diff.accept_targets(&request, targets));
        let request = diff.begin_summary().expect("summary request");
        assert!(diff.accept_summary(&request, summary));
        let request = diff.begin_file().expect("file request");
        assert!(diff.accept_file(&request, file));
    }

    #[gpui::test]
    fn the_three_new_surfaces_share_wide_narrow_and_minimum_windows(cx: &mut TestAppContext) {
        for (width, height) in [(1920.0, 1080.0), (1280.0, 800.0), (900.0, 600.0)] {
            let state = workspace_state(cx, Route::Changes);
            let (window, mut cx) = open_shell(cx, state, width, height);
            cx.dispatch_action(ToggleTerminal);
            for _ in 0..2 {
                cx.run_until_parked();
            }

            let route = cx.debug_bounds("route-content").expect("route content");
            let diff = cx.debug_bounds("diff-surface").expect("Changes surface");
            let terminal = cx.debug_bounds("terminal-panel").expect("terminal panel");
            let dock = cx.debug_bounds("terminal-dock").expect("terminal dock");
            assert_eq!(route.size.width, px(width - SIDEBAR_WIDTH));
            assert_eq!(dock.size.width, px(width - SIDEBAR_WIDTH));
            assert!(terminal.size.height > px(0.0));
            assert_eq!(terminal.size.height, dock.size.height);
            // 900x600 keeps the terminal floor: 520 - 280 = 240 px for the route.
            assert_eq!(route.size.height, px(height - 80.0 - 280.0));
            assert!(route.size.height >= px(crate::theme::WORKING_AREA_MIN_HEIGHT));
            assert!(diff.size.width > px(0.0));
            assert!(diff.size.height > px(0.0));

            let files = cx.debug_bounds("files-panel").expect("Files panel");
            assert!(files.size.width > px(0.0));
            if width < NARROW_BREAKPOINT {
                let drawer = cx.debug_bounds("files-drawer").expect("Files drawer");
                assert!(cx.debug_bounds("files-dock").is_none());
                assert_eq!(drawer.size.width, px(crate::theme::FILES_PANEL_WIDTH));
            } else {
                let dock = cx.debug_bounds("files-dock").expect("Files dock");
                assert!(cx.debug_bounds("files-drawer").is_none());
                assert_eq!(dock.size.width, px(crate::theme::FILES_PANEL_WIDTH));
                let workspace_route = cx
                    .debug_bounds("workspace-route")
                    .expect("working route beside Files");
                assert_eq!(diff.size.width, workspace_route.size.width);
                assert!(workspace_route.size.width >= px(crate::theme::WORKING_AREA_MIN_WIDTH));
            }
            let _ = window;
        }
    }

    #[gpui::test]
    fn files_and_detail_respect_the_detail_minimum(cx: &mut TestAppContext) {
        for (width, height) in [(1920.0, 900.0), (1280.0, 800.0), (900.0, 600.0)] {
            let state = workspace_state(cx, Route::Inbox);
            let (window, mut cx) = open_shell(cx, state, width, height);

            if width >= 1920.0 {
                let files = cx.debug_bounds("files-dock").expect("Files dock");
                let detail = cx.debug_bounds("detail-column").expect("Detail column");
                assert_eq!(files.size.width, px(crate::theme::FILES_PANEL_WIDTH));
                assert!(detail.size.width >= px(crate::theme::DETAIL_MIN_WIDTH));
                let route = cx.debug_bounds("workspace-route").expect("working route");
                assert!(route.size.width >= px(crate::theme::WORKING_AREA_MIN_WIDTH));
            } else if width >= NARROW_BREAKPOINT {
                let drawer = cx.debug_bounds("files-drawer").expect("Files drawer");
                assert_eq!(drawer.size.width, px(crate::theme::FILES_PANEL_WIDTH));
                let detail = cx.debug_bounds("detail-column").expect("Detail column");
                assert!(detail.size.width >= px(crate::theme::DETAIL_MIN_WIDTH));
                let route = cx.debug_bounds("workspace-route").expect("working route");
                assert!(route.size.width >= px(crate::theme::WORKING_AREA_MIN_WIDTH));
            } else {
                let drawer = cx.debug_bounds("files-drawer").expect("Files drawer");
                assert_eq!(drawer.size.width, px(crate::theme::FILES_PANEL_WIDTH));
                assert!(cx.debug_bounds("detail-column").is_none());
                let route = cx.debug_bounds("route-content").expect("route content");
                assert!(route.size.width >= px(crate::theme::WORKING_AREA_MIN_WIDTH));
            }
            let _ = window;
        }
    }

    #[gpui::test]
    fn files_and_terminal_dock_without_squeezing_the_route(cx: &mut TestAppContext) {
        for (width, height) in [(1920.0, 1080.0), (1440.0, 900.0), (900.0, 600.0)] {
            let state = workspace_state(cx, Route::Changes);
            let (window, mut cx) = open_shell(cx, state, width, height);
            cx.dispatch_action(ToggleTerminal);
            for _ in 0..2 {
                cx.run_until_parked();
            }
            let route = cx.debug_bounds("route-content").expect("route content");
            let terminal = cx.debug_bounds("terminal-panel").expect("terminal panel");
            assert!(terminal.size.height >= px(crate::theme::TERMINAL_PANEL_MIN_HEIGHT));
            assert!(route.size.height >= px(crate::theme::WORKING_AREA_MIN_HEIGHT));
            assert_eq!(route.size.height, px(height - 80.0 - 280.0));
            if width < NARROW_BREAKPOINT {
                let drawer = cx.debug_bounds("files-drawer").expect("Files drawer");
                assert_eq!(drawer.size.width, px(crate::theme::FILES_PANEL_WIDTH));
            } else {
                let files = cx.debug_bounds("files-dock").expect("Files dock");
                assert_eq!(files.size.width, px(crate::theme::FILES_PANEL_WIDTH));
            }
            let _ = window;
        }
    }

    #[gpui::test]
    fn files_and_agent_sessions_share_the_left_side(cx: &mut TestAppContext) {
        for (width, height) in [(1440.0, 900.0), (1280.0, 800.0), (900.0, 600.0)] {
            let state = workspace_state(cx, Route::Agent);
            let state_for_window = state.clone();
            let (window, mut cx) = open_shell(cx, state, width, height);
            state_for_window.update(&mut cx, |state, cx| {
                state.set_agent_sessions_panel_open(true);
                cx.notify();
            });
            cx.run_until_parked();

            let sessions = cx
                .debug_bounds("agent-session-panel")
                .expect("Agent Sessions panel");
            assert!(sessions.size.width >= px(crate::theme::SESSION_PANEL_MIN_WIDTH));
            if width < NARROW_BREAKPOINT {
                let files = cx.debug_bounds("files-drawer").expect("Files drawer");
                assert_eq!(files.size.width, px(crate::theme::FILES_PANEL_WIDTH));
                assert_eq!(
                    sessions.size.width,
                    px(crate::theme::SESSION_PANEL_WIDTH),
                    "the narrow Sessions drawer keeps its requested size"
                );
            } else if width >= 1440.0 {
                assert!(cx.debug_bounds("files-dock").is_some());
                assert_eq!(sessions.size.width, px(crate::theme::SESSION_PANEL_WIDTH));
            } else {
                assert!(cx.debug_bounds("files-dock").is_some());
                assert_eq!(
                    sessions.size.width,
                    px(crate::theme::SESSION_PANEL_WIDTH),
                    "when Files leaves too little room Sessions becomes a sized drawer"
                );
            }
            let _ = window;
        }
    }

    #[gpui::test]
    fn focus_returns_to_the_previous_owner_after_panels_and_modals(cx: &mut TestAppContext) {
        // Start with Files closed so opening it captures the route content as
        // its previous owner.
        let state = workspace_state(cx, Route::Inbox);
        state.update(cx, |state, _cx| state.open_files_panel(false));
        let (window, mut cx) = open_shell(cx, state, 1440.0, 900.0);

        let root_focused = |cx: &mut VisualTestContext| {
            window
                .update(cx, |root, window, _cx| root.root_focus.is_focused(window))
                .expect("root view")
        };
        let files_focused = |cx: &mut VisualTestContext| {
            window
                .update(cx, |root, window, cx| {
                    root.files.read(cx).tree_focused(window, cx)
                })
                .expect("root view")
        };
        let terminal_focused = |cx: &mut VisualTestContext| {
            window
                .update(cx, |root, window, cx| {
                    root.terminal.read(cx).is_focused(window)
                })
                .expect("root view")
        };

        // Files open/close returns to the route content.
        cx.dispatch_action(ToggleFilesPanel);
        cx.run_until_parked();
        assert!(files_focused(&mut cx));
        cx.dispatch_action(ToggleFilesPanel);
        cx.run_until_parked();
        assert!(root_focused(&mut cx));

        // Open Files again and focus the terminal; closing the terminal returns
        // to the Files tree instead of stealing focus for the route.
        cx.dispatch_action(ToggleFilesPanel);
        cx.run_until_parked();
        cx.dispatch_action(ToggleTerminal);
        cx.run_until_parked();
        assert!(terminal_focused(&mut cx));
        cx.dispatch_action(ToggleTerminal);
        cx.run_until_parked();
        assert!(files_focused(&mut cx));

        // Closing Files while the terminal owns focus never steals the keyboard.
        cx.dispatch_action(ToggleTerminal);
        cx.run_until_parked();
        assert!(terminal_focused(&mut cx));
        cx.dispatch_action(ToggleFilesPanel);
        cx.run_until_parked();
        assert!(terminal_focused(&mut cx));

        // A modal opened from the Files tree restores the tree on close.
        cx.dispatch_action(ToggleFilesPanel);
        cx.run_until_parked();
        assert!(files_focused(&mut cx));
        cx.dispatch_action(TogglePalette);
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(files_focused(&mut cx));

        // Closing Files restores the terminal because it owned focus before
        // Files opened.
        cx.dispatch_action(ToggleFilesPanel);
        cx.run_until_parked();
        assert!(terminal_focused(&mut cx));

        // A modal opened from the terminal restores the terminal on close.
        cx.dispatch_action(TogglePalette);
        cx.run_until_parked();
        assert!(window
            .update(&mut cx, |root, _, _| root.palette.is_open())
            .expect("root view"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(terminal_focused(&mut cx));

        cx.dispatch_action(SwitchRepository);
        cx.run_until_parked();
        assert!(window
            .update(&mut cx, |root, _, cx| root
                .state
                .read(cx)
                .repo_picker_open())
            .expect("root view"));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(terminal_focused(&mut cx));

        // The terminal accepts shell keys instead of firing app actions.
        let route_before = window
            .update(&mut cx, |root, _, cx| root.state.read(cx).active_route())
            .expect("root view");
        cx.simulate_keystrokes("g d");
        cx.run_until_parked();
        assert_eq!(
            window
                .update(&mut cx, |root, _, cx| root.state.read(cx).active_route())
                .expect("root view"),
            route_before
        );
        cx.simulate_keystrokes("shift-/");
        cx.run_until_parked();
        assert!(!window
            .update(&mut cx, |root, _, _| root.shortcuts_open)
            .expect("root view"));
    }

    #[gpui::test]
    fn typed_text_in_the_files_filter_suppresses_shell_shortcuts(cx: &mut TestAppContext) {
        let state = workspace_state(cx, Route::Changes);
        let (window, mut cx) = open_shell(cx, state.clone(), 1280.0, 800.0);
        state.update(&mut cx, |state, _cx| {
            state.activate_files_filter();
        });
        window
            .update(&mut cx, |root, window, cx| {
                root.files.read(cx).focus_tree(window);
            })
            .expect("root view");
        cx.run_until_parked();

        cx.simulate_keystrokes("g i");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, cx| state.read(cx).files_filter_input().value().to_string()),
            "gi"
        );
        assert_eq!(
            cx.update(|_window, cx| state.read(cx).active_route()),
            Route::Changes,
            "typing in the Files filter must not fire the g-i jump"
        );

        // Escape clears the filter before dismissing anything else.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, cx| state.read(cx).files_filter_input().value().to_string()),
            ""
        );
        assert!(cx.update(|_window, cx| state.read(cx).files_panel_open()));
    }

    fn open_file_viewer_in_shell(state: &Entity<ClientState>, cx: &mut VisualTestContext) {
        state.update(cx, |state, cx| {
            state.apply_file_result_for_test(
                "favetto",
                "README.md",
                favetto_wire::rpc::ReposReadFileResult {
                    repo: "favetto".to_string(),
                    path: "README.md".to_string(),
                    available: true,
                    status: favetto_wire::rpc::RepoFileStatus::Ok,
                    reason: None,
                    content: "# favetto\n".to_string(),
                    truncated: false,
                    bytes: 10,
                },
                true,
            );
            cx.notify();
        });
        cx.run_until_parked();
    }

    fn nav_selector(route: Route) -> &'static str {
        match route {
            Route::Inbox => "nav-inbox",
            Route::Changes => "nav-changes",
            Route::Agent => "nav-agent",
            Route::Catalog => "nav-catalog",
            Route::Workflows => "nav-workflows",
            Route::Schedules => "nav-schedules",
            Route::Settings => "nav-settings",
        }
    }

    fn route_surface_selector(route: Route) -> &'static str {
        match route {
            Route::Inbox => "inbox-header",
            Route::Changes => "diff-surface",
            Route::Agent => "agent-header",
            Route::Catalog => "catalog-header",
            Route::Workflows => "workflows-header",
            Route::Schedules => "schedules-header",
            Route::Settings => "settings-header",
        }
    }

    #[gpui::test]
    fn sidebar_navigation_closes_the_file_viewer_for_every_route(cx: &mut TestAppContext) {
        let state = workspace_state(cx, Route::Inbox);
        let (window, mut cx) = open_shell(cx, state.clone(), 1440.0, 900.0);

        for route in Route::ALL {
            open_file_viewer_in_shell(&state, &mut cx);
            assert!(
                cx.debug_bounds("file-viewer-surface").is_some(),
                "viewer should be open before navigating to {}",
                route.label()
            );

            let bounds = cx
                .debug_bounds(nav_selector(route))
                .unwrap_or_else(|| panic!("{} nav entry is laid out", route.label()));
            cx.simulate_click(bounds.center(), gpui::Modifiers::default());
            cx.run_until_parked();
            cx.refresh().expect("refresh the test window");
            cx.run_until_parked();

            assert_eq!(
                cx.update(|_window, cx| state.read(cx).active_route()),
                route
            );
            assert!(
                !cx.update(|_window, cx| state.read(cx).file_viewer_open()),
                "navigating to {} closes the viewer",
                route.label()
            );
            assert!(
                cx.debug_bounds(route_surface_selector(route)).is_some(),
                "{} renders instead of the viewer",
                route.label()
            );
            assert!(
                window
                    .update(&mut cx, |root, window, _cx| root
                        .root_focus
                        .is_focused(window))
                    .expect("root view"),
                "sidebar navigation focuses the shell root, not the Files tree"
            );
        }
    }

    #[gpui::test]
    fn palette_top_bar_and_keyboard_navigation_close_the_file_viewer(cx: &mut TestAppContext) {
        let state = workspace_state(cx, Route::Inbox);
        let (window, mut cx) = open_shell(cx, state.clone(), 1440.0, 900.0);

        open_file_viewer_in_shell(&state, &mut cx);
        window
            .update(&mut cx, |root, window, cx| {
                root.activate_command("nav-catalog", window, cx);
            })
            .expect("root view");
        cx.run_until_parked();
        cx.refresh().expect("refresh the test window");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, cx| state.read(cx).active_route()),
            Route::Catalog
        );
        assert!(!cx.update(|_window, cx| state.read(cx).file_viewer_open()));
        assert!(cx.debug_bounds("catalog-header").is_some());

        open_file_viewer_in_shell(&state, &mut cx);
        let settings = cx
            .debug_bounds("open-settings")
            .expect("top-bar Settings is laid out");
        cx.simulate_click(settings.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.refresh().expect("refresh the test window");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, cx| state.read(cx).active_route()),
            Route::Settings
        );
        assert!(!cx.update(|_window, cx| state.read(cx).file_viewer_open()));
        assert!(cx.debug_bounds("settings-header").is_some());
        assert!(window
            .update(&mut cx, |root, window, _cx| root
                .root_focus
                .is_focused(window))
            .expect("root view"));

        open_file_viewer_in_shell(&state, &mut cx);
        cx.simulate_keystrokes("g d");
        cx.run_until_parked();
        cx.refresh().expect("refresh the test window");
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, cx| state.read(cx).active_route()),
            Route::Changes
        );
        assert!(!cx.update(|_window, cx| state.read(cx).file_viewer_open()));
        assert!(cx.debug_bounds("diff-surface").is_some());
        assert!(window
            .update(&mut cx, |root, window, _cx| root
                .root_focus
                .is_focused(window))
            .expect("root view"));
    }

    #[gpui::test]
    fn close_and_escape_keep_file_viewer_focus_restoration(cx: &mut TestAppContext) {
        let state = workspace_state(cx, Route::Inbox);
        let (window, mut cx) = open_shell(cx, state.clone(), 1440.0, 900.0);
        let files_focused = |cx: &mut VisualTestContext| {
            window
                .update(cx, |root, window, cx| {
                    root.files.read(cx).tree_focused(window, cx)
                })
                .expect("root view")
        };

        open_file_viewer_in_shell(&state, &mut cx);
        cx.dispatch_action(FileViewerClose);
        cx.run_until_parked();
        assert!(!cx.update(|_window, cx| state.read(cx).file_viewer_open()));
        assert!(files_focused(&mut cx));

        open_file_viewer_in_shell(&state, &mut cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.update(|_window, cx| state.read(cx).file_viewer_open()));
        assert!(files_focused(&mut cx));
    }
}
