//! ratatui rendering: header tabs, per-tab content, and a connection status bar.

use std::collections::HashSet;

use favetto_core::Timestamp;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Bar, BarChart, Block, BorderType, Borders, Cell, Clear, List, ListItem, ListState, Paragraph,
    Row, Table, TableState, Wrap,
};
use ratatui::Frame;

use favetto_core::model::{
    AgentAuthMethodKind, AgentAuthState, AgentAuthStatus, AgentBackend, AgentCost, FailureKind,
    Task, TaskStatus, UsagePeriod,
};
use favetto_core::workflow::{WorkflowInspect, WorkflowState};

use super::app::{
    activity_cell, cost_cell, format_activity, repo_label, table_rows_area, task_display_name,
    task_repo, token_cell, App, AuthPrompt, CatalogRow, ClickAction, ClickRegion, ConfirmPrompt,
    ConnState, ElicitationPrompt, ElicitationStage, Form, LaunchFailure, ListGeometry, MenuAction,
    MenuEntry, Popup, ReplyPrompt, SessionOptionRowKind, SessionOptionsPopup, SessionPickerEntry,
    Tab, TaskPickerRow, TaskVarsForm, ThemeChoice, Wizard, WizardStep,
};
use super::text_buffer::TextBuffer;
use super::theme::{RaisedLevel, Theme};
use super::{feed::plan_lines, json, markdown};

pub fn draw(frame: &mut Frame, app: &mut App) {
    app.click_regions.clear();

    // Paint the themed base surface across the whole frame before any widget.
    let frame_area = frame.area();
    frame.buffer_mut().set_style(frame_area, app.theme.base());
    let theme = app.theme;

    // The tab bar and status line are optional chrome; a zero-height
    // constraint keeps the chunk indices stable when either is hidden.
    let header_height = if app.show_header { 2 } else { 0 };
    let footer_height = if app.show_footer { 1 } else { 0 };
    let chunks = Layout::vertical([
        Constraint::Length(header_height),
        Constraint::Min(0),
        Constraint::Length(footer_height),
    ])
    .split(frame.area());

    if app.show_header {
        // Record tab click regions from the same layout the bar renders with.
        for (tab, col_start, col_end) in tab_layout(&Tab::ALL, chunks[0].x, chunks[0].y) {
            app.click_regions.push(ClickRegion {
                row: chunks[0].y,
                col_start,
                col_end,
                action: ClickAction::Tab(tab),
            });
        }
        draw_tabs(frame, app, chunks[0]);
    }

    let tab = app.tab;
    match tab {
        Tab::Tasks => draw_tasks(frame, app, chunks[1], theme),
        Tab::Catalog => draw_catalog(frame, app, chunks[1], theme),
        Tab::Agent => draw_agent(frame, app, chunks[1], theme),
        Tab::Events => draw_events(frame, app, chunks[1], theme),
        Tab::Scheduler => draw_schedules(frame, app, chunks[1], theme),
        Tab::Notifications => draw_notifications(frame, app, chunks[1], theme),
        Tab::Usage => draw_usage(frame, app, chunks[1], theme),
    }

    if app.show_footer {
        draw_status(frame, app, chunks[2], theme);
    }

    if !matches!(app.popup, Popup::None) {
        draw_popup(frame, app);
    } else if app.leader_active() {
        draw_leader_hint(frame, app.theme);
    }
}

/// Compute the `(tab, first column, end column)` triplets for the tab bar. This
/// is the single source of truth for both rendering and click hit-testing.
fn tab_layout(tabs: &[Tab], x0: u16, _y0: u16) -> Vec<(Tab, u16, u16)> {
    let mut x = x0 + 1;
    let mut out = Vec::new();
    for tab in tabs {
        let width = tab.label().chars().count() as u16;
        out.push((*tab, x, x + width));
        x += width + 2;
    }
    out
}

/// Draw the tab bar: spaced labels, the active tab on a raised surface with a
/// `border.active` underline, inactive tabs muted.
fn draw_tabs(frame: &mut Frame, app: &App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let active_primary = app.theme.text.action.primary;
    let active_bg = app.theme.background.raised.high;
    let muted = app.theme.text.muted;
    let underline = app.theme.border.active;
    let regions = tab_layout(&Tab::ALL, area.x, area.y);
    let right = area.x.saturating_add(area.width);
    let buf = frame.buffer_mut();
    for (tab, start, end) in regions {
        let active = tab == app.tab;
        let style = if active {
            Style::default()
                .fg(active_primary)
                .bg(active_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(muted)
        };
        let max = right.saturating_sub(start) as usize;
        let label: String = tab.label().chars().take(max).collect();
        buf.set_string(start, area.y, &label, style);
        if active && area.height > 1 {
            let from = start.saturating_sub(1);
            let to = (end + 1).min(right);
            for x in from..to {
                if let Some(cell) = buf.cell_mut((x, area.y + 1)) {
                    cell.set_style(Style::default().bg(underline));
                }
            }
        }
    }
}

fn draw_popup(frame: &mut Frame, app: &mut App) {
    // Dim the whole frame behind every modal before drawing its panel.
    paint_scrim(frame, app.theme);

    // The runtime workflow inspector draws straight from `app` (it needs the
    // throbber and the full view), so handle it before borrowing `popup`.
    if matches!(&app.popup, Popup::WorkflowRuntime(_)) {
        draw_workflow_runtime(frame, app);
        return;
    }

    // The task-error popup renders from `app.tasks`, so copy the id out and
    // render it before `popup` is borrowed mutably below.
    if let Popup::TaskError { task_id } = &app.popup {
        let task_id = *task_id;
        let theme = app.theme;
        draw_task_error(frame, app, task_id, theme);
        return;
    }

    // Copy the theme and clone the throbber state before borrowing `popup`, so
    // the wizard can render a spinner without holding a borrow of `app`.
    let theme = app.theme;
    let state = app.throbber_state.clone();
    let workflow_dot = app.workflow_dot.clone();
    let workflow_path = app.workflow_path.clone();
    let workflow_lines = app.workflow_lines.clone();
    let workflow_note = app.workflow_note.clone();
    // The repo picker renders from the app's repo list, so compute its rows before
    // `popup` is borrowed mutably.
    if let Popup::RepoPicker { selected, filter } = &app.popup {
        let selected = *selected;
        let filter = filter.value().to_string();
        let entries = app.repo_picker_entries();
        draw_repo_picker(frame, &entries, selected, &filter, theme);
        return;
    }
    // The command palette renders from the filtered command list, so compute it
    // before `popup` is borrowed mutably.
    if let Popup::Menu { selected, filter } = &app.popup {
        let selected = *selected;
        let filter = filter.value().to_string();
        let entries = app.menu_entries();
        draw_menu(frame, &entries, selected, &filter, theme);
        return;
    }
    // The "Launch task" picker renders from the app's catalog, so compute its
    // grouped rows before `popup` is borrowed mutably.
    if let Popup::TaskPicker { selected, filter } = &app.popup {
        let selected = *selected;
        let filter = filter.value().to_string();
        let entries = app.task_picker_entries();
        draw_task_picker(frame, &entries, selected, &filter, theme);
        return;
    }
    // The result popup uses the app's derived launch-failure model to name the
    // full failed target and its succeeded parent, so compute it before `popup`
    // is borrowed mutably.
    if let Popup::TaskResult { task } = &app.popup {
        let launch = app.launch_failure_for(task.id);
        draw_task_result(frame, task, launch.as_ref(), theme);
        return;
    }
    if let Popup::Sessions {
        selected, filter, ..
    } = &app.popup
    {
        let selected = *selected;
        let filter = filter.value().to_string();
        let sessions = app.filtered_sessions();
        draw_sessions_picker(frame, selected, &sessions, &filter, theme);
        return;
    }
    match &mut app.popup {
        Popup::None => {}
        Popup::Menu { .. } => {}
        Popup::Form(form) => {
            draw_form(frame, form, theme);
        }
        Popup::Wizard(wizard) => {
            draw_wizard(frame, wizard, theme, &state);
        }
        Popup::TaskVars(form) => {
            draw_task_vars(frame, form, theme);
        }
        Popup::Help { scroll } => draw_help(frame, scroll, theme),
        Popup::Workflow { scroll, hscroll } => draw_workflow(
            frame,
            WorkflowOverlay {
                scroll,
                hscroll,
                lines: workflow_lines.as_deref(),
                note: workflow_note.as_deref(),
                dot: workflow_dot.as_deref(),
                path: workflow_path.as_deref(),
                theme,
            },
        ),
        // Handled above, before `popup` is borrowed.
        Popup::Sessions { .. } => {}
        Popup::SessionOptions(popup) => draw_session_options(frame, popup, theme),
        Popup::Reply(prompt) => draw_reply(frame, prompt, theme),
        Popup::Elicitation(prompt) => draw_elicitation(frame, prompt, theme),
        Popup::Auth(prompt) => draw_auth(frame, prompt, theme),
        Popup::Confirm(prompt) => {
            draw_confirm(frame, prompt, theme);
        }
        // Handled above, before `popup` is borrowed, so the full `App` is available.
        Popup::WorkflowRuntime(_) => {}
        // Handled above, before `popup` is borrowed, so the full `App` is available.
        Popup::TaskError { .. } => {}
        // Handled above, before `popup` is borrowed.
        Popup::TaskResult { .. } => {}
        Popup::ConfigError { path, errors } => draw_config_error(frame, path, errors, theme),
        // Handled above, before `popup` is borrowed.
        Popup::RepoPicker { .. } => {}
        // Handled above, before `popup` is borrowed.
        Popup::TaskPicker { .. } => {}
        Popup::ThemePicker {
            selected, entries, ..
        } => draw_theme_picker(frame, *selected, entries, theme),
    }
}

/// Paint the modal scrim across the whole frame.
fn paint_scrim(frame: &mut Frame, theme: Theme) {
    let area = frame.area();
    frame.buffer_mut().set_style(area, theme.scrim());
}

/// Paint the scrim, clear `rect`, and fill it with the modal raised surface.
/// Returns `rect` unchanged so callers can chain their panel render.
fn draw_dialog_shell(frame: &mut Frame, rect: Rect, theme: Theme) -> Rect {
    paint_scrim(frame, theme);
    frame.render_widget(Clear, rect);
    frame.buffer_mut().set_style(rect, theme.dialog_style());
    rect
}

/// Paint the scrim, clear `rect`, and fill it with the theme's raised *base*
/// surface. The command palette uses this instead of [`draw_dialog_shell`]: the
/// base rung reads as a lighter variant of the main background on every theme,
/// whereas `dialog_style()`'s max rung is a heavy grey on the dark themes and is
/// darker than the background on the light ones.
fn draw_surface_shell(frame: &mut Frame, rect: Rect, theme: Theme) -> Rect {
    paint_scrim(frame, theme);
    frame.render_widget(Clear, rect);
    frame.buffer_mut().set_style(rect, theme.surface_style());
    rect
}

/// A horizontally-centered rectangle of the given width (percent) and fixed height.
fn centered_rect(area: Rect, width_pct: u16, height: u16) -> Rect {
    let w = (area.width.saturating_mul(width_pct) / 100)
        .min(area.width.saturating_sub(4))
        .max(10);
    let h = height.min(area.height.saturating_sub(4));
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

/// Rendered height (rows) of `lines` wrapped at `width`, excluding any block.
fn wrapped_height(lines: &[Line<'_>], width: u16) -> u16 {
    Paragraph::new(lines.to_vec())
        .wrap(Wrap { trim: false })
        .line_count(width) as u16
}

/// Wrapped content row (0-based) of the logical line holding the cursor/selection.
fn focus_row(content: &[Line<'_>], focus_line: usize, width: u16) -> u16 {
    let split = focus_line.min(content.len());
    let before = wrapped_height(&content[..split], width);
    let own = if split < content.len() {
        wrapped_height(&content[split..=split], width)
    } else {
        0
    };
    before.saturating_add(own.saturating_sub(1))
}

/// Popup rect sized from the rendered content plus a docked footer, together with
/// the scroll offset that keeps `focus` (a wrapped row) visible.
fn scrolling_body_layout(
    area: Rect,
    width_pct: u16,
    content_height: u16,
    footer_height: u16,
    focus: u16,
) -> (Rect, u16) {
    let desired = content_height
        .saturating_add(footer_height)
        .saturating_add(2); // top + bottom border
    let rect = centered_rect(area, width_pct, desired);
    let inner_height = rect.height.saturating_sub(2);
    let viewport = inner_height.saturating_sub(footer_height);
    let max_scroll = content_height.saturating_sub(viewport);
    let scroll = if viewport == 0 || focus < viewport {
        0
    } else {
        focus
            .saturating_add(1)
            .saturating_sub(viewport)
            .min(max_scroll)
    };
    (rect, scroll)
}

/// Arguments for [`draw_growing_popup`], grouping the popup's content, geometry,
/// and theme so the render helper's signature stays small.
struct GrowingPopup {
    /// Outer frame area the popup is centered in.
    area: Rect,
    /// Popup width as a percentage of `area`.
    width_pct: u16,
    title: String,
    content: Vec<Line<'static>>,
    footer: Vec<Line<'static>>,
    focus_line: usize,
    theme: Theme,
}

/// Render a growing, scrolling popup whose footer stays docked, returning its
/// rect so callers/tests can inspect the geometry.
fn draw_growing_popup(frame: &mut Frame, popup: GrowingPopup) -> Rect {
    let GrowingPopup {
        area,
        width_pct,
        title,
        content,
        footer,
        focus_line,
        theme,
    } = popup;
    let inner_width = centered_rect(area, width_pct, 0).width.saturating_sub(2);
    let content_height = wrapped_height(&content, inner_width);
    let footer_height = wrapped_height(&footer, inner_width); // may wrap too
    let focus = focus_row(&content, focus_line, inner_width);
    let (rect, scroll) =
        scrolling_body_layout(area, width_pct, content_height, footer_height, focus);

    draw_dialog_shell(frame, rect, theme);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(title)
        .style(theme.dialog_style())
        .border_style(theme.focused());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    // Content scrolls; footer is a separate, docked row block.
    let chunks =
        Layout::vertical([Constraint::Min(0), Constraint::Length(footer_height)]).split(inner);
    frame.render_widget(
        Paragraph::new(content)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        chunks[0],
    );
    frame.render_widget(Paragraph::new(footer).wrap(Wrap { trim: false }), chunks[1]);
    rect
}

/// A text buffer line split around the caret, for rendering.
struct DisplayLine {
    /// Text before the caret (the whole line when the caret is elsewhere).
    before: String,
    /// Text after the caret (empty when the caret is elsewhere).
    after: String,
    /// Whether the caret is on this line.
    caret: bool,
}

/// Split `buf` into displayable lines, marking the caret's line and the text on
/// each side of the caret within it. Always returns at least one line.
fn display_lines(buf: &TextBuffer) -> Vec<DisplayLine> {
    let value = buf.value();
    let caret = buf.caret();
    let caret_line = value[..caret].matches('\n').count();
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (idx, segment) in value.split('\n').enumerate() {
        if idx == caret_line {
            let col = caret - start;
            lines.push(DisplayLine {
                before: segment[..col].to_string(),
                after: segment[col..].to_string(),
                caret: true,
            });
        } else {
            lines.push(DisplayLine {
                before: segment.to_string(),
                after: String::new(),
                caret: false,
            });
        }
        start += segment.len() + 1;
    }
    lines
}

/// Append the caret-annotated text of a single-line `buf` to `spans`, rendering
/// the caret between the text before and after it. Extra lines are ignored.
fn push_caret_line(spans: &mut Vec<Span<'static>>, buf: &TextBuffer, caret: Style) {
    if let Some(line) = display_lines(buf).into_iter().next() {
        spans.push(Span::raw(line.before));
        if line.caret {
            spans.push(Span::styled("█", caret));
        }
        spans.push(Span::raw(line.after));
    }
}

/// Draw the Ctrl+P command palette: a borderless vertical panel with a bold
/// `Commands` title and a muted `esc` hint on the right, an inline full-text
/// search, and the grouped command list (section headers are not selectable).
/// The panel is painted with the theme's raised base surface and inset by a
/// 2×1 margin, the title, headers, and commands share one left column, each
/// command carries a right-aligned `Ctrl+X` shortcut, and exactly one blank row
/// separates consecutive sections.
fn draw_menu(
    frame: &mut Frame,
    entries: &[MenuEntry],
    selected: usize,
    filter: &str,
    theme: Theme,
) {
    let area = frame.area();
    // One blank row before every header but the first. Derived at render time so
    // the selection index (which points into `entries`) is unaffected.
    let spacers = entries
        .iter()
        .enumerate()
        .filter(|(i, entry)| *i > 0 && matches!(entry, MenuEntry::Header(_)))
        .count();
    // One row each for the title, the search, a blank gap, and the top/bottom
    // padding rows, then the entries and spacers.
    let height = (entries.len() + spacers + 5) as u16;
    let rect = centered_rect(area, 30, height);
    draw_surface_shell(frame, rect, theme);
    let inner = rect.inner(Margin::new(2, 1));

    let chunks = Layout::vertical([
        Constraint::Length(1), // title
        Constraint::Length(1), // search
        Constraint::Length(1), // gap below the search
        Constraint::Min(0),    // command list
    ])
    .split(inner);

    // The title row: bold `Commands` left, muted `esc` right.
    let gap = (inner.width as usize).saturating_sub("Commands".len() + "esc".len() + 2);
    let title = Paragraph::new(Line::from(vec![
        Span::styled(" Commands", Style::default().add_modifier(Modifier::BOLD)),
        Span::raw(" ".repeat(gap)),
        Span::styled("esc ", theme.disabled()),
    ]))
    .style(theme.surface_style());
    frame.render_widget(title, chunks[0]);

    // Inline full-text search, directly under the title.
    let search = Paragraph::new(Line::from(vec![
        Span::styled(" search: ", theme.block(true)),
        Span::raw(filter.to_string()),
        Span::styled("█", theme.selected()),
    ]))
    .style(theme.surface_style());
    frame.render_widget(search, chunks[1]);

    let list = if entries.is_empty() {
        List::new(vec![ListItem::new(Line::from(Span::styled(
            " no matching commands",
            theme.disabled(),
        )))])
    } else {
        let mut items = Vec::with_capacity(entries.len() + spacers);
        for (i, entry) in entries.iter().enumerate() {
            // A blank row sets each section apart from the one above it.
            if i > 0 && matches!(entry, MenuEntry::Header(_)) {
                items.push(ListItem::new(Line::from("")));
            }
            let style = if !entry.selectable() {
                Style::default().add_modifier(Modifier::BOLD)
            } else if i == selected {
                theme.selected()
            } else {
                Style::default()
            };
            items.push(menu_list_item(entry, style, inner.width));
        }
        List::new(items)
    };
    frame.render_widget(list, chunks[3]);
}

/// Build one palette row as a single line. Headers render their bold label;
/// commands render the label with the `Ctrl+X` shortcut pushed to the rightmost
/// column of `width`.
fn menu_list_item(entry: &MenuEntry, style: Style, width: u16) -> ListItem<'static> {
    let label = format!(" {}", entry.label());
    match entry {
        MenuEntry::Header(_) => ListItem::new(Line::from(Span::styled(label, style))),
        MenuEntry::Action(action) => {
            let shortcut = format!("{} ", action.shortcut());
            let gap =
                (width as usize).saturating_sub(label.chars().count() + shortcut.chars().count());
            ListItem::new(Line::from(vec![
                Span::styled(label, style),
                Span::styled(" ".repeat(gap), style),
                Span::styled(shortcut, style),
            ]))
        }
    }
}

/// Draw the Ctrl+P "Launch task" picker: a palette-styled panel (bold title,
/// muted `esc` hint, inline search) listing catalog tasks grouped under `Global`
/// and per-repo headers.
fn draw_task_picker(
    frame: &mut Frame,
    rows: &[TaskPickerRow],
    selected: usize,
    filter: &str,
    theme: Theme,
) {
    let area = frame.area();
    // One blank row before every group header but the first, derived at render
    // time so the selection index (which points into `rows`) is unaffected.
    let spacers = rows
        .iter()
        .enumerate()
        .filter(|(i, row)| *i > 0 && matches!(row, TaskPickerRow::Header(_)))
        .count();
    let height = (rows.len() + spacers + 2) as u16;
    let rect = centered_rect(area, 60, height);
    draw_dialog_shell(frame, rect, theme);

    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(rect);

    // The title row: bold `Launch task` left, muted `esc` right.
    let heading = "Launch task";
    let gap = (rect.width as usize).saturating_sub(heading.len() + "esc".len() + 2);
    let title = Paragraph::new(Line::from(vec![
        Span::styled(
            format!(" {heading}"),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(" ".repeat(gap)),
        Span::styled("esc ", theme.disabled()),
    ]))
    .style(theme.dialog_style());
    frame.render_widget(title, chunks[0]);

    // Inline full-text search, directly under the title.
    let search = Paragraph::new(Line::from(vec![
        Span::styled(" search: ", theme.block(true)),
        Span::raw(filter.to_string()),
        Span::styled("█", theme.selected()),
    ]))
    .style(theme.dialog_style());
    frame.render_widget(search, chunks[1]);

    let list = if rows.is_empty() {
        List::new(vec![ListItem::new(Line::from(Span::styled(
            " no matching tasks",
            theme.disabled(),
        )))])
    } else {
        let mut items = Vec::with_capacity(rows.len() + spacers);
        for (i, row) in rows.iter().enumerate() {
            if i > 0 && matches!(row, TaskPickerRow::Header(_)) {
                items.push(ListItem::new(Line::from("")));
            }
            let style = if !row.selectable() {
                Style::default().add_modifier(Modifier::BOLD)
            } else if i == selected {
                theme.selected()
            } else {
                Style::default()
            };
            items.push(ListItem::new(Line::from(Span::styled(
                format!(" {}", row.label()),
                style,
            ))));
        }
        List::new(items)
    };
    frame.render_widget(list, chunks[2]);
}

/// Dim the active view and show the which-key style Ctrl+X leader hint: every
/// palette command with the key that runs it.
fn draw_leader_hint(frame: &mut Frame, theme: Theme) {
    let area = frame.area();
    let rows: Vec<Line<'static>> = MenuAction::ALL
        .iter()
        .map(|action| {
            Line::from(vec![
                Span::styled(format!(" {:>2}  ", action.leader_key()), theme.selected()),
                Span::raw(action.label()),
            ])
        })
        .collect();
    let height = (rows.len() as u16).saturating_add(2);
    let rect = centered_rect(area, 50, height);
    draw_dialog_shell(frame, rect, theme);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(" Shortcuts · Ctrl+X ")
        .style(theme.dialog_style())
        .border_style(theme.focused());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(Paragraph::new(rows), inner);
}

/// Draw the Ctrl+S session-options picker. Every row shows the current value;
/// select and mode rows advertise the arrows, and read-only rows are visibly
/// muted so they cannot be mistaken for a supported change.
fn draw_session_options(frame: &mut Frame, popup: &SessionOptionsPopup, theme: Theme) {
    let area = frame.area();
    let height = (popup.rows.len() as u16)
        .saturating_add(2)
        .min(area.height.saturating_sub(2))
        .max(3);
    let rect = centered_rect(area, 76, height);

    let items: Vec<ListItem> = popup
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let selected = index == popup.selected;
            let row_style = if selected {
                theme.selected()
            } else {
                Style::default()
            };
            let (value, value_style) = match row.kind {
                SessionOptionRowKind::ReadOnly => {
                    (row.display(), Style::default().fg(theme.muted()))
                }
                _ => (
                    format!("◀ {} ▶", row.display()),
                    Style::default().fg(theme.accent()),
                ),
            };
            let mut spans = vec![
                Span::styled(format!(" {:<18}", row.label), row_style),
                Span::styled(value, row_style.patch(value_style)),
            ];
            if let Some(detail) = &row.detail {
                if matches!(row.kind, SessionOptionRowKind::ReadOnly) {
                    spans.push(Span::styled(
                        format!(" · {}", truncate_ellipsis(detail, 42)),
                        Style::default().fg(theme.muted()),
                    ));
                }
            }
            ListItem::new(Line::from(spans))
        })
        .collect();

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(" Ctrl+S — Session options ")
                .style(theme.dialog_style())
                .border_style(theme.focused()),
        )
        .highlight_style(Style::default().add_modifier(Modifier::BOLD));
    draw_dialog_shell(frame, rect, theme);
    frame.render_widget(list, rect);
}

/// Draw the Ctrl+O session picker: one row per live/retained agent session,
/// labelled with its agent, state, and task, so concurrent runs can be told apart.
fn draw_sessions_picker(
    frame: &mut Frame,
    selected: usize,
    sessions: &[SessionPickerEntry],
    filter: &str,
    theme: Theme,
) {
    let area = frame.area();
    let rect = centered_rect(area, 70, (sessions.len() as u16).saturating_add(4));

    let items: Vec<ListItem> = sessions
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let style = if i == selected {
                theme.selected()
            } else {
                Style::default()
            };
            let label = s.title.as_deref().unwrap_or_else(|| {
                if s.id.is_empty() {
                    "untitled session"
                } else {
                    &s.id
                }
            });
            let mut detail = format!(" · {}", s.agent);
            if let Some(cwd) = &s.cwd {
                detail.push_str(&format!(
                    " · {}",
                    truncate_ellipsis(&cwd.display().to_string(), 44)
                ));
            }
            detail.push_str(&format!(" · {}", s.state_label()));
            if s.headless {
                detail.push_str(" · headless");
            }
            if let Some(activity) = &s.activity {
                detail.push_str(&format!(" · {}", format_activity(activity)));
            }
            if let Some(usage) = &s.usage {
                if !usage.is_empty() {
                    detail.push_str(&format!(" · {}", token_cell(Some(usage))));
                }
                if usage.reported_cost().is_some() {
                    detail.push_str(&format!(" · {}", cost_cell(Some(usage))));
                }
            }
            if let Some(reason) = &s.detail {
                detail.push_str(&format!(" · {}", truncate_ellipsis(reason, 52)));
            }
            ListItem::new(Line::from(Span::styled(
                format!(" {label}{detail} "),
                style,
            )))
        })
        .collect();

    let title = if filter.is_empty() {
        " Ctrl+O — Agent sessions · type to filter · Ctrl+D delete provider ".to_string()
    } else {
        format!(" Ctrl+O — Agent sessions · filter: {filter} ")
    };
    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(title)
                .style(theme.dialog_style())
                .border_style(theme.focused()),
        )
        .highlight_style(Style::default().add_modifier(Modifier::BOLD));
    draw_dialog_shell(frame, rect, theme);
    let mut state = ListState::default().with_selected(Some(selected));
    frame.render_stateful_widget(list, rect, &mut state);
}

/// Draw the Ctrl+P "Switch repo" picker: a live search input plus the filtered
/// repo list (with a leading `global` row).
fn draw_repo_picker(
    frame: &mut Frame,
    entries: &[(Option<String>, String)],
    selected: usize,
    filter: &str,
    theme: Theme,
) {
    let area = frame.area();
    let height = (entries.len() as u16).saturating_add(4);
    let rect = centered_rect(area, 70, height);
    draw_dialog_shell(frame, rect, theme);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(" Ctrl+P — Switch repo ")
        .style(theme.dialog_style())
        .border_style(theme.focused());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let chunks = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(inner);
    let search = Paragraph::new(Line::from(vec![
        Span::styled("filter: ", theme.block(true)),
        Span::raw(filter.to_string()),
        Span::styled("█", theme.selected()),
    ]))
    .style(theme.base());
    frame.render_widget(search, chunks[0]);

    let items: Vec<ListItem> = entries
        .iter()
        .enumerate()
        .map(|(i, (_, label))| {
            let style = if i == selected {
                theme.selected()
            } else {
                Style::default()
            };
            ListItem::new(Line::from(Span::styled(format!(" {label} "), style)))
        })
        .collect();
    let list = List::new(items).highlight_style(Style::default().add_modifier(Modifier::BOLD));
    frame.render_widget(list, chunks[1]);
}

/// Draw the Ctrl+P "Change theme" picker: a header-separated list of themes and
/// modes. The highlighted choice is previewed live by the input handler.
fn draw_theme_picker(frame: &mut Frame, selected: usize, entries: &[ThemeChoice], theme: Theme) {
    let area = frame.area();
    let rect = centered_rect(area, 50, (entries.len() as u16).saturating_add(2));

    let items: Vec<ListItem> = entries
        .iter()
        .enumerate()
        .map(|(i, entry)| match entry {
            ThemeChoice::Header(label) => ListItem::new(Line::from(Span::styled(
                format!(" {label} "),
                theme.muted_style().add_modifier(Modifier::BOLD),
            ))),
            ThemeChoice::Choice { label, .. } => {
                let style = if i == selected {
                    theme.selected()
                } else {
                    Style::default()
                };
                ListItem::new(Line::from(Span::styled(format!("  {label} "), style)))
            }
        })
        .collect();

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(" Ctrl+P — Theme ")
                .style(theme.dialog_style())
                .border_style(theme.focused()),
        )
        .highlight_style(Style::default().add_modifier(Modifier::BOLD));
    draw_dialog_shell(frame, rect, theme);
    frame.render_widget(list, rect);
}

/// Draw the Ctrl+R reply popup: the precise prompt from the agent's state
/// channel, its selectable options (or a free-form input), and the send keys.
fn draw_reply(frame: &mut Frame, prompt: &ReplyPrompt, theme: Theme) {
    let area = frame.area();
    let mut content: Vec<Line<'static>> = Vec::new();
    content.push(Line::from(Span::styled(
        format!("Agent is waiting on {}", short_str(&prompt.session_id)),
        Style::default().fg(theme.muted()),
    )));
    content.push(Line::from(""));
    for line in prompt.request.message.lines() {
        content.push(Line::from(line.to_string()));
    }
    content.push(Line::from(""));
    if prompt.has_options() {
        for (i, option) in prompt.request.options.iter().enumerate() {
            let style = if i == prompt.selected {
                theme.selected()
            } else {
                Style::default()
            };
            content.push(Line::from(Span::styled(format!("  {option} "), style)));
        }
    } else {
        let mut spans = vec![Span::styled("> ", Style::default().fg(theme.accent()))];
        push_caret_line(
            &mut spans,
            &prompt.input,
            Style::default().fg(theme.accent()),
        );
        content.push(Line::from(spans));
    }

    let footer = vec![Line::from(Span::styled(
        if prompt.has_options() {
            "↑/↓ select · Enter send · Esc cancel"
        } else {
            "type answer · Enter send · Esc cancel"
        },
        Style::default().fg(theme.muted()),
    ))];

    draw_growing_popup(
        frame,
        GrowingPopup {
            area,
            width_pct: 60,
            title: " Ctrl+R — reply ".to_string(),
            content,
            footer,
            focus_line: 0,
            theme,
        },
    );
}

/// Draw the Ctrl+R ACP form: agent identity, the request message, editable
/// fields, then a review screen with explicit submit/decline/cancel actions.
fn draw_elicitation(frame: &mut Frame, prompt: &ElicitationPrompt, theme: Theme) {
    let area = frame.area();
    let mut content: Vec<Line<'static>> = Vec::new();
    content.push(Line::from(Span::styled(
        format!(
            "requested by {} · session {}",
            prompt.request.agent,
            short_str(&prompt.session_id)
        ),
        Style::default().fg(theme.muted()),
    )));
    content.push(Line::from(""));
    for line in prompt.request.message.lines() {
        content.push(Line::from(line.to_string()));
    }
    if let Some(title) = &prompt.request.form.title {
        content.push(Line::from(Span::styled(
            title.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        )));
    }
    if let Some(description) = &prompt.request.form.description {
        content.push(Line::from(Span::styled(
            description.clone(),
            Style::default().fg(theme.muted()),
        )));
    }
    content.push(Line::from(""));

    match prompt.stage {
        ElicitationStage::Editing => {
            for (index, field) in prompt.fields().iter().enumerate() {
                let label = ElicitationPrompt::field_label(field);
                let required = if field.required { " *" } else { "" };
                let style = if index == prompt.current {
                    theme.selected()
                } else {
                    Style::default()
                };
                content.push(Line::from(Span::styled(
                    format!("{label}{required}"),
                    style.add_modifier(Modifier::BOLD),
                )));
                if let Some(description) = &field.description {
                    content.push(Line::from(Span::styled(
                        format!("  {description}"),
                        Style::default().fg(theme.muted()),
                    )));
                }
                let marker = if index == prompt.current { "> " } else { "  " };
                content.push(Line::from(Span::styled(
                    format!("{marker}[{}]", prompt.display_value(index)),
                    style,
                )));
            }
        }
        ElicitationStage::Review => {
            content.push(Line::from(Span::styled(
                "Review before sending",
                Style::default().add_modifier(Modifier::BOLD),
            )));
            for (index, field) in prompt.fields().iter().enumerate() {
                content.push(Line::from(format!(
                    "{}: {}",
                    ElicitationPrompt::field_label(field),
                    prompt.display_value(index)
                )));
            }
            content.push(Line::from(""));
            for (index, label) in ["Submit", "Decline", "Cancel"].iter().enumerate() {
                let style = if index == prompt.review_selected {
                    theme.selected()
                } else {
                    Style::default()
                };
                content.push(Line::from(Span::styled(format!("  {label} "), style)));
            }
        }
    }
    if let Some(error) = &prompt.error {
        content.push(Line::from(""));
        content.push(Line::from(Span::styled(
            error.clone(),
            Style::default().fg(theme.danger()),
        )));
    }

    let footer = vec![Line::from(Span::styled(
        match prompt.stage {
            ElicitationStage::Editing => {
                "Tab/↑/↓ field · ←/→ enum/bool · Enter review · Esc cancel"
            }
            ElicitationStage::Review => "Enter submit · d decline · e edit · Esc cancel",
        },
        Style::default().fg(theme.muted()),
    ))];

    draw_growing_popup(
        frame,
        GrowingPopup {
            area,
            width_pct: 70,
            title: " Ctrl+R — form ".to_string(),
            content,
            footer,
            focus_line: 0,
            theme,
        },
    );
}

/// Draw the Ctrl+A sign-in chooser. Only methods the daemon can perform are
/// listed; selecting one sends its id, never a credential. A terminal method is
/// never offered here (the daemon would reject it).
fn draw_auth(frame: &mut Frame, prompt: &AuthPrompt, theme: Theme) {
    let area = frame.area();
    let mut content: Vec<Line<'static>> = Vec::new();
    content.push(Line::from(Span::styled(
        format!("Agent sign-in for {}", short_str(&prompt.session_id)),
        Style::default().fg(theme.muted()),
    )));
    content.push(Line::from(""));
    for (index, method) in prompt.methods.iter().enumerate() {
        let style = if index == prompt.selected {
            theme.selected()
        } else {
            Style::default()
        };
        content.push(Line::from(Span::styled(
            format!("  {} ", method.name),
            style,
        )));
        if let Some(description) = &method.description {
            content.push(Line::from(Span::styled(
                format!("    {description}"),
                Style::default().fg(theme.muted()),
            )));
        }
    }
    if prompt.logout {
        let index = prompt.methods.len();
        let style = if index == prompt.selected {
            theme.selected()
        } else {
            Style::default()
        };
        content.push(Line::from(Span::styled("  Sign out ", style)));
    }
    if prompt.methods.is_empty() {
        content.push(Line::from(Span::styled(
            "This agent did not advertise an agent-handled sign-in method.",
            Style::default().fg(theme.warning()),
        )));
    }

    let footer = vec![Line::from(Span::styled(
        "↑/↓ select · Enter continue · Esc cancel",
        Style::default().fg(theme.muted()),
    ))];

    draw_growing_popup(
        frame,
        GrowingPopup {
            area,
            width_pct: 60,
            title: " Ctrl+A — agent sign-in ".to_string(),
            content,
            footer,
            focus_line: 0,
            theme,
        },
    );
}

/// Draw the confirmation gate shown before `tasks.cancel`, `tasks.retry`, and
/// `workflow.cancel`. It only presents an intent already decided by the app; the
/// RPC runs on confirm and the daemon's `task.updated` push updates the row.
fn draw_confirm(frame: &mut Frame, prompt: &ConfirmPrompt, theme: Theme) {
    let area = frame.area();
    let content: Vec<Line<'static>> = prompt
        .message
        .iter()
        .map(|line| Line::from(line.clone()))
        .collect();
    let footer = vec![Line::from(Span::styled(
        "Enter/y confirm · Esc/n cancel",
        Style::default().fg(theme.muted()),
    ))];

    draw_growing_popup(
        frame,
        GrowingPopup {
            area,
            width_pct: 60,
            title: prompt.title.to_string(),
            content,
            footer,
            focus_line: 0,
            theme,
        },
    );
}

/// Draw the `x` popup: the selected task's error in full, using the same typed
/// `[kind] message (retryability)` formatting as the old inline ERROR cell.
fn draw_task_error(frame: &mut Frame, app: &App, task_id: uuid::Uuid, theme: Theme) {
    let mut content: Vec<Line<'static>> = Vec::new();
    match app.tasks.iter().find(|t| t.id == task_id) {
        Some(task) => {
            content.push(Line::from(Span::styled(
                format!("{} · {}", short_id(&task.id), task_display_name(&task.name)),
                theme.title(),
            )));
            content.push(Line::from(""));
            let line = error_cell(task, theme);
            if line.spans.is_empty() {
                content.push(Line::from(Span::styled(
                    "(no error recorded)",
                    Style::default().fg(theme.muted()),
                )));
            } else {
                content.push(line);
            }
        }
        None => content.push(Line::from(Span::styled(
            "the task is no longer in the list",
            Style::default().fg(theme.muted()),
        ))),
    }
    let footer = vec![Line::from(Span::styled(
        "Esc / x close",
        Style::default().fg(theme.muted()),
    ))];
    draw_growing_popup(
        frame,
        GrowingPopup {
            area: frame.area(),
            width_pct: 70,
            title: " Task error ".to_string(),
            content,
            footer,
            focus_line: 0,
            theme,
        },
    );
}

/// Draw the action-task result popup: the run's status plus the executor's
/// durable one-line `envelope.summary`, fetched through `tasks.get`.
fn draw_task_result(frame: &mut Frame, task: &Task, launch: Option<&LaunchFailure>, theme: Theme) {
    let mut content: Vec<Line<'static>> = Vec::new();
    content.push(Line::from(Span::styled(
        format!("{} · {}", short_id(&task.id), task_display_name(&task.name)),
        theme.title(),
    )));
    if task_repo(&task.name).is_some() {
        content.push(Line::from(vec![
            Span::styled("target: ", theme.muted_style()),
            Span::raw(task.name.clone()),
        ]));
    }
    content.push(Line::from(vec![
        Span::styled("status: ", theme.muted_style()),
        Span::styled(
            task.status.as_str().to_string(),
            Style::default().fg(theme.semantic(task.status)),
        ),
    ]));
    if let Some(launch) = launch {
        content.push(Line::from(""));
        content.push(Line::from(Span::styled(
            "Launch failure",
            Style::default()
                .fg(theme.danger())
                .add_modifier(Modifier::BOLD),
        )));
        content.push(Line::from(vec![
            Span::styled("target: ", theme.muted_style()),
            Span::styled(launch.target.clone(), Style::default().fg(theme.danger())),
        ]));
        content.push(Line::from(vec![
            Span::styled("reason: ", theme.muted_style()),
            Span::raw(launch.reason.clone()),
        ]));
        content.push(Line::from(vec![
            Span::styled("spawned by: ", theme.muted_style()),
            Span::raw(format!("{} (succeeded)", launch.parent)),
        ]));
        content.push(Line::from(Span::styled(
            "The parent succeeded, but this spawned work did not start.",
            Style::default().fg(theme.muted()),
        )));
    }
    content.push(Line::from(""));
    content.push(Line::from(Span::styled("Summary", theme.muted_style())));
    match envelope_summary(task) {
        Some(summary) => content.push(Line::from(Span::raw(summary.to_string()))),
        None => content.push(Line::from(Span::styled(
            "(no summary recorded)",
            Style::default().fg(theme.muted()),
        ))),
    }
    if let Some(error) = task.error.as_deref().filter(|e| !e.is_empty()) {
        content.push(Line::from(""));
        content.push(Line::from(Span::styled("Error", theme.muted_style())));
        content.push(Line::from(Span::styled(
            error.to_string(),
            theme.destructive(),
        )));
    }
    let footer = vec![Line::from(Span::styled(
        "Esc / Enter close",
        Style::default().fg(theme.muted()),
    ))];
    draw_growing_popup(
        frame,
        GrowingPopup {
            area: frame.area(),
            width_pct: 70,
            title: " Action result ".to_string(),
            content,
            footer,
            focus_line: 0,
            theme,
        },
    );
}

/// Draw the startup config-validation failure: the daemon's config path and the
/// parse error(s), reusing the growing popup shell.
fn draw_config_error(frame: &mut Frame, path: &str, errors: &[String], theme: Theme) {
    let mut content: Vec<Line<'static>> = vec![
        Line::from(Span::styled(
            "The daemon could not parse its config file:",
            Style::default().fg(theme.muted()),
        )),
        Line::from(Span::raw(path.to_string())),
        Line::from(""),
    ];
    for error in errors {
        content.push(Line::from(Span::styled(error.clone(), theme.destructive())));
    }
    let footer = vec![Line::from(Span::styled(
        "Esc / Enter close",
        Style::default().fg(theme.muted()),
    ))];
    draw_growing_popup(
        frame,
        GrowingPopup {
            area: frame.area(),
            width_pct: 70,
            title: " Invalid config ".to_string(),
            content,
            footer,
            focus_line: 0,
            theme,
        },
    );
}

/// The executor's one-line result summary, stored at `output.envelope.summary`
/// for both agent and action runs. `None` when absent, blank, or not a string.
fn envelope_summary(task: &Task) -> Option<&str> {
    task.output
        .as_ref()?
        .get("envelope")?
        .get("summary")?
        .as_str()
        .filter(|s| !s.trim().is_empty())
}

fn draw_form(frame: &mut Frame, form: &Form, theme: Theme) -> Rect {
    let area = frame.area();

    let mut content: Vec<Line<'static>> = Vec::new();
    content.push(Line::from(Span::styled(form.title, theme.title())));
    content.push(Line::from(""));
    let mut focus_line = 0usize;
    for (i, field) in form.fields.iter().enumerate() {
        if i < form.current {
            content.push(Line::from(Span::styled(
                format!("  ✓ {field}: {}", form.values[i]),
                Style::default().fg(theme.success()),
            )));
        } else if i == form.current {
            focus_line = content.len();
            let mut spans = vec![Span::styled(
                format!("> {field}: "),
                Style::default()
                    .fg(theme.accent())
                    .add_modifier(Modifier::BOLD),
            )];
            push_caret_line(&mut spans, &form.input, Style::default().fg(theme.accent()));
            content.push(Line::from(spans));
        } else {
            content.push(Line::from(format!("  {field}")));
        }
    }

    let footer = vec![
        Line::from(""),
        Line::from(Span::styled(
            " Enter: next · Esc: cancel ",
            Style::default().fg(theme.muted()),
        )),
    ];

    draw_growing_popup(
        frame,
        GrowingPopup {
            area,
            width_pct: 70,
            title: " Step-by-step form ".to_string(),
            content,
            footer,
            focus_line,
            theme,
        },
    )
}

/// Number of list rows the wizard shows at once.
const WIZARD_VISIBLE: usize = 12;

fn draw_wizard(
    frame: &mut Frame,
    wizard: &Wizard,
    theme: Theme,
    state: &throbber_widgets_tui::ThrobberState,
) -> Rect {
    let area = frame.area();

    let mut content: Vec<Line<'static>> = Vec::new();
    content.push(Line::from(Span::styled(wizard.step.title(), theme.title())));
    content.push(Line::from(""));
    let mut focus_line = 0usize;

    if wizard.step == WizardStep::Dir {
        focus_line = content.len();
        let mut spans = vec![Span::styled(
            "> Directory: ",
            Style::default().fg(theme.accent()),
        )];
        push_caret_line(&mut spans, &wizard.dir, Style::default().fg(theme.accent()));
        content.push(Line::from(spans));
    } else if wizard.loading {
        content.push(Line::from(vec![
            throbber_span(theme, state),
            Span::styled("loading…", Style::default().fg(theme.muted())),
        ]));
    } else {
        let start = wizard.selected.saturating_sub(WIZARD_VISIBLE - 1);
        for (idx, (label, value)) in wizard
            .choices
            .iter()
            .enumerate()
            .skip(start)
            .take(WIZARD_VISIBLE)
        {
            let unavailable =
                wizard.step == WizardStep::Agent && wizard.available.get(value) == Some(&false);
            let label = if unavailable {
                format!("{label} (not installed)")
            } else {
                label.clone()
            };
            let style = if unavailable {
                theme.disabled()
            } else if idx == wizard.selected {
                theme.selected()
            } else {
                Style::default()
            };
            if idx == wizard.selected {
                focus_line = content.len();
            }
            content.push(Line::from(Span::styled(format!(" {label} "), style)));
        }
        if wizard.choices.is_empty() {
            content.push(Line::from(Span::styled(
                "(nothing available)",
                Style::default().fg(theme.muted()),
            )));
        }
    }

    if let Some(err) = &wizard.error {
        content.push(Line::from(Span::styled(
            err.clone(),
            Style::default().fg(theme.danger()),
        )));
    }

    let footer = vec![
        Line::from(""),
        Line::from(Span::styled(
            " ↑/↓ select · Enter: next · Esc: cancel ",
            Style::default().fg(theme.muted()),
        )),
    ];

    draw_growing_popup(
        frame,
        GrowingPopup {
            area,
            width_pct: 70,
            title: " New one-shot task ".to_string(),
            content,
            footer,
            focus_line,
            theme,
        },
    )
}

fn draw_task_vars(frame: &mut Frame, form: &TaskVarsForm, theme: Theme) -> Rect {
    let area = frame.area();

    let mut content: Vec<Line<'static>> = Vec::new();
    content.push(Line::from(Span::styled(
        format!(" Task input · {} ", form.task),
        theme.title(),
    )));
    content.push(Line::from(""));

    let mut focus_line = 0usize;
    for (i, var) in form.vars.iter().enumerate() {
        let current = i == form.current;
        let label = format!("{}{}: ", if current { "> " } else { "  " }, var.prompt);
        let label_style = if current {
            Style::default()
                .fg(theme.accent())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };

        if let Some(choices) = &var.choices {
            if current {
                focus_line = content.len();
            }
            content.push(Line::from(Span::styled(label, label_style)));
            let selected = form.choice_selected.get(i).copied().unwrap_or(0);
            for (j, choice) in choices.iter().enumerate() {
                let style = if j == selected {
                    theme.selected()
                } else {
                    Style::default()
                };
                content.push(Line::from(Span::styled(format!("    {choice}"), style)));
            }
            continue;
        }

        let empty = TextBuffer::default();
        let buf = form.values.get(i).unwrap_or(&empty);
        let lines = display_lines(buf);
        for (k, line) in lines.iter().enumerate() {
            if current && line.caret {
                focus_line = content.len();
            }
            let mut spans: Vec<Span> = Vec::new();
            if k == 0 {
                spans.push(Span::styled(label.clone(), label_style));
            } else {
                spans.push(Span::raw("    "));
            }
            if buf.is_empty() && !current && lines.len() == 1 {
                spans.push(Span::styled("(empty)", Style::default().fg(theme.muted())));
            } else {
                spans.push(Span::raw(line.before.clone()));
                if current && line.caret {
                    spans.push(Span::styled("█", Style::default().fg(theme.accent())));
                }
                spans.push(Span::raw(line.after.clone()));
            }
            content.push(Line::from(spans));
        }
    }

    if form.show_overrides {
        content.push(Line::from(""));
        content.push(Line::from(Span::styled(
            " Launch overrides ",
            theme.title(),
        )));
        for (offset, (label, buffer)) in [
            ("Agent", &form.agent),
            ("Provider", &form.provider),
            ("Model", &form.model),
        ]
        .into_iter()
        .enumerate()
        {
            let index = form.vars.len() + offset;
            let current = index == form.current;
            let label = format!("{}{}: ", if current { "> " } else { "  " }, label);
            let label_style = if current {
                Style::default()
                    .fg(theme.accent())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let lines = display_lines(buffer);
            for (k, line) in lines.iter().enumerate() {
                if current && line.caret {
                    focus_line = content.len();
                }
                let mut spans: Vec<Span> = Vec::new();
                if k == 0 {
                    spans.push(Span::styled(label.clone(), label_style));
                } else {
                    spans.push(Span::raw("    "));
                }
                if buffer.is_empty() && !current && lines.len() == 1 {
                    spans.push(Span::styled(
                        "(definition default)",
                        Style::default().fg(theme.muted()),
                    ));
                } else {
                    spans.push(Span::raw(line.before.clone()));
                    if current && line.caret {
                        spans.push(Span::styled("█", Style::default().fg(theme.accent())));
                    }
                    spans.push(Span::raw(line.after.clone()));
                }
                content.push(Line::from(spans));
            }
        }
    }

    if let Some(err) = &form.error {
        content.push(Line::from(Span::styled(
            err.clone(),
            Style::default().fg(theme.danger()),
        )));
    }

    let footer = vec![
        Line::from(""),
        Line::from(Span::styled(
            " Tab/↑↓ move · Enter next · Ctrl+Enter submit · Esc cancel ",
            Style::default().fg(theme.muted()),
        )),
    ];

    draw_growing_popup(
        frame,
        GrowingPopup {
            area,
            width_pct: 70,
            title: " Task input ".to_string(),
            content,
            footer,
            focus_line,
            theme,
        },
    )
}

/// Grouped keybinding reference shown by `?`. Each row is `(key, description)`.
const HELP_SECTIONS: &[(&str, &[(&str, &str)])] = &[
    (
        "Global",
        &[
            ("Tab / →", "next tab"),
            ("Shift+Tab / ←", "previous tab"),
            ("Ctrl+P", "open the command palette"),
            (
                "Ctrl+X",
                "shortcut leader: dims the view and waits for the next key",
            ),
            ("Ctrl+X n", "new one-shot task"),
            ("Ctrl+X l", "launch a catalog task"),
            ("Ctrl+X a", "add task to catalog"),
            ("Ctrl+X s", "create schedule"),
            ("Ctrl+X r", "switch repo"),
            ("Ctrl+X R", "add repo"),
            ("Ctrl+X t", "change theme"),
            ("Ctrl+X h", "open docs in the browser"),
            ("Ctrl+O", "pick a live/retained agent session"),
            ("Ctrl+R", "answer a pending agent prompt"),
            ("Ctrl+A", "sign in to an agent that requires authentication"),
            ("?", "open/close this help"),
            ("w", "open/close the workflow graph"),
            ("i (Tasks)", "inspect the selected task's runtime workflow"),
            ("M", "mute/unmute sound"),
            ("q / Esc", "quit"),
        ],
    ),
    (
        "Lists (Tasks, Catalog, Events, Scheduler, Notifications)",
        &[("↑ / ↓", "move selection")],
    ),
    (
        "Tasks tab",
        &[
            ("Enter", "open the selected task's agent session"),
            ("c", "cancel the selected non-terminal task (confirm)"),
            ("r", "retry the selected terminal task (confirm)"),
            (
                "C",
                "cancel every task in the selected task's workflow root",
            ),
            ("d", "dismiss the spawn-failure banner"),
            ("x", "show the selected task's error in full"),
        ],
    ),
    (
        "Catalog tab",
        &[
            ("Enter", "start the selected task; on a folder, fold/unfold"),
            ("e", "edit the selected task in your editor"),
            ("Space", "fold/unfold the selected folder"),
            ("p", "show/hide the preview pane"),
            ("PageUp / PageDown / wheel", "scroll the preview pane"),
        ],
    ),
    (
        "Command palette (Ctrl+P)",
        &[
            ("characters", "filter commands by full-text search"),
            ("↑ / ↓", "move the selection (section headers are skipped)"),
            ("Enter", "run the highlighted command"),
            ("Esc", "close the palette"),
        ],
    ),
    (
        "Launch task (Ctrl+P → Launch task)",
        &[
            ("characters", "filter catalog tasks by name"),
            ("↑ / ↓", "move the selection (group headers are skipped)"),
            ("Enter", "launch the highlighted task"),
            ("Esc", "close without launching"),
        ],
    ),
    (
        "Switch repo (Ctrl+P → Switch repo)",
        &[
            ("characters", "filter repos by name or path"),
            ("↑ / ↓", "move the selection"),
            ("Enter", "activate the repo (or global)"),
            ("Esc", "close without switching"),
        ],
    ),
    (
        "Switch theme (Ctrl+P → Change theme)",
        &[
            ("↑ / ↓", "preview the highlighted theme or mode"),
            ("Enter", "keep the previewed theme for this session"),
            ("Esc", "restore the previous theme"),
        ],
    ),
    (
        "Events tab",
        &[("PageUp / PageDown", "move the selection by a page")],
    ),
    (
        "Usage tab",
        &[
            ("1 / 2 / 3 / 4", "day / week / month / year"),
            ("Tab / ←/→", "switch tabs; re-fetches on focus"),
        ],
    ),
    (
        "Agent tab",
        &[
            ("Ctrl+Y", "toggle focus: agent ↔ favetto"),
            ("(agent focus)", "every key is forwarded to the agent"),
            ("(ACP, favetto focus) ↑ / ↓", "select a thought or tool row"),
            (
                "(ACP, favetto focus) Enter / Space",
                "fold/unfold the selected row",
            ),
            (
                "(ACP, favetto focus) PageUp / PageDown",
                "scroll the feed; Home/End jump to the ends",
            ),
            ("(agent prompt) `/`", "show advertised slash commands"),
            ("(agent prompt) Tab / ↑↓", "complete or select a command"),
            ("(favetto focus) Ctrl+S", "session options and modes"),
            (
                "(session options) ↑ / ↓, ← / →, Enter",
                "pick an option/value; Enter applies it",
            ),
            ("(favetto focus) Ctrl+O", "switch to another session"),
            (
                "(ACP, favetto focus) Ctrl+C",
                "interrupt the current agent turn",
            ),
            (
                "(pending prompt) Ctrl+R",
                "answer the agent's permission/dialog prompt",
            ),
            (
                "(advertised) Ctrl+A",
                "choose an agent-handled sign-in method or sign out",
            ),
            ("(favetto focus) Ctrl+Q", "leave the panel"),
            ("(favetto focus) Ctrl+N", "start a new session"),
            ("(favetto focus) Esc", "back to Tasks"),
            (
                "(mouse) drag",
                "select output; copies to the clipboard on release",
            ),
            ("headless runs", "shown read-only; keys are not forwarded"),
        ],
    ),
    (
        "Text fields (task input / forms / wizard)",
        &[
            ("← / →", "move the caret by character"),
            ("Alt+← / Alt+→ (or Ctrl+←/→)", "move by word"),
            ("Home / End (or Ctrl+A / Ctrl+E)", "start / end of line"),
            ("Backspace / Delete", "delete before / at the caret"),
            ("Alt+Backspace / Ctrl+W", "delete the word before"),
            ("Ctrl+U / Ctrl+K", "delete to line start / end"),
        ],
    ),
    (
        "Task input (multiline vars)",
        &[
            ("↑ / ↓", "move the caret between lines"),
            ("Shift+Enter / Alt+Enter", "insert a newline"),
            ("Ctrl+Enter", "submit the form"),
        ],
    ),
    (
        "Popups (menu / form / wizard)",
        &[
            ("↑ / ↓", "select"),
            ("Enter", "confirm / next field"),
            ("Esc", "cancel / close"),
        ],
    ),
    (
        "Workflow overlay (w)",
        &[
            ("↑ / ↓ / PageUp / PageDown", "scroll the graph source"),
            ("Esc / w", "close"),
        ],
    ),
    (
        "Runtime workflow (i)",
        &[
            ("↑ / ↓", "select an instance"),
            ("c", "cancel every non-terminal instance in the root"),
            ("r", "retry the selected instance"),
            ("Esc / i", "close"),
        ],
    ),
    (
        "Mouse",
        &[
            ("click the tab bar", "switch tabs"),
            ("click a catalog folder", "fold/unfold it"),
            ("click a catalog/task row", "select; click again starts it"),
            ("(Agent) wheel/click", "forwarded when the agent enables it"),
        ],
    ),
];

/// Flatten [`HELP_SECTIONS`] into the styled lines rendered by [`draw_help`].
fn help_lines(theme: Theme) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = Vec::new();
    for (section, rows) in HELP_SECTIONS {
        lines.push(Line::from(Span::styled(
            (*section).to_string(),
            Style::default()
                .fg(theme.title_color())
                .add_modifier(Modifier::BOLD),
        )));
        for (k, v) in *rows {
            lines.push(Line::from(vec![
                Span::styled(format!("  {k} — "), Style::default().fg(theme.accent())),
                Span::raw((*v).to_string()),
            ]));
        }
        lines.push(Line::from(""));
    }
    lines
}

/// Draw the scrollable `?` keybinding overlay, clamping `scroll` to the content.
fn draw_help(frame: &mut Frame, scroll: &mut u16, theme: Theme) {
    let area = frame.area();
    let rect = centered_rect(area, 80, area.height.saturating_sub(2));

    let paragraph = Paragraph::new(help_lines(theme))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(" Help (?) — ↑/↓ scroll, Esc/? close ")
                .style(theme.dialog_style())
                .border_style(theme.focused()),
        )
        .wrap(Wrap { trim: false });
    let inner_width = rect.width.saturating_sub(2);
    let inner_height = rect.height.saturating_sub(2);
    // `line_count` returns `usize`; the preview pane uses the same conversion.
    let max_scroll = (paragraph.line_count(inner_width) as u16).saturating_sub(inner_height);
    *scroll = (*scroll).min(max_scroll);

    draw_dialog_shell(frame, rect, theme);
    frame.render_widget(paragraph.scroll((*scroll, 0)), rect);
}

/// Arguments for [`draw_workflow`]: the cached structured graph (when present),
/// the raw DOT fallback, and the scroll offsets the overlay mutates in place.
struct WorkflowOverlay<'a> {
    scroll: &'a mut u16,
    hscroll: &'a mut u16,
    lines: Option<&'a [String]>,
    note: Option<&'a str>,
    dot: Option<&'a str>,
    path: Option<&'a str>,
    theme: Theme,
}

/// Draw the floating workflow overlay. When the structured graph was rendered,
/// shows the cached box-drawing rows and scrolls both axes; otherwise falls back
/// to the wrapped raw DOT (with the reason as a leading note line).
fn draw_workflow(frame: &mut Frame, overlay: WorkflowOverlay<'_>) {
    let WorkflowOverlay {
        scroll,
        hscroll,
        lines,
        note,
        dot,
        path,
        theme,
    } = overlay;
    let area = frame.area();
    let rect = centered_rect(area, 90, area.height.saturating_sub(2));
    let hint = " Workflow (w) — ↑/↓/←/→/PgUp/PgDn scroll, Esc/w close ";
    let title = match path {
        Some(p) => format!("{hint}— {p} "),
        None => hint.to_string(),
    };
    let inner_width = rect.width.saturating_sub(2);
    let inner_height = rect.height.saturating_sub(2);

    draw_dialog_shell(frame, rect, theme);

    if let Some(lines) = lines {
        // Cached render: keep the art intact (no wrapping) and scroll both axes.
        let mut content: Vec<Line> = Vec::with_capacity(lines.len() + 1);
        if let Some(note) = note {
            content.push(Line::from(Span::styled(
                note,
                Style::default().fg(theme.muted()),
            )));
        }
        content.extend(lines.iter().map(|line| Line::from(line.as_str())));
        let max_line = content.iter().map(Line::width).max().unwrap_or(0) as u16;
        let max_scroll = (content.len() as u16).saturating_sub(inner_height);
        let max_hscroll = max_line.saturating_sub(inner_width);
        *scroll = (*scroll).min(max_scroll);
        *hscroll = (*hscroll).min(max_hscroll);

        let paragraph = Paragraph::new(content)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .title(title)
                    .style(theme.dialog_style())
                    .border_style(theme.focused()),
            )
            .scroll((*scroll, *hscroll));
        frame.render_widget(paragraph, rect);
        return;
    }

    // Fallback: raw DOT (wrapped), preceded by the failure reason when present.
    let mut content: Vec<Line> = Vec::new();
    if let Some(note) = note {
        content.push(Line::from(Span::styled(
            note,
            Style::default().fg(theme.muted()),
        )));
    }
    content.push(Line::from(dot.unwrap_or("Loading workflow graph…")));
    let paragraph = Paragraph::new(content)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(title)
                .style(theme.dialog_style())
                .border_style(theme.focused()),
        )
        .wrap(Wrap { trim: false });
    let max_scroll = (paragraph.line_count(inner_width) as u16).saturating_sub(inner_height);
    *scroll = (*scroll).min(max_scroll);

    frame.render_widget(paragraph.scroll((*scroll, 0)), rect);
}

/// Draw the runtime workflow inspector (`i` on the Tasks tab): the root's state,
/// its ready/running/failed/blocked buckets, and the per-instance
/// status/attempt/summary table. While the first `workflow.inspect` is in
/// flight, or when it failed, the body shows a placeholder instead.
fn draw_workflow_runtime(frame: &mut Frame, app: &App) {
    let Popup::WorkflowRuntime(rt) = &app.popup else {
        return;
    };
    let theme = app.theme;
    let area = frame.area();
    let rect = centered_rect(area, 90, area.height.saturating_sub(2));

    draw_dialog_shell(frame, rect, theme);

    let title = match &rt.view {
        Some(view) => format!(
            " Runtime workflow (i) — {} [{}] — ↑/↓ select, c cancel, r retry, Esc/i close ",
            view.root_task,
            state_label(view.state),
        ),
        None => " Runtime workflow (i) — Esc/i close ".to_string(),
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(title)
        .style(theme.dialog_style())
        .border_style(theme.focused());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some(view) = &rt.view else {
        let placeholder = rt
            .error
            .clone()
            .unwrap_or_else(|| "Loading workflow.inspect…".to_string());
        let color = if rt.error.is_some() {
            theme.danger()
        } else {
            theme.muted()
        };
        frame.render_widget(
            Paragraph::new(placeholder)
                .wrap(Wrap { trim: false })
                .style(Style::default().fg(color)),
            inner,
        );
        return;
    };

    // A succeeded root can hide a broken fan-out in the bucket table: its
    // failed children only look like ordinary failures. Derive the launch
    // failures from the current task rows and name the full target and reason
    // above the instances, independent of repo scoping.
    let launch_failures: Vec<LaunchFailure> = app
        .launch_failures()
        .into_iter()
        .filter(|failure| failure.root_id == view.root_id)
        .collect();
    let mut launch_lines: Vec<Line<'static>> = Vec::new();
    for failure in launch_failures.iter().take(2) {
        launch_lines.push(Line::from(Span::styled(
            format!("⚠ Launch failed: {}", failure.detail()),
            Style::default()
                .fg(theme.danger())
                .add_modifier(Modifier::BOLD),
        )));
    }
    if launch_failures.len() > 2 {
        launch_lines.push(Line::from(Span::styled(
            format!(
                "⚠ …and {} more failed spawn{}",
                launch_failures.len() - 2,
                if launch_failures.len() - 2 == 1 {
                    ""
                } else {
                    "s"
                }
            ),
            Style::default().fg(theme.danger()),
        )));
    }

    // Header (buckets + any stale-view error + launch failures), then the
    // instance table.
    let header_height = 1u16 + u16::from(rt.error.is_some()) + launch_lines.len() as u16;
    let chunks =
        Layout::vertical([Constraint::Length(header_height), Constraint::Min(0)]).split(inner);

    let mut header = vec![bucket_line(view, theme)];
    if let Some(err) = &rt.error {
        header.push(Line::from(Span::styled(
            err.clone(),
            Style::default().fg(theme.danger()),
        )));
    }
    header.extend(launch_lines);
    frame.render_widget(Paragraph::new(header), chunks[0]);

    let widths = [
        Constraint::Length(12),
        Constraint::Length(24),
        Constraint::Length(8),
        Constraint::Min(0),
    ];
    let head = Row::new(vec!["STATUS", "TASK", "ATTEMPT", "SUMMARY"]).style(theme.table_header());
    let state = app.throbber_state.clone();
    let rows: Vec<Row> = view
        .tasks
        .iter()
        .map(|t| {
            // A failed row keeps its full `repo:<namespace>/<task>` name: the
            // target (and any casing mismatch) must be visible, not stripped.
            let name = if t.status == TaskStatus::Failed {
                t.name.clone()
            } else {
                task_display_name(&t.name).to_string()
            };
            Row::new(vec![
                Cell::from(status_line(t.status, t.attempt, theme, &state)),
                Cell::from(name),
                Cell::from(t.attempt.to_string()),
                Cell::from(t.summary.clone().unwrap_or_default()),
            ])
        })
        .collect();

    let table = Table::new(rows, widths)
        .header(head)
        .row_highlight_style(theme.selected())
        .column_spacing(2);
    let mut table_state = TableState::default();
    if !view.tasks.is_empty() {
        table_state.select(Some(rt.selected.min(view.tasks.len() - 1)));
    }
    frame.render_stateful_widget(table, chunks[1], &mut table_state);
}

/// Lower-case wire word for a runtime workflow root state.
fn state_label(state: WorkflowState) -> &'static str {
    match state {
        WorkflowState::Running => "running",
        WorkflowState::Succeeded => "succeeded",
        WorkflowState::Failed => "failed",
        WorkflowState::Cancelled => "cancelled",
    }
}

/// The `ready/running/failed/blocked` bucket counts as one styled line.
fn bucket_line(view: &WorkflowInspect, theme: Theme) -> Line<'static> {
    let buckets = [
        ("ready", &view.ready),
        ("running", &view.running),
        ("failed", &view.failed),
        ("blocked", &view.blocked),
    ];
    let mut spans: Vec<Span> = Vec::new();
    for (i, (label, ids)) in buckets.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("    "));
        }
        spans.push(Span::styled(
            format!("{label} "),
            Style::default().fg(theme.muted()),
        ));
        spans.push(Span::styled(
            ids.len().to_string(),
            Style::default().fg(theme.fg()).add_modifier(Modifier::BOLD),
        ));
    }
    Line::from(spans)
}

/// Minimum Catalog content width at which the tree and preview are docked
/// side-by-side. Below this the preview is drawn as a centered floating overlay
/// so neither pane becomes unusably cramped.
const CATALOG_PREVIEW_DOCK_MIN_WIDTH: u16 = 100;

fn draw_catalog(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    // Hidden preview: the tree owns the full width and the pane rect is dropped
    // so wheel/PageUp/PageDown stop targeting it.
    if !app.catalog_preview_visible {
        app.catalog_preview_area = None;
        draw_catalog_table(frame, app, area, theme);
        return;
    }

    // Too narrow to dock: keep the tree full-width and float the preview above
    // it. The overlay stays scrollable but does not own the keyboard, so the
    // tree remains navigable behind it.
    if area.width < CATALOG_PREVIEW_DOCK_MIN_WIDTH {
        draw_catalog_table(frame, app, area, theme);
        let rect = centered_rect(area, 80, area.height.saturating_sub(2));
        frame.render_widget(Clear, rect);
        frame
            .buffer_mut()
            .set_style(rect, theme.raised_style(RaisedLevel::High));
        draw_catalog_preview(frame, app, rect, theme);
        return;
    }

    // Wide enough: an even 50/50 split.
    let chunks =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).split(area);
    draw_catalog_table(frame, app, chunks[0], theme);
    draw_catalog_preview(frame, app, chunks[1], theme);
}

/// Folder/task glyphs for the Catalog tree. Terminals that render the emoji at
/// double width and misalign the columns can set `FAVETTO_PLAIN_ICONS=1` for an
/// ASCII fallback.
const FOLDER_OPEN: &str = "📂";
const FOLDER_CLOSED: &str = "📁";
const TASK_ICON: &str = "📄";

/// Whether the ASCII icon fallback is requested via `FAVETTO_PLAIN_ICONS`.
fn plain_icons() -> bool {
    std::env::var("FAVETTO_PLAIN_ICONS")
        .map(|v| v != "0")
        .unwrap_or(false)
}

fn folder_icon(collapsed: bool, plain: bool) -> &'static str {
    match (plain, collapsed) {
        (true, true) => "[+]",
        (true, false) => "[-]",
        (false, true) => FOLDER_CLOSED,
        (false, false) => FOLDER_OPEN,
    }
}

fn task_icon(plain: bool) -> &'static str {
    if plain {
        "-"
    } else {
        TASK_ICON
    }
}

fn draw_catalog_table(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    let widths = [
        Constraint::Min(14),
        Constraint::Length(10),
        Constraint::Length(18),
        Constraint::Min(0),
    ];
    let header = Row::new(vec!["NAME", "AGENT", "MODEL", "NEEDS"]).style(theme.table_header());
    let plain = plain_icons();

    // Top-level `repo:<name>` folders get a `(repo)` tag and show the bare repo
    // name (the `repo:` storage prefix is stripped for display); membership is
    // keyed off each entry's `repo` field rather than by parsing the name. Only
    // in-scope entries are considered, so a repo with no local tasks contributes
    // no folder.
    let repo_folders: HashSet<String> = app
        .visible_catalog()
        .iter()
        .filter_map(|e| e.repo.as_ref().map(|repo| format!("repo:{repo}")))
        .collect();

    let rows: Vec<Row> = app
        .catalog_rows()
        .into_iter()
        .map(|row| match row {
            CatalogRow::Folder {
                path,
                depth,
                collapsed,
            } => {
                let label = if repo_folders.contains(&path) {
                    format!(
                        "{} (repo)",
                        path.strip_prefix(favetto_core::tasks::REPO_PREFIX)
                            .unwrap_or(path.as_str())
                    )
                } else {
                    path.rsplit('/').next().unwrap_or(path.as_str()).to_string()
                };
                let name = format!(
                    "{} {} {}",
                    "  ".repeat(depth),
                    folder_icon(collapsed, plain),
                    label
                );
                let style = if collapsed {
                    theme.muted_style()
                } else {
                    theme.accent_style().add_modifier(Modifier::BOLD)
                };
                Row::new(vec![
                    Cell::from(name),
                    Cell::from(""),
                    Cell::from(""),
                    Cell::from(""),
                ])
                .style(style)
            }
            CatalogRow::Task { index, depth } => {
                let e = &app.catalog[index];
                let name = format!("{} {} {}", "  ".repeat(depth), task_icon(plain), e.stem());
                Row::new(vec![
                    Cell::from(name),
                    Cell::from(e.agent.clone().unwrap_or_else(|| "—".to_string())),
                    Cell::from(e.model_display()),
                    Cell::from(e.needs.clone().unwrap_or_default()),
                ])
            }
        })
        .collect();

    let visible = app.catalog_rows().len();
    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " Catalog ({}) — Enter/click start · e edit · Space fold ",
                    app.visible_catalog().len()
                ))
                .border_style(theme.block(false)),
        )
        .row_highlight_style(theme.selected())
        .column_spacing(1);

    let mut state = TableState::default();
    state.select(Some(app.catalog_selected));
    frame.render_stateful_widget(table, area, &mut state);
    app.catalog_geom = ListGeometry {
        inner: table_rows_area(area),
        offset: state.offset(),
        len: visible,
    };
}

fn draw_catalog_preview(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    // Remember the pane's rectangle so the mouse wheel can be targeted at it.
    app.catalog_preview_area = Some(area);

    let (name, lines) = match app.catalog_preview.as_ref() {
        Some((name, markdown)) if !markdown.trim().is_empty() => {
            (Some(name.as_str()), markdown::render_task(markdown, &theme))
        }
        Some((name, _)) => (
            Some(name.as_str()),
            vec![Line::from(Span::styled(
                "(no content)",
                Style::default().fg(theme.muted()),
            ))],
        ),
        None => (
            None,
            vec![Line::from(Span::styled(
                "Select a task to preview its definition.",
                Style::default().fg(theme.muted()),
            ))],
        ),
    };

    // Measure the wrapped content so the scroll offset can be clamped to it.
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let inner_width = area.width.saturating_sub(2);
    let inner_height = area.height.saturating_sub(2);
    let line_count = paragraph.line_count(inner_width) as u16;
    app.catalog_preview_max_scroll = line_count.saturating_sub(inner_height);
    app.catalog_preview_scroll = app
        .catalog_preview_scroll
        .min(app.catalog_preview_max_scroll);

    let hint = if app.catalog_preview_max_scroll > 0 {
        " · PgUp/PgDn or wheel to scroll"
    } else {
        ""
    };
    let title = match name {
        Some(name) => format!(" Preview · {name}{hint} "),
        None => format!(" Preview{hint} "),
    };

    let paragraph = paragraph
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(theme.block(false)),
        )
        .scroll((app.catalog_preview_scroll, 0));
    frame.render_widget(paragraph, area);
}

/// `in 3h 12m` / `in 45s` / `in 2d 4h`; `disabled` when the schedule is off,
/// an em dash when there is no computed next run.
fn format_next_run(enabled: bool, next_run: Option<Timestamp>, now: Timestamp) -> String {
    if !enabled {
        return "disabled".to_string();
    }
    let Some(next) = next_run else {
        return "—".to_string();
    };
    let secs = (next - now).whole_seconds().max(0);
    if secs < 60 {
        format!("in {secs}s")
    } else if secs < 3_600 {
        format!("in {}m", secs / 60)
    } else if secs < 86_400 {
        format!("in {}h {}m", secs / 3_600, (secs % 3_600) / 60)
    } else {
        format!("in {}d {}h", secs / 86_400, (secs % 86_400) / 3_600)
    }
}

fn draw_schedules(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    let widths = [
        Constraint::Length(10),
        Constraint::Length(20),
        Constraint::Length(26),
        Constraint::Length(12),
        Constraint::Length(14),
        Constraint::Min(0),
    ];
    let header = Row::new(vec!["ID", "CRON", "TASK", "ENABLED", "NEXT RUN", "INPUT"])
        .style(theme.table_header());

    let now = Timestamp::now();
    let rows: Vec<Row> = app
        .schedules
        .iter()
        .map(|s| {
            let input = s.input.to_string();
            let input = if input.chars().count() > 40 {
                format!("{}…", input.chars().take(40).collect::<String>())
            } else {
                input
            };
            Row::new(vec![
                Cell::from(short_str(&s.id)),
                Cell::from(s.cron.clone()),
                Cell::from(s.task.clone()),
                Cell::from(if s.enabled { "yes" } else { "no" }),
                Cell::from(format_next_run(s.enabled, s.next_run, now)),
                Cell::from(input),
            ])
        })
        .collect();

    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " Schedules ({}) — click or ↑/↓ select ",
                    app.schedules.len()
                ))
                .border_style(theme.block(false)),
        )
        .row_highlight_style(theme.selected())
        .column_spacing(2);

    let mut state = TableState::default();
    if !app.schedules.is_empty() {
        state.select(Some(app.schedules_selected.min(app.schedules.len() - 1)));
    }
    frame.render_stateful_widget(table, area, &mut state);
    let len = app.schedules.len();
    app.schedules_geom = ListGeometry {
        inner: table_rows_area(area),
        offset: state.offset(),
        len,
    };
}

fn draw_notifications(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    let widths = [
        Constraint::Length(8),
        Constraint::Length(12),
        Constraint::Length(10),
        Constraint::Length(28),
        Constraint::Min(0),
    ];
    let header =
        Row::new(vec!["ID", "CHANNEL", "STATUS", "SUBJECT", "BODY"]).style(theme.table_header());

    let rows: Vec<Row> = app
        .notifications
        .iter()
        .map(|n| {
            let body = n.body.chars().take(40).collect::<String>();
            Row::new(vec![
                Cell::from(n.id.to_string()),
                Cell::from(n.channel.clone()),
                Cell::from(status_ok(&n.status, theme)),
                Cell::from(n.subject.clone()),
                Cell::from(body),
            ])
        })
        .collect();

    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " Notifications ({}) — click or ↑/↓ select ",
                    app.notifications.len()
                ))
                .border_style(theme.block(false)),
        )
        .row_highlight_style(theme.selected())
        .column_spacing(2);

    let mut state = TableState::default();
    if !app.notifications.is_empty() {
        state.select(Some(
            app.notifications_selected.min(app.notifications.len() - 1),
        ));
    }
    frame.render_stateful_widget(table, area, &mut state);
    let len = app.notifications.len();
    app.notifications_geom = ListGeometry {
        inner: table_rows_area(area),
        offset: state.offset(),
        len,
    };
}

/// Draw the Usage tab: window totals plus a token and a cost `BarChart`, one bar
/// per bucket for the selected period.
fn draw_usage(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    let period = app.usage_period;
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(
            " Usage — {} per {} · 1 Day  2 Week  3 Month  4 Year ",
            period.label(),
            period.bucket_unit()
        ))
        .border_style(theme.block(false));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(stats) = app.usage_stats.as_ref() else {
        let message = app
            .usage_error
            .clone()
            .unwrap_or_else(|| "Loading usage…".to_string());
        frame.render_widget(
            Paragraph::new(message)
                .style(theme.base())
                .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    };

    let chunks = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(6),
        Constraint::Min(6),
    ])
    .split(inner);

    let totals = format!(
        "Runs: {}    Tokens: {} (in {} · out {})    Cost: {}",
        stats.totals.runs,
        short_tokens(stats.totals.total_tokens()),
        short_tokens(stats.totals.usage.input_tokens),
        short_tokens(stats.totals.usage.output_tokens),
        format_cost(stats.totals.usage.reported_cost().as_ref()),
    );
    let mut summary = vec![
        Line::from(Span::styled(totals, theme.selected())),
        Line::from(Span::styled(
            format!(
                "Window: last {} {}s, older to newer",
                stats.buckets.len(),
                period.bucket_unit()
            ),
            Style::default().fg(theme.muted()),
        )),
    ];
    if let Some(error) = &app.usage_error {
        summary.push(Line::from(Span::styled(
            error.clone(),
            Style::default().fg(theme.danger()),
        )));
    }
    frame.render_widget(
        Paragraph::new(summary).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(theme.block(false)),
        ),
        chunks[0],
    );

    let token_bars: Vec<Bar> = stats
        .buckets
        .iter()
        .map(|bucket| {
            let tokens = bucket.total_tokens();
            Bar::with_label(bucket_label(period, bucket.start), tokens)
                .text_value(short_tokens(tokens))
        })
        .collect();
    let bar_width = usage_bar_width(chunks[1].width, stats.buckets.len());
    let token_chart = BarChart::vertical(token_bars)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Tokens ")
                .border_style(theme.block(false)),
        )
        .bar_width(bar_width)
        .bar_gap(1)
        .bar_style(Style::default().fg(theme.accent()))
        .value_style(Style::default().fg(theme.muted()))
        .label_style(Style::default().fg(theme.muted()));
    frame.render_widget(token_chart, chunks[1]);

    let cost_bars: Vec<Bar> = stats
        .buckets
        .iter()
        .map(|bucket| {
            Bar::with_label(
                bucket_label(period, bucket.start),
                cost_bar_value(bucket.usage.reported_cost().as_ref()),
            )
            .text_value(format_cost(bucket.usage.reported_cost().as_ref()))
        })
        .collect();
    let cost_chart = BarChart::vertical(cost_bars)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Cost (USD) ")
                .border_style(theme.block(false)),
        )
        .bar_width(bar_width)
        .bar_gap(1)
        .bar_style(Style::default().fg(theme.success()))
        .value_style(Style::default().fg(theme.muted()))
        .label_style(Style::default().fg(theme.muted()));
    frame.render_widget(cost_chart, chunks[2]);
}

/// Pick a bar width that fits every bucket in the chart area, so labels like
/// `Nov` or `12` are not truncated to a single character.
fn usage_bar_width(chart_width: u16, buckets: usize) -> u16 {
    let buckets = buckets.max(1) as u16;
    (chart_width.saturating_sub(2) / buckets)
        .saturating_sub(1)
        .clamp(1, 6)
}

/// Compact token count for a bar label (e.g. `999`, `1.2k`, `3.4M`).
fn short_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Format a cost for a bar label, keeping sub-cent precision. `None` means no run
/// in the bucket reported or estimated a cost and must stay visually distinct
/// from a zero, which renders as `$0.0000`. Estimates carry a `~` prefix.
fn format_cost(cost: Option<&AgentCost>) -> String {
    match cost.filter(|cost| cost.amount.is_finite()) {
        Some(cost) => cost.display(),
        None => "—".to_string(),
    }
}

/// Convert a USD cost into the integer the `BarChart` needs, using micro-dollars
/// so sub-cent amounts still produce a visible bar.
fn cost_bar_value(cost: Option<&AgentCost>) -> u64 {
    match cost.filter(|cost| cost.is_usd() && cost.amount > 0.0) {
        Some(cost) => (cost.amount * 1_000_000.0).round() as u64,
        None => 0,
    }
}

/// The x-axis label for one usage bucket.
fn bucket_label(period: UsagePeriod, start: Timestamp) -> String {
    let start = start.to_offset_datetime();
    let format = |items| start.format(items).unwrap_or_default();
    match period {
        UsagePeriod::Day => format(time::macros::format_description!("[hour]")),
        UsagePeriod::Week | UsagePeriod::Month => {
            format(time::macros::format_description!("[day]"))
        }
        UsagePeriod::Year => format(time::macros::format_description!("[month repr:short]")),
    }
}

fn status_ok(s: &str, theme: Theme) -> Line<'static> {
    let (dot, txt, color) = if s == "ok" {
        ("●", "ok", theme.success())
    } else {
        ("○", "error", theme.danger())
    };
    Line::from(vec![
        Span::styled(format!("{dot} "), Style::default().fg(color)),
        Span::styled(txt.to_string(), Style::default().fg(color)),
    ])
}

fn draw_tasks(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    let widths = [
        Constraint::Length(10), // ID
        Constraint::Length(20), // TASK
        // Wide enough for `scheduled`, the longest kind label.
        Constraint::Length(10), // KIND
        Constraint::Length(14), // REPO
        // Session titles are truncated to 22 chars, so the column matches that.
        Constraint::Length(22), // SESSION
        // Wide enough for `✓ succeeded #10`, the longest status plus an attempt.
        Constraint::Length(15), // STATUS
        Constraint::Min(12),    // ACTIVITY — absorbs the width freed by ERROR/AGE
        Constraint::Length(12), // TOKEN
        Constraint::Length(10), // $COST
        Constraint::Length(16), // STARTED — `2026-10-14 09:15` (UTC)
        Constraint::Length(9),  // DURATION — `1h20m`
    ];
    let header = Row::new(vec![
        "ID", "TASK", "KIND", "REPO", "SESSION", "STATUS", "ACTIVITY", "TOKEN", "COST", "STARTED",
        "DURATION",
    ])
    .style(theme.table_header());

    // Only rows in the active repo's scope are listed (all of them for `global`).
    let state = app.throbber_state.clone();
    let (visible_len, rows): (usize, Vec<Row>) = {
        let visible = app.visible_tasks();
        let rows = visible
            .iter()
            .map(|t| {
                let (activity, usage) = app.task_activity_usage(&t.id.to_string());
                let now = Timestamp::now();
                Row::new(vec![
                    Cell::from(short_id(&t.id)),
                    Cell::from(task_display_name(&t.name)),
                    // The kind badge is definition-based; an unknown/legacy task
                    // falls back to an em dash rather than guessing.
                    Cell::from(
                        app.catalog_entry(&t.name)
                            .map(|e| e.kind_label())
                            .unwrap_or("—"),
                    ),
                    Cell::from(truncate_ellipsis(repo_label(task_repo(&t.name)), 14)),
                    Cell::from(truncate_ellipsis(
                        t.session_title.as_deref().unwrap_or(""),
                        22,
                    )),
                    Cell::from(status_line(t.status, t.attempt, theme, &state)),
                    Cell::from(activity_cell(activity)),
                    Cell::from(token_cell(usage)),
                    Cell::from(cost_cell(usage)),
                    Cell::from(started(t.started_at)),
                    Cell::from(duration(t.started_at, t.finished_at, now)),
                ])
            })
            .collect();
        (visible.len(), rows)
    };

    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(
                    " Tasks ({visible_len}) — Enter/click to run or answer an agent "
                ))
                .border_style(theme.block(false)),
        )
        .row_highlight_style(theme.selected())
        .column_spacing(2);

    // A succeeded parent whose spawned work never launched is a persistent,
    // row-derived warning. Give it its own line above the table so it cannot be
    // mistaken for a transient status message.
    let launch_failures = app.launch_failures();
    let banner_height = u16::from(!launch_failures.is_empty() && area.height > 1);
    let chunks =
        Layout::vertical([Constraint::Length(banner_height), Constraint::Min(0)]).split(area);
    if banner_height > 0 {
        if let Some(notice) = app.launch_failure_notice() {
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    format!(" ⚠ SPAWN FAILED · [d] dismiss: {notice} "),
                    Style::default()
                        .fg(theme.danger())
                        .bg(theme.raised(RaisedLevel::Base))
                        .add_modifier(Modifier::BOLD),
                ))),
                chunks[0],
            );
        }
    }
    let table_area = chunks[1];

    let mut state = TableState::default();
    if visible_len > 0 {
        state.select(Some(app.tasks_selected.min(visible_len - 1)));
    }
    frame.render_stateful_widget(table, table_area, &mut state);
    app.tasks_geom = ListGeometry {
        inner: table_rows_area(table_area),
        offset: state.offset(),
        len: visible_len,
    };
}

/// Rows for the session's auth banner, or `None` when no user action is needed.
///
/// The copy names only advertised method metadata and a sanitized, safe status
/// message. It never renders credentials or raw agent terminal output.
fn auth_banner_lines(auth: &AgentAuthState, theme: Theme) -> Option<Vec<Line<'static>>> {
    let message = auth
        .message
        .as_deref()
        .map(super::sanitize::text)
        .filter(|message| !message.trim().is_empty());
    let (headline, color) = match auth.status {
        AgentAuthStatus::Required => (
            "⚠ Agent needs sign-in before this session can start.".to_string(),
            theme.warning(),
        ),
        AgentAuthStatus::Authenticating => (
            "Signing in through the agent; this can take a moment.".to_string(),
            theme.accent(),
        ),
        AgentAuthStatus::Failed => (
            "Sign-in failed; you can retry with an advertised method.".to_string(),
            theme.danger(),
        ),
        AgentAuthStatus::NotRequired | AgentAuthStatus::Authenticated => {
            let terminal_only = auth
                .methods
                .iter()
                .any(|method| method.kind == AgentAuthMethodKind::Terminal && !method.supported);
            if auth.logout_supported {
                return Some(vec![Line::from(Span::styled(
                    "Signed in · Ctrl+A to sign out",
                    Style::default().fg(theme.muted()),
                ))]);
            }
            if terminal_only {
                return Some(vec![Line::from(Span::styled(
                    "This agent only offers terminal sign-in; configure credentials on the daemon host.",
                    Style::default().fg(theme.muted()),
                ))]);
            }
            return None;
        }
    };
    let mut lines = vec![Line::from(Span::styled(
        headline,
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    ))];
    if let Some(message) = message {
        lines.push(Line::from(Span::styled(
            message,
            Style::default().fg(theme.fg()),
        )));
    }
    if auth.methods.iter().any(|method| method.supported) || auth.logout_supported {
        lines.push(Line::from(Span::styled(
            "Ctrl+A to choose a sign-in method",
            Style::default().fg(theme.muted()),
        )));
    } else if auth
        .methods
        .iter()
        .any(|method| method.kind == AgentAuthMethodKind::Terminal && !method.supported)
    {
        lines.push(Line::from(Span::styled(
            "Terminal sign-in cannot run remotely; configure credentials on the daemon host.",
            Style::default().fg(theme.muted()),
        )));
    }
    Some(lines)
}

fn draw_agent(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    let inner = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.block(false));
    let inner_area = inner.inner(area);
    // Remember the terminal's screen rectangle so mouse events can be translated
    // into the agent's coordinate space.
    app.agent_area = Some(inner_area);

    // Keep the emulator (and via `agent_resize`, the daemon-side PTY) in sync with
    // the panel size.
    let (rows, cols) = (inner_area.height, inner_area.width);
    if rows > 0 && cols > 0 && app.term.size() != (rows, cols) {
        app.term.resize(rows, cols);
        app.agent_resize = Some((rows, cols));
    }

    let title: Line = if let Some(loading) = &app.agent_loading {
        Line::from(Span::styled(
            format!(" Agent — restoring session {}… ", short_str(loading)),
            Style::default().fg(theme.warning()),
        ))
    } else if app.agent_session_id.is_none() {
        Line::from(Span::raw(" Agent — no session (Enter on a task) "))
    } else {
        let name = app.agent_name.as_deref().unwrap_or("agent");
        let state = if app.agent_running {
            "running"
        } else {
            "stopped"
        };
        let extra = if app.agent_status.is_empty() {
            String::new()
        } else {
            format!(" · {}", app.agent_status)
        };
        let auth = match app.agent_auth() {
            Some(auth) if auth.status == AgentAuthStatus::Required => " · sign-in required",
            Some(auth) if auth.status == AgentAuthStatus::Authenticating => " · signing in…",
            Some(auth) if auth.status == AgentAuthStatus::Failed => " · sign-in failed",
            _ => "",
        };
        let mut spans = vec![Span::raw(" Agent · ")];
        if app.agent_running {
            spans.push(throbber_span(theme, &app.throbber_state));
        }
        spans.push(Span::raw(format!(
            "{name} · {state}{extra}{auth} · Ctrl+S options · Ctrl+O sessions · Ctrl+N new · Ctrl+Q leave "
        )));
        Line::from(spans)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.block(false))
        .title(title);
    frame.render_widget(block, area);

    if app.agent_session_id.is_none() || inner_area.width == 0 || inner_area.height == 0 {
        let hint = if app.agent_loading.is_some() {
            "Restoring the selected persisted session from the agent; its replay appears only after `session/load` succeeds."
        } else {
            "The embedded agent terminal appears here. Select a task and press Enter to launch the configured agent, or Ctrl+O to switch between live and past sessions."
        };
        let hint = Paragraph::new(Line::from(Span::styled(
            hint,
            Style::default().fg(theme.muted()),
        )))
        .wrap(Wrap { trim: true });
        frame.render_widget(hint, inner_area);
        return;
    }

    // Authentication is session-scoped: show the safe next step above the feed
    // without printing credentials, raw agent output, or terminal sequences.
    let mut body_area = inner_area;
    if let Some(lines) = app
        .agent_auth()
        .and_then(|auth| auth_banner_lines(auth, theme))
    {
        let height = (lines.len() as u16).min(inner_area.height);
        if height > 0 {
            let banner_area = Rect {
                x: inner_area.x,
                y: inner_area.y,
                width: inner_area.width,
                height,
            };
            frame.render_widget(Paragraph::new(lines), banner_area);
            body_area = Rect {
                x: inner_area.x,
                y: inner_area.y + height,
                width: inner_area.width,
                height: inner_area.height - height,
            };
        }
    }

    // ACP sessions render the structured event feed. A non-ACP headless run with
    // no interactive view keeps its structured state snapshot, never the raw
    // machine-output PTY (JSON event stream).
    if app.agent_backend == AgentBackend::Acp {
        draw_acp_agent(frame, app, body_area, theme);
        return;
    }
    if app.agent_structured {
        draw_agent_structured(frame, app, body_area, theme);
        return;
    }

    let selection = app.agent_selection;
    let screen = app.term.screen();
    let (screen_rows, screen_cols) = screen.size();
    let hide_cursor = screen.hide_cursor();
    let (cursor_row, cursor_col) = screen.cursor_position();

    let mut lines: Vec<Line> = Vec::with_capacity(screen_rows as usize);
    for row in 0..screen_rows.min(inner_area.height) {
        let mut spans: Vec<Span> = Vec::new();
        let mut run = String::new();
        let mut run_style: Option<Style> = None;
        for col in 0..screen_cols.min(inner_area.width) {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut style = cell_style(cell, theme);
            if selection.map(|s| s.contains((row, col))).unwrap_or(false) {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let contents = cell.contents();
            let text = if contents.is_empty() { " " } else { contents };
            if run_style == Some(style) {
                run.push_str(text);
            } else {
                if let Some(prev) = run_style.take() {
                    spans.push(Span::styled(std::mem::take(&mut run), prev));
                }
                run.push_str(text);
                run_style = Some(style);
            }
        }
        if let Some(prev) = run_style {
            spans.push(Span::styled(run, prev));
        }
        lines.push(Line::from(spans));
    }

    frame.render_widget(Paragraph::new(lines), inner_area);

    // Draw the terminal cursor when the application shows one and it is visible.
    if !hide_cursor && cursor_row < inner_area.height && cursor_col < inner_area.width {
        frame.set_cursor_position((inner_area.x + cursor_col, inner_area.y + cursor_row));
    }
}

/// The ACP Agent panel: an optional replaceable plan checklist, the event feed,
/// and (when the session accepts prompts) the slash-command-aware composer.
fn draw_acp_agent(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let composing = app.agent_capture && !app.agent_read_only;
    let plan = if app.agent_plan.is_empty() {
        Vec::new()
    } else {
        plan_lines(&app.agent_plan, &theme)
    };
    let plan_height = if plan.is_empty() {
        0
    } else {
        (plan.len() as u16 + 1).min(area.height.saturating_sub(1))
    };

    let matches: Vec<(String, String, Option<String>)> = app
        .agent_command_matches()
        .into_iter()
        .take(5)
        .map(|command| {
            (
                command.name.clone(),
                command.description.clone(),
                command.input_hint.clone(),
            )
        })
        .collect();
    let listing = composing && app.agent_command_query().is_some() && !matches.is_empty();
    let hint = if composing {
        app.agent_command_hint().map(str::to_string)
    } else {
        None
    };
    let composer_height = if composing {
        1 + if listing {
            (matches.len() as u16).min(5) + u16::from(hint.is_some())
        } else {
            0
        }
    } else {
        0
    };

    let chunks = Layout::vertical([
        Constraint::Length(plan_height),
        Constraint::Min(1),
        Constraint::Length(composer_height),
    ])
    .split(area);

    if !plan.is_empty() {
        frame.render_widget(Paragraph::new(plan), chunks[0]);
    }
    draw_agent_feed(frame, app, chunks[1], theme);

    if !composing {
        return;
    }
    let prompt = &app.agent_prompt;
    let prompt_line = if prompt.is_empty() {
        Line::from(Span::styled(
            "> Type a message, or / for commands",
            Style::default().fg(theme.muted()),
        ))
    } else {
        Line::from(vec![
            Span::styled("> ", Style::default().fg(theme.accent())),
            Span::styled(prompt.clone(), Style::default().fg(theme.fg())),
        ])
    };
    let mut lines = vec![prompt_line];
    if listing {
        let selected = app.agent_command_selected.unwrap_or(0);
        for (index, (name, description, _)) in matches.iter().enumerate() {
            let marker = if index == selected { "▸ " } else { "  " };
            let style = if index == selected {
                Style::default()
                    .fg(theme.accent())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg())
            };
            lines.push(Line::from(vec![
                Span::styled(marker, style),
                Span::styled(format!("/{name}"), style),
                Span::styled(
                    format!("  {description}"),
                    Style::default().fg(theme.muted()),
                ),
            ]));
        }
        if let Some(hint) = &hint {
            lines.push(Line::from(Span::styled(
                format!("  {hint}"),
                Style::default().fg(theme.muted()),
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), chunks[2]);

    // Place the cursor at the end of the composed prompt.
    let cursor_x = chunks[2].x + 2 + prompt.chars().count() as u16;
    let cursor_y = chunks[2].y;
    if cursor_x < area.x + area.width && cursor_y < area.y + area.height {
        frame.set_cursor_position((cursor_x, cursor_y));
    }
}

/// Draw the ordered ACP feed: prose messages, muted foldable thoughts, and tool
/// cards whose details fold on request. New events follow the bottom unless the
/// user has scrolled up or selected a row.
fn draw_agent_feed(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if let Some(selected) = app.agent_feed_selected {
        if !app.agent_feed.contains_item(selected) {
            app.agent_feed_selected = None;
        }
    }

    let rendered = app.agent_feed.render(&theme, app.agent_feed_selected);
    let paragraph = Paragraph::new(rendered.lines).wrap(Wrap { trim: false });
    let total = paragraph.line_count(area.width) as u16;
    let max_scroll = total.saturating_sub(area.height);
    app.agent_feed_max_scroll = max_scroll;

    let mut scroll = app.agent_feed_scroll.min(max_scroll);
    if app.agent_feed_follow {
        scroll = max_scroll;
    } else if let Some((start, end)) = rendered.selected_range {
        let start = (start as u16).min(max_scroll);
        let end = (end as u16).min(max_scroll.saturating_add(area.height));
        if start < scroll {
            scroll = start;
        } else if end > scroll.saturating_add(area.height) {
            scroll = end.saturating_sub(area.height);
        }
    }
    app.agent_feed_scroll = scroll;

    frame.render_widget(paragraph.scroll((scroll, 0)), area);
}

/// The Agent-panel body for a headless run that has no interactive view: a
/// structured state snapshot instead of the machine PTY's raw JSON stream.
fn draw_agent_structured(frame: &mut Frame, app: &App, area: Rect, theme: Theme) {
    let session = app
        .agent_session_id
        .as_deref()
        .and_then(|id| app.agent_sessions.get(id));
    let name = app.agent_name.as_deref().unwrap_or("agent");
    let state = if app.agent_running {
        "running"
    } else {
        "finished"
    };
    let heading = if app.agent_running {
        "Running headless — no interactive view available"
    } else {
        "Headless run finished — no interactive view available"
    };
    let mut lines = vec![
        Line::from(Span::styled(
            heading,
            Style::default()
                .fg(theme.warning())
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!("Agent     {name}")),
        Line::from(format!("State     {state}")),
    ];
    if !app.agent_status.is_empty() {
        lines.push(Line::from(format!("Status    {}", app.agent_status)));
    }
    if let Some(session) = session {
        lines.push(Line::from(format!(
            "Activity  {}",
            activity_cell(session.activity.as_ref())
        )));
        lines.push(Line::from(format!(
            "Token     {}",
            token_cell(session.usage.as_ref())
        )));
        lines.push(Line::from(format!(
            "Cost      {}",
            cost_cell(session.usage.as_ref())
        )));
        if let Some(session_id) = &session.session_id {
            lines.push(Line::from(format!("Session   {session_id}")));
        }
    }
    lines.push(Line::from(""));
    let note = if app.agent_running {
        "The run continues in the background; its output feeds agent state, usage \
         and the task result. This agent cannot open an interactive session while \
         the run is in flight."
    } else {
        "The run has finished; its structured output and result are on the task. \
         This agent has no interactive session to reopen."
    };
    lines.push(Line::from(Span::styled(
        note,
        Style::default().fg(theme.muted()),
    )));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
}

/// Map a vt100 cell's attributes to a ratatui style, defaulting unset colours to
/// the active theme so the embedded agent adopts the themed surface.
fn cell_style(cell: &vt100::Cell, theme: Theme) -> Style {
    let mut style = Style::default();
    let (mut fg, mut bg) = (
        vt_color_or(cell.fgcolor(), theme.fg()),
        vt_color_or(cell.bgcolor(), theme.bg()),
    );

    let mut modifier = Modifier::empty();
    if cell.bold() {
        modifier |= Modifier::BOLD;
    }
    if cell.italic() {
        modifier |= Modifier::ITALIC;
    }
    if cell.underline() {
        modifier |= Modifier::UNDERLINED;
    }
    if cell.dim() {
        modifier |= Modifier::DIM;
    }
    if cell.inverse() {
        std::mem::swap(&mut fg, &mut bg);
    }

    style = style.fg(fg).bg(bg).add_modifier(modifier);
    style
}

/// Convert a vt100 colour to a ratatui colour, substituting the theme default.
fn vt_color_or(color: vt100::Color, default: Color) -> Color {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Idx(idx) => Color::Indexed(idx),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn draw_events(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    let chunks =
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).split(area);
    draw_event_list(frame, app, chunks[0], theme);
    draw_event_payload(frame, app, chunks[1], theme);
}

fn draw_event_list(frame: &mut Frame, app: &mut App, area: Rect, theme: Theme) {
    let widths = [
        Constraint::Length(8),
        Constraint::Min(18),
        Constraint::Length(12), // REPO
        Constraint::Length(8),
    ];
    let header = Row::new(vec!["ID", "KIND", "REPO", "AGE"]).style(theme.table_header());

    // Only events in the active repo's scope are listed (all of them for
    // `global`); the list stores oldest-first, so it renders reversed.
    let (visible_len, rows): (usize, Vec<Row>) = {
        let visible = app.visible_events();
        let rows = visible
            .iter()
            .rev()
            .map(|e| {
                let repo = app.event_repo(e);
                Row::new(vec![
                    Cell::from(e.id.to_string()),
                    Cell::from(e.kind.as_str()),
                    Cell::from(truncate_ellipsis(repo_label(repo.as_deref()), 12)),
                    Cell::from(age(e.created_at)),
                ])
            })
            .collect();
        (visible.len(), rows)
    };

    let table = Table::new(rows, widths)
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" Events ({visible_len}) — click or ↑/↓ select "))
                .border_style(theme.block(false)),
        )
        .row_highlight_style(theme.selected())
        .column_spacing(1);

    let mut state = TableState::default();
    if visible_len > 0 {
        state.select(Some(app.events_selected.min(visible_len - 1)));
    }
    frame.render_stateful_widget(table, area, &mut state);
    app.events_geom = ListGeometry {
        inner: table_rows_area(area),
        offset: state.offset(),
        len: visible_len,
    };
}

fn draw_event_payload(frame: &mut Frame, app: &App, area: Rect, theme: Theme) {
    let (title, lines) = match app.selected_event() {
        Some(ev) => (
            format!(" Payload · {} #{} ", ev.kind.as_str(), ev.id),
            json::render(&ev.payload, &theme),
        ),
        None => (
            " Payload ".to_string(),
            vec![Line::from(Span::styled(
                "(no events yet)",
                Style::default().fg(theme.muted()),
            ))],
        ),
    };

    let paragraph = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .border_style(theme.block(false)),
        )
        .wrap(Wrap { trim: false });
    frame.buffer_mut().set_style(area, theme.surface_style());
    frame.render_widget(paragraph, area);
}

fn draw_status(frame: &mut Frame, app: &App, area: Rect, theme: Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let (dot, state_txt, color) = match app.conn {
        ConnState::Connected => ("●", "connected", theme.success()),
        ConnState::Connecting => ("◐", "connecting", theme.warning()),
        ConnState::Disconnected => ("○", "disconnected", theme.danger()),
    };

    // Keyboard focus: the embedded agent only owns the keyboard while its tab is
    // open and capture is on; otherwise favetto does.
    let agent_focused = app.tab == Tab::Agent && app.agent_capture;
    let (focus_txt, focus_color) = if agent_focused {
        ("agent", theme.info())
    } else {
        ("favetto", theme.accent())
    };

    let mut hint = if app.tab == Tab::Agent {
        if agent_focused {
            "[Ctrl+Y] favetto keys".to_string()
        } else {
            let mut hint = "[Ctrl+Y] agent keys  [Ctrl+O] sessions  [Ctrl+Q] leave".to_string();
            if app.agent_backend == AgentBackend::Acp && app.agent_running {
                hint.push_str("  [Ctrl+C] interrupt");
            }
            hint.push_str("  [?] help");
            hint
        }
    } else if app.tab == Tab::Tasks {
        "[↑↓] select  [Enter] agent  [c] cancel  [r] retry  [C] cancel root".to_string()
    } else {
        "[↑↓] select  [Enter] agent  [Tab] switch  [q] quit  [?] help".to_string()
    };
    if app.pending_request().is_some() {
        hint.push_str("  [Ctrl+R] answer");
    }

    // Sound badge: muted wins visually; a disabled engine shows `sound off`.
    let (sound_txt, sound_color) = if !app.sound_enabled {
        ("sound off", theme.muted())
    } else if app.sound_muted {
        ("muted", theme.warning())
    } else {
        ("sound", theme.success())
    };

    let badge = |fg: Color, bg: Color| Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD);

    // Segments carry a priority: higher priorities are dropped first when the
    // terminal is too narrow. The connection indicator (priority 0) never drops.
    let mut segments: Vec<(u8, Vec<Span<'static>>)> = Vec::new();
    let mut conn = vec![
        Span::raw(" "),
        Span::styled(format!(" {dot} "), Style::default().fg(color)),
        Span::styled(state_txt.to_string(), Style::default().fg(color)),
    ];
    if matches!(app.conn, ConnState::Connecting) {
        conn.push(throbber_span(theme, &app.throbber_state));
    }
    segments.push((0, conn));
    segments.push((
        6,
        vec![Span::styled(
            format!("· {}", app.conn_detail),
            Style::default().fg(theme.muted()),
        )],
    ));
    segments.push((
        4,
        vec![Span::styled(
            format!(" {sound_txt} "),
            badge(theme.selected_fg(), sound_color),
        )],
    ));
    segments.push((
        3,
        vec![Span::styled(
            format!(" {} ", app.active_repo_label()),
            badge(theme.selected_fg(), theme.info()),
        )],
    ));

    let awaiting = app
        .tasks
        .iter()
        .filter(|t| t.status == TaskStatus::AwaitingInput)
        .count();
    if awaiting > 0 {
        segments.push((
            1,
            vec![Span::styled(
                format!("⚠ {awaiting} awaiting input · [Enter] open agent"),
                Style::default()
                    .fg(theme.warning())
                    .add_modifier(Modifier::BOLD),
            )],
        ));
    }
    if let Some(notice) = app.launch_failure_notice() {
        segments.push((
            1,
            vec![Span::styled(
                format!("⚠ {notice}"),
                Style::default()
                    .fg(theme.danger())
                    .add_modifier(Modifier::BOLD),
            )],
        ));
    }
    if let Some(err) = &app.agent_error {
        segments.push((
            1,
            vec![Span::styled(
                format!("⚠ agent: {err}"),
                Style::default()
                    .fg(theme.danger())
                    .add_modifier(Modifier::BOLD),
            )],
        ));
    }
    if let Some(notice) = &app.notice {
        segments.push((
            1,
            vec![Span::styled(
                format!("⚠ {notice}"),
                Style::default()
                    .fg(theme.danger())
                    .add_modifier(Modifier::BOLD),
            )],
        ));
    }
    if let Some(msg) = &app.copy_notice {
        segments.push((
            1,
            vec![Span::styled(
                msg.clone(),
                Style::default()
                    .fg(theme.success())
                    .add_modifier(Modifier::BOLD),
            )],
        ));
    }
    segments.push((
        2,
        vec![Span::styled(
            format!(" {focus_txt} "),
            badge(theme.selected_fg(), focus_color),
        )],
    ));
    segments.push((
        6,
        vec![Span::styled(
            format!("tasks: {}  events: {}", app.tasks.len(), app.events.len()),
            theme.muted_style(),
        )],
    ));
    segments.push((2, vec![Span::styled(hint, theme.accent_style())]));

    // Drop the lowest-value (highest-numbered) segments until the bar fits.
    while status_width(&segments) > area.width {
        let Some((idx, _)) = segments
            .iter()
            .enumerate()
            .filter(|(_, (priority, _))| *priority > 0)
            .max_by_key(|(_, (priority, _))| *priority)
        else {
            break;
        };
        segments.remove(idx);
    }

    let mut spans: Vec<Span> = Vec::new();
    for (i, (_, segment)) in segments.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.extend(segment);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Rendered width (in cells) of a status bar's segments, including the two-space
/// separators between them.
fn status_width(segments: &[(u8, Vec<Span<'static>>)]) -> u16 {
    let mut width = 0u16;
    for (i, (_, spans)) in segments.iter().enumerate() {
        if i > 0 {
            width = width.saturating_add(2);
        }
        let inner: u16 = spans.iter().map(|s| s.content.chars().count() as u16).sum();
        width = width.saturating_add(inner);
    }
    width
}

/// A status glyph/colour line for a task row. `Running` renders a throbber.
/// When `attempt` is non-zero (the task has been claimed at least once) a muted
/// `#N` suffix folds the attempt number into the same cell.
fn status_line(
    s: TaskStatus,
    attempt: u32,
    theme: Theme,
    state: &throbber_widgets_tui::ThrobberState,
) -> Line<'static> {
    let color = theme.semantic(s);
    let (glyph, txt) = match s {
        TaskStatus::Pending => ("○", "pending"),
        TaskStatus::Running => ("", "running"),
        TaskStatus::AwaitingInput => ("!", "awaiting"),
        TaskStatus::Succeeded => ("✓", "succeeded"),
        TaskStatus::Failed => ("✗", "failed"),
        TaskStatus::Cancelled => ("●", "cancelled"),
    };
    let mut spans = Vec::new();
    if s == TaskStatus::Running {
        spans.push(throbber_span(theme, state));
    } else {
        spans.push(Span::styled(
            format!("{glyph} "),
            Style::default().fg(color),
        ));
    }
    spans.push(Span::styled(txt.to_string(), Style::default().fg(color)));
    if attempt > 0 {
        spans.push(Span::styled(format!(" #{attempt}"), theme.muted_style()));
    }
    Line::from(spans)
}

/// Compact label for a typed failure kind, matching the wire's `snake_case`.
fn failure_kind_label(kind: FailureKind) -> &'static str {
    match kind {
        FailureKind::Agent => "agent",
        FailureKind::Infrastructure => "infrastructure",
        FailureKind::Timeout => "timeout",
        FailureKind::InvalidInput => "invalid_input",
        FailureKind::Dependency => "dependency",
        FailureKind::Cancelled => "cancelled",
        FailureKind::Blocked => "blocked",
        FailureKind::Unknown => "unknown",
    }
}

/// The ERROR cell: a typed failure rendered as `[kind] message (retryability)`.
/// Falls back to the plain error string for rows written before typed failures
/// existed, and is empty when there is nothing to show.
fn error_cell(task: &Task, theme: Theme) -> Line<'static> {
    if let Some(failure) = &task.failure {
        let color = if failure.retryable {
            theme.warning()
        } else {
            theme.danger()
        };
        let hint = if failure.retryable {
            " (retryable)"
        } else {
            " (not retryable)"
        };
        return Line::from(vec![
            Span::styled(
                format!("[{}] ", failure_kind_label(failure.kind)),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
            Span::raw(failure.message.clone()),
            Span::styled(hint.to_string(), theme.muted_style()),
        ]);
    }
    match task.error.as_deref() {
        Some(err) if !err.is_empty() => {
            Line::from(Span::styled(err.to_string(), theme.destructive()))
        }
        _ => Line::default(),
    }
}

/// A styled throbber symbol span for the active theme.
fn throbber_span(theme: Theme, state: &throbber_widgets_tui::ThrobberState) -> Span<'static> {
    let t: throbber_widgets_tui::Throbber<'static> = throbber_widgets_tui::Throbber::default()
        .throbber_set(throbber_widgets_tui::BRAILLE_SIX)
        .throbber_style(Style::default().fg(theme.accent()))
        .style(theme.base());
    t.to_symbol_span(state)
}

fn short_id(id: &uuid::Uuid) -> String {
    id.to_string().split('-').next().unwrap_or("?").to_string()
}

fn short_str(id: &str) -> String {
    id.chars().take(8).collect()
}

/// Truncate to `max` chars, appending `…` when shortened.
fn truncate_ellipsis(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    format!(
        "{}…",
        s.chars().take(max.saturating_sub(1)).collect::<String>()
    )
}

fn age(ts: Timestamp) -> String {
    let secs = (Timestamp::now() - ts).whole_seconds().max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h", secs / 3600)
    }
}

/// Absolute run start in UTC, or `—` when the run never started.
fn started(ts: Option<Timestamp>) -> String {
    match ts {
        Some(ts) => ts
            .to_offset_datetime()
            .format(time::macros::format_description!(
                "[year]-[month]-[day] [hour]:[minute]"
            ))
            .unwrap_or_default(),
        None => "—".to_string(),
    }
}

/// Run duration: `finished - started`, or `now - started` while live.
/// `—` when the run never started.
fn duration(
    started_at: Option<Timestamp>,
    finished_at: Option<Timestamp>,
    now: Timestamp,
) -> String {
    let Some(started_at) = started_at else {
        return "—".to_string();
    };
    compact_duration(
        (finished_at.unwrap_or(now) - started_at)
            .whole_seconds()
            .max(0),
    )
}

/// Compact seconds in the spirit of `age()`: `12s`, `3m`, `1h20m`, `2d3h`.
fn compact_duration(secs: i64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        let (h, m) = (secs / 3600, (secs % 3600) / 60);
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{m}m")
        }
    } else {
        let (d, h) = (secs / 86_400, (secs % 86_400) / 3600);
        if h == 0 {
            format!("{d}d")
        } else {
            format!("{d}d{h}h")
        }
    }
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;
