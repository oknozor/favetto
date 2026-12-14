//! The side-by-side diff element for the Changes surface.
//!
//! It paints the pure [`SplitDiff`] model as two aligned columns with a shared
//! vertical scroll, shared horizontal scroll (Shift+wheel), per-side line
//! number gutters and diff decorations, optional diff backgrounds and a shared
//! selection/copy buffer per side. The unified document view remains available
//! for the optional unified layout and Copy patch.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, App, Bounds, ContentMask, Context,
    DispatchPhase, Div, Entity, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PaintQuad, Pixels, Render, ScrollWheelEvent, SharedString, TextAlign, WrappedLine,
};

use crate::components;
use crate::config;
use crate::diff::{DiffSide, SplitDiff, SplitDiffRow, NO_NEWLINE_MARKER};
use crate::document::{DocumentLine, DocumentState, LineDecoration};
use crate::selection::{TextSelection, SELECTION_SCOPE_STRIDE};
use crate::state::ClientState;
use crate::theme::Theme;
use crate::views::document::{
    decoration_background, decoration_color, shape_row, DocumentTypography, DECORATION_SLOT_WIDTH,
    GUTTER_PADDING, OVERSCAN_ROWS, TEXT_PADDING,
};

/// One end of a selection inside one side of the split diff.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SplitPoint {
    row: usize,
    column: usize,
}

/// An anchor and cursor scoped to one side of the split diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SplitSelection {
    side: DiffSide,
    anchor: SplitPoint,
    cursor: SplitPoint,
}

impl SplitSelection {
    fn points(self) -> (SplitPoint, SplitPoint) {
        if (self.anchor.row, self.anchor.column) <= (self.cursor.row, self.cursor.column) {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }
}

/// A read-only side-by-side diff view.
pub struct SplitDiffView {
    state: Entity<ClientState>,
    diff: SplitDiff,
    view: DocumentState,
    selection: Option<SplitSelection>,
    cache: Rc<RefCell<SplitRowCache>>,
    selection_key: u64,
    max_line_chars: usize,
    typography: DocumentTypography,
}

impl SplitDiffView {
    /// An empty split diff surface.
    pub fn new(state: Entity<ClientState>, cx: &mut Context<Self>) -> Self {
        let typography = DocumentTypography::from_editor(state.read(cx).editor_config());
        let view = Self {
            state: state.clone(),
            diff: SplitDiff::default(),
            view: DocumentState::default(),
            selection: None,
            cache: Rc::new(RefCell::new(SplitRowCache::default())),
            selection_key: selection_key_for(cx),
            max_line_chars: 0,
            typography,
        };
        cx.observe(&state, |this, state, cx| {
            let typography = DocumentTypography::from_editor(state.read(cx).editor_config());
            if this.typography == typography {
                return;
            }
            this.typography = typography;
            this.cache.borrow_mut().clear();
            let (max_x, max_y) = this.scroll_bounds();
            this.view.clamp(max_x, max_y);
            cx.notify();
        })
        .detach();
        view
    }

    /// Replace the split model and reset scroll, selection and cache.
    pub fn set_diff(&mut self, diff: SplitDiff) {
        self.max_line_chars = diff.max_line_chars();
        self.diff = diff;
        self.view = DocumentState::default();
        self.selection = None;
        self.cache.borrow_mut().clear();
    }

    /// Show the calm empty state.
    pub fn set_empty(&mut self) {
        self.diff = SplitDiff::default();
        self.max_line_chars = 0;
        self.view = DocumentState::default();
        self.selection = None;
        self.cache.borrow_mut().clear();
    }

    /// The current split model.
    #[allow(dead_code)] // Asserted by the split-view tests.
    pub fn diff(&self) -> &SplitDiff {
        &self.diff
    }

    /// The current scroll state (vertical and horizontal are both shared).
    #[allow(dead_code)] // Asserted by the split-view tests.
    pub fn document_state(&self) -> &DocumentState {
        &self.view
    }

    /// The selected text, or `None` when the selection is collapsed.
    #[allow(dead_code)] // Asserted by the split-view selection tests.
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.selection?;
        let (start, end) = selection.points();
        let text = self.diff.side_text(selection.side);
        let start_offset = self.side_offset_for_point(selection.side, start);
        let end_offset = self.side_offset_for_point(selection.side, end);
        (start_offset < end_offset)
            .then(|| text.get(start_offset..end_offset).map(str::to_string))
            .flatten()
    }

    /// How many side cells have been shaped and cached so far.
    #[allow(dead_code)] // Asserted by the split-view laziness test.
    pub fn shaped_rows(&self) -> usize {
        self.cache.borrow().rows.len()
    }

    /// Scroll to an absolute offset, clamped to the content.
    #[allow(dead_code)] // Asserted by the split-view scrolling tests.
    pub fn scroll_to(&mut self, x: f32, y: f32) -> bool {
        let before = (self.view.scroll_x, self.view.scroll_y);
        self.view.scroll_to(x, y);
        let (max_x, max_y) = self.scroll_bounds();
        self.view.clamp(max_x, max_y);
        before != (self.view.scroll_x, self.view.scroll_y)
    }

    /// Add a scroll delta, clamped to the content. Returns whether it moved.
    pub fn scroll_by(&mut self, dx: f32, dy: f32) -> bool {
        let before = (self.view.scroll_x, self.view.scroll_y);
        self.view.scroll_by(dx, dy);
        let (max_x, max_y) = self.scroll_bounds();
        self.view.clamp(max_x, max_y);
        before != (self.view.scroll_x, self.view.scroll_y)
    }

    fn scroll_bounds(&self) -> (f32, f32) {
        let (viewport_width, viewport_height) = self.cache.borrow().viewport;
        let column_width = viewport_width / 2.0;
        let old_gutter = self.gutter_width(self.diff.max_old_line_number());
        let new_gutter = self.gutter_width(self.diff.max_new_line_number());
        let available = (column_width - old_gutter)
            .min(column_width - new_gutter)
            .max(0.0);
        let content_width = self.max_line_chars as f32 * self.typography.char_width + TEXT_PADDING;
        let max_x = (content_width - available).max(0.0);
        let max_y = self
            .diff
            .max_scroll_y(viewport_height, self.typography.line_height);
        (max_x, max_y)
    }

    fn gutter_width(&self, max_line_number: u32) -> f32 {
        let digits = max_line_number.max(1).to_string().len();
        GUTTER_PADDING * 2.0
            + DECORATION_SLOT_WIDTH
            + digits as f32 * self.typography.char_width
            + TEXT_PADDING
    }

    fn side_column_left(&self, bounds: Bounds<Pixels>, side: DiffSide) -> Pixels {
        let half = bounds.size.width / 2.0;
        match side {
            DiffSide::Base => bounds.left(),
            DiffSide::Compare => bounds.left() + half,
        }
    }

    fn side_text_area(&self, bounds: Bounds<Pixels>, side: DiffSide) -> Bounds<Pixels> {
        let max_number = match side {
            DiffSide::Base => self.diff.max_old_line_number(),
            DiffSide::Compare => self.diff.max_new_line_number(),
        };
        let gutter = self.gutter_width(max_number);
        let column_left = self.side_column_left(bounds, side);
        let column_width = bounds.size.width / 2.0;
        Bounds::new(
            point(column_left + px(gutter), bounds.top()),
            size(
                (column_width - px(gutter)).max(Pixels::ZERO),
                bounds.size.height,
            ),
        )
    }

    fn row_for_y(&self, y: Pixels) -> Option<usize> {
        if self.diff.rows.is_empty() {
            return None;
        }
        let bounds = self.cache.borrow().bounds?;
        let relative = f32::from(y - bounds.top()) + self.view.scroll_y;
        let row = (relative / self.typography.line_height).floor().max(0.0) as usize;
        Some(row.min(self.diff.rows.len() - 1))
    }

    fn column_for_x(&self, x: Pixels, bounds: Bounds<Pixels>, row: usize, side: DiffSide) -> usize {
        let text_area = self.side_text_area(bounds, side);
        let local_x =
            (f32::from(x) - f32::from(text_area.left() - px(self.view.scroll_x))).max(0.0);
        let row_text = self.diff.rows[row].side_text(side);
        let cache = self.cache.borrow();
        let key = cache_key(row, side);
        let column = cache
            .rows
            .get(&key)
            .and_then(|row| row.text.as_ref())
            .map(|text| {
                match text.index_for_position(
                    point(px(local_x), px(0.0)),
                    px(self.typography.line_height),
                ) {
                    Ok(index) | Err(index) => index,
                }
            })
            .unwrap_or_else(|| (local_x / self.typography.char_width).round() as usize);
        snap_column(row_text, column)
    }

    fn point_for_position(
        &self,
        position: gpui::Point<Pixels>,
    ) -> Option<(usize, DiffSide, usize)> {
        if self.diff.rows.is_empty() {
            return None;
        }
        let bounds = self.cache.borrow().bounds?;
        let row = self.row_for_y(position.y)?;
        let side = if position.x < bounds.left() + bounds.size.width / 2.0 {
            DiffSide::Base
        } else {
            DiffSide::Compare
        };
        let column = self.column_for_x(position.x, bounds, row, side);
        Some((row, side, column))
    }

    fn side_offset_for_point(&self, side: DiffSide, point: SplitPoint) -> usize {
        if self.diff.rows.is_empty() {
            return 0;
        }
        let row = point.row.min(self.diff.rows.len() - 1);
        let mut offset = 0;
        for index in 0..row {
            offset += self.diff.rows[index].side_text(side).len() + 1;
        }
        let text = self.diff.rows[row].side_text(side);
        offset + snap_column(text, point.column)
    }

    fn side_point_for_offset(&self, side: DiffSide, offset: usize) -> SplitPoint {
        if self.diff.rows.is_empty() {
            return SplitPoint::default();
        }
        let mut remaining = offset;
        for (index, row) in self.diff.rows.iter().enumerate() {
            let text = row.side_text(side);
            if remaining <= text.len() {
                return SplitPoint {
                    row: index,
                    column: snap_column(text, remaining),
                };
            }
            remaining = remaining.saturating_sub(text.len() + 1);
        }
        let last = self.diff.rows.len() - 1;
        SplitPoint {
            row: last,
            column: self.diff.rows[last].side_text(side).len(),
        }
    }

    fn handle_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let Some((row, side, column)) = self.point_for_position(event.position) else {
            return false;
        };
        let side_text = self.diff.side_text(side);
        let offset = self.side_offset_for_point(side, SplitPoint { row, column });

        if event.modifiers.shift {
            if let Some(existing) = self.selection {
                if existing.side == side {
                    let anchor = existing.anchor;
                    let anchor_offset = self.side_offset_for_point(side, anchor);
                    self.state.update(cx, |state, _cx| {
                        state.begin_read_only_selection(
                            self.selection_key,
                            &side_text,
                            anchor_offset,
                            1,
                            false,
                        );
                        state.extend_read_only_selection(self.selection_key, &side_text, offset);
                    });
                    self.selection = Some(SplitSelection {
                        side,
                        anchor,
                        cursor: SplitPoint { row, column },
                    });
                    cx.notify();
                    return true;
                }
            }
        }

        let selection = match event.click_count {
            2 => TextSelection::word(&side_text, offset),
            3 => TextSelection::paragraph(&side_text, offset),
            _ => TextSelection::at(offset),
        };
        let range = selection.range();
        let anchor = self.side_point_for_offset(side, range.start);
        let cursor = self.side_point_for_offset(side, range.end);
        self.state.update(cx, |state, _cx| {
            state.begin_read_only_selection(
                self.selection_key,
                &side_text,
                offset,
                event.click_count,
                false,
            );
        });
        self.selection = Some(SplitSelection {
            side,
            anchor,
            cursor,
        });
        cx.notify();
        true
    }

    fn handle_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let Some(selection) = self.selection else {
            return false;
        };
        let Some(row) = self.row_for_y(event.position.y) else {
            return false;
        };
        let Some(bounds) = self.cache.borrow().bounds else {
            return false;
        };
        let side = selection.side;
        let column = self.column_for_x(event.position.x, bounds, row, side);
        let side_text = self.diff.side_text(side);
        let offset = self.side_offset_for_point(side, SplitPoint { row, column });
        self.state.update(cx, |state, _cx| {
            state.extend_read_only_selection(self.selection_key, &side_text, offset);
        });
        self.selection = Some(SplitSelection {
            side,
            anchor: selection.anchor,
            cursor: SplitPoint { row, column },
        });
        cx.notify();
        true
    }

    fn handle_mouse_up(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.end_read_only_selection_drag(self.selection_key);
        });
        let _ = cx;
    }

    fn truncated_footer(&self, theme: &Theme) -> Div {
        components::panel_footer_band(theme)
            .gap(px(theme.spacing.s1))
            .bg(theme.colors.surface)
            .debug_selector(|| "split-diff-truncated".to_string())
            .child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.warning)
                    .child("…"),
            )
            .child(
                div()
                    .text_size(px(theme.font.xs))
                    .text_color(theme.colors.muted)
                    .child(self.diff.truncated_note().unwrap_or_default()),
            )
    }

    fn empty_state(theme: &Theme) -> Div {
        components::empty_state(
            theme,
            "▤",
            "DIFF",
            "No diff rows",
            "The selected file has no text hunks to display.",
            "Read-only · select and copy",
        )
    }
}

impl Render for SplitDiffView {
    fn render(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *self.state.read(cx).theme(window.appearance());
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.bg)
            .debug_selector(|| "split-diff-view".to_string());

        if self.diff.is_empty() {
            return root.child(Self::empty_state(&theme)).into_any_element();
        }

        let labels = div()
            .h(px(28.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .border_b_1()
            .border_color(theme.colors.border)
            .text_size(px(theme.font.xs))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(theme.colors.muted)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(theme.spacing.s2))
                    .flex()
                    .items_center()
                    .border_r_1()
                    .border_color(theme.colors.border)
                    .debug_selector(|| "diff-split-old".to_string())
                    .child("Base (old)"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(theme.spacing.s2))
                    .flex()
                    .items_center()
                    .debug_selector(|| "diff-split-new".to_string())
                    .child("Compare (new)"),
            );

        let view = cx.entity();
        let prepaint_view = view.clone();
        let paint_view = view.clone();
        let prepaint_cache = self.cache.clone();
        let paint_cache = self.cache.clone();
        let body = div()
            .flex_1()
            .min_h(px(0.0))
            .relative()
            .debug_selector(|| "split-diff-body".to_string())
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _window, cx| {
                let delta = event.delta.pixel_delta(px(this.typography.line_height));
                let (dx, dy) = if event.modifiers.shift {
                    (delta.y, Pixels::ZERO)
                } else {
                    (delta.x, delta.y)
                };
                if this.scroll_by(f32::from(dx), f32::from(dy)) {
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        prepaint_split(&prepaint_view, &prepaint_cache, bounds, theme, window, cx)
                    },
                    move |bounds, frame, window, cx| {
                        register_mouse_handlers(paint_view.clone(), paint_cache.clone(), window);
                        paint_split(bounds, frame, window, cx);
                    },
                )
                .size_full(),
            );

        let mut ready = root.child(labels).child(body);
        if self.diff.truncated {
            ready = ready.child(self.truncated_footer(&theme));
        }
        ready.into_any_element()
    }
}

fn cache_key(row: usize, side: DiffSide) -> (usize, u8) {
    (
        row,
        match side {
            DiffSide::Base => 0,
            DiffSide::Compare => 1,
        },
    )
}

fn header_cache_key(row: usize) -> (usize, u8) {
    (row, 2)
}

fn snap_column(text: &str, mut column: usize) -> usize {
    column = column.min(text.len());
    while column > 0 && !text.is_char_boundary(column) {
        column -= 1;
    }
    column
}

struct SplitCellFrame {
    background: Option<Hsla>,
    glyph: Option<(WrappedLine, Pixels)>,
    number: Option<(WrappedLine, Pixels)>,
    text: Option<(WrappedLine, Pixels)>,
    selection: Vec<PaintQuad>,
}

struct SplitFrameRow {
    y: Pixels,
    header_background: Option<Hsla>,
    header: Option<(WrappedLine, Pixels)>,
    old: Option<SplitCellFrame>,
    new: Option<SplitCellFrame>,
}

struct SplitFrame {
    rows: Vec<SplitFrameRow>,
    divider_x: Pixels,
    divider_color: Hsla,
    old_text_area: Bounds<Pixels>,
    new_text_area: Bounds<Pixels>,
    line_height: Pixels,
}

#[derive(Clone)]
struct CachedSplitRow {
    revision: u64,
    glyph: Option<WrappedLine>,
    number: Option<WrappedLine>,
    text: Option<WrappedLine>,
}

#[derive(Default)]
struct SplitRowCache {
    theme: Option<Theme>,
    font: Option<(String, f32)>,
    resolved_font: Option<(String, String)>,
    rows: HashMap<(usize, u8), CachedSplitRow>,
    bounds: Option<Bounds<Pixels>>,
    viewport: (f32, f32),
}

impl SplitRowCache {
    fn clear(&mut self) {
        self.rows.clear();
    }
}

fn line_revision(line: &DocumentLine) -> u64 {
    line.revision()
}

fn text_revision(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn prepaint_split(
    view: &Entity<SplitDiffView>,
    cache: &Rc<RefCell<SplitRowCache>>,
    bounds: Bounds<Pixels>,
    theme: Theme,
    window: &mut gpui::Window,
    cx: &mut App,
) -> SplitFrame {
    let view = view.read(cx);
    let diff = &view.diff;
    let scroll = view.view;
    let typography = view.typography.clone();
    let line_height_value = typography.line_height;
    let line_height = px(line_height_value);
    let font_size = px(typography.font_size);
    let cached_font = cache.borrow().resolved_font.clone();
    let resolved_family = match cached_font {
        Some((requested, resolved)) if requested == typography.configured_family => resolved,
        _ => {
            let available = window.text_system().all_font_names();
            let resolved =
                config::resolve_terminal_font_family(&typography.configured_family, &available);
            cache.borrow_mut().resolved_font =
                Some((typography.configured_family.clone(), resolved.clone()));
            resolved
        }
    };
    let font_family: SharedString = resolved_family.into();
    let old_text_area = view.side_text_area(bounds, DiffSide::Base);
    let new_text_area = view.side_text_area(bounds, DiffSide::Compare);
    let old_column_left = view.side_column_left(bounds, DiffSide::Base);
    let new_column_left = view.side_column_left(bounds, DiffSide::Compare);
    let visible = diff.visible_range(
        scroll.scroll_y,
        line_height_value,
        f32::from(bounds.size.height),
        OVERSCAN_ROWS,
    );
    let visible_start = visible.start;
    let visible_end = visible.end;

    {
        let mut cache = cache.borrow_mut();
        let font_key = (typography.configured_family.clone(), typography.font_size);
        if cache.theme != Some(theme) || cache.font.as_ref() != Some(&font_key) {
            cache.rows.clear();
            cache.theme = Some(theme);
            cache.font = Some(font_key);
        }
        cache
            .rows
            .retain(|(row, _), _| *row >= visible_start && *row < visible_end);
        cache.bounds = Some(bounds);
        cache.viewport = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    }

    let selection_color = Hsla::from(theme.colors.accent).opacity(0.28);
    let mut rows = Vec::with_capacity(visible.len());
    for index in visible {
        let Some(row) = diff.row(index) else {
            continue;
        };
        let y = bounds.top() + px(index as f32 * line_height_value - scroll.scroll_y);
        match row {
            SplitDiffRow::HunkHeader(header) => {
                let shaped = {
                    let mut cache = cache.borrow_mut();
                    ensure_cached(
                        &mut cache,
                        header_cache_key(index),
                        text_revision(header),
                        None,
                        None,
                        Some(header),
                        LineDecoration::HunkHeader,
                        &font_family,
                        font_size,
                        window,
                        &theme,
                    )
                };
                let header = shaped
                    .text
                    .as_ref()
                    .map(|text| (text.clone(), bounds.left() + px(GUTTER_PADDING)));
                rows.push(SplitFrameRow {
                    y,
                    header_background: decoration_background(&theme, &LineDecoration::HunkHeader),
                    header,
                    old: None,
                    new: None,
                });
            }
            SplitDiffRow::Line { old, new } => {
                let old_frame = old.as_ref().map(|line| {
                    let shaped = {
                        let mut cache = cache.borrow_mut();
                        ensure_cached(
                            &mut cache,
                            cache_key(index, DiffSide::Base),
                            line_revision(line),
                            Some(line),
                            Some(LineDecoration::Removed),
                            None,
                            LineDecoration::None,
                            &font_family,
                            font_size,
                            window,
                            &theme,
                        )
                    };
                    let glyph = shaped
                        .glyph
                        .as_ref()
                        .map(|glyph| (glyph.clone(), old_column_left + px(GUTTER_PADDING)));
                    let number = shaped.number.as_ref().map(|number| {
                        (
                            number.clone(),
                            old_text_area.left()
                                - px(TEXT_PADDING)
                                - number.size(line_height).width,
                        )
                    });
                    let text = shaped
                        .text
                        .as_ref()
                        .map(|text| (text.clone(), old_text_area.left() - px(scroll.scroll_x)));
                    let selection = split_selection_quads(
                        view.selection,
                        DiffSide::Base,
                        index,
                        &line.text,
                        shaped.text.as_ref(),
                        old_text_area,
                        scroll.scroll_x,
                        y,
                        line_height,
                        selection_color,
                    );
                    SplitCellFrame {
                        background: decoration_background(&theme, &line.decoration),
                        glyph,
                        number,
                        text,
                        selection,
                    }
                });
                let new_frame = new.as_ref().map(|line| {
                    let shaped = {
                        let mut cache = cache.borrow_mut();
                        ensure_cached(
                            &mut cache,
                            cache_key(index, DiffSide::Compare),
                            line_revision(line),
                            Some(line),
                            Some(LineDecoration::Added),
                            None,
                            LineDecoration::None,
                            &font_family,
                            font_size,
                            window,
                            &theme,
                        )
                    };
                    let glyph = shaped
                        .glyph
                        .as_ref()
                        .map(|glyph| (glyph.clone(), new_column_left + px(GUTTER_PADDING)));
                    let number = shaped.number.as_ref().map(|number| {
                        (
                            number.clone(),
                            new_text_area.left()
                                - px(TEXT_PADDING)
                                - number.size(line_height).width,
                        )
                    });
                    let text = shaped
                        .text
                        .as_ref()
                        .map(|text| (text.clone(), new_text_area.left() - px(scroll.scroll_x)));
                    let selection = split_selection_quads(
                        view.selection,
                        DiffSide::Compare,
                        index,
                        &line.text,
                        shaped.text.as_ref(),
                        new_text_area,
                        scroll.scroll_x,
                        y,
                        line_height,
                        selection_color,
                    );
                    SplitCellFrame {
                        background: decoration_background(&theme, &line.decoration),
                        glyph,
                        number,
                        text,
                        selection,
                    }
                });
                rows.push(SplitFrameRow {
                    y,
                    header_background: None,
                    header: None,
                    old: old_frame,
                    new: new_frame,
                });
            }
            SplitDiffRow::NoNewline { old, new } => {
                let mut marker_frame = |marked: bool,
                                        side: DiffSide,
                                        text_area: Bounds<Pixels>|
                 -> Option<SplitCellFrame> {
                    if !marked {
                        return None;
                    }
                    let shaped = {
                        let mut cache = cache.borrow_mut();
                        ensure_cached(
                            &mut cache,
                            cache_key(index, side),
                            text_revision(NO_NEWLINE_MARKER),
                            None,
                            None,
                            Some(NO_NEWLINE_MARKER),
                            LineDecoration::None,
                            &font_family,
                            font_size,
                            window,
                            &theme,
                        )
                    };
                    let text = shaped
                        .text
                        .as_ref()
                        .map(|text| (text.clone(), text_area.left() - px(scroll.scroll_x)));
                    let selection = split_selection_quads(
                        view.selection,
                        side,
                        index,
                        NO_NEWLINE_MARKER,
                        shaped.text.as_ref(),
                        text_area,
                        scroll.scroll_x,
                        y,
                        line_height,
                        selection_color,
                    );
                    Some(SplitCellFrame {
                        background: None,
                        glyph: None,
                        number: None,
                        text,
                        selection,
                    })
                };
                rows.push(SplitFrameRow {
                    y,
                    header_background: None,
                    header: None,
                    old: marker_frame(*old, DiffSide::Base, old_text_area),
                    new: marker_frame(*new, DiffSide::Compare, new_text_area),
                });
            }
        }
    }

    SplitFrame {
        rows,
        divider_x: bounds.left() + bounds.size.width / 2.0,
        divider_color: Hsla::from(theme.colors.border),
        old_text_area,
        new_text_area,
        line_height,
    }
}

#[allow(clippy::too_many_arguments)]
fn ensure_cached(
    cache: &mut SplitRowCache,
    key: (usize, u8),
    revision: u64,
    line: Option<&DocumentLine>,
    fallback_decoration: Option<LineDecoration>,
    override_text: Option<&str>,
    override_decoration: LineDecoration,
    font_family: &SharedString,
    font_size: Pixels,
    window: &mut gpui::Window,
    theme: &Theme,
) -> CachedSplitRow {
    if let Some(row) = cache.rows.get(&key) {
        if row.revision == revision {
            return row.clone();
        }
    }

    let decoration = line
        .map(|line| line.decoration.clone())
        .or(fallback_decoration)
        .unwrap_or_else(|| override_decoration.clone());
    let glyph_text = line.map(|line| line.decoration.glyph());
    let number_text = line.and_then(|line| line.number.map(|number| number.to_string()));
    let text = override_text
        .map(str::to_string)
        .or_else(|| line.map(|line| line.text.clone()))
        .unwrap_or_default();

    let glyph = glyph_text.and_then(|glyph| {
        shape_row(
            window,
            font_family,
            glyph,
            font_size,
            Hsla::from(decoration_color(theme, &decoration)),
        )
    });
    let number = number_text.and_then(|number| {
        shape_row(
            window,
            font_family,
            &number,
            font_size,
            Hsla::from(theme.colors.muted),
        )
    });
    let text_color = match &override_decoration {
        LineDecoration::HunkHeader => theme.colors.accent,
        _ => {
            if override_text.is_some() {
                theme.colors.warning
            } else {
                theme.colors.text
            }
        }
    };
    let text = shape_row(
        window,
        font_family,
        &text,
        font_size,
        Hsla::from(text_color),
    );
    let row = CachedSplitRow {
        revision,
        glyph,
        number,
        text,
    };
    cache.rows.insert(key, row.clone());
    row
}

#[allow(clippy::too_many_arguments)]
fn split_selection_quads(
    selection: Option<SplitSelection>,
    side: DiffSide,
    row: usize,
    line_text: &str,
    shaped: Option<&WrappedLine>,
    text_area: Bounds<Pixels>,
    scroll_x: f32,
    y: Pixels,
    line_height: Pixels,
    color: Hsla,
) -> Vec<PaintQuad> {
    let Some(selection) = selection else {
        return Vec::new();
    };
    if selection.side != side {
        return Vec::new();
    }
    let (start, end) = selection.points();
    if row < start.row || row > end.row {
        return Vec::new();
    }
    let len = line_text.len();
    let from = if row == start.row {
        snap_column(line_text, start.column)
    } else {
        0
    };
    let to = if row == end.row {
        snap_column(line_text, end.column)
    } else {
        len
    };
    if len == 0 && from == to {
        return Vec::new();
    }
    let x_from = shaped
        .and_then(|text| text.position_for_index(from, line_height))
        .map(|position| position.x)
        .unwrap_or(Pixels::ZERO);
    let x_to = if row < end.row {
        text_area.size.width
    } else {
        shaped
            .and_then(|text| text.position_for_index(to, line_height))
            .map(|position| position.x)
            .unwrap_or(Pixels::ZERO)
    };
    if x_to <= x_from && row == end.row {
        return Vec::new();
    }

    let left = (text_area.left() - px(scroll_x) + x_from)
        .max(text_area.left())
        .min(text_area.right());
    let right = if row < end.row {
        text_area.right()
    } else {
        (text_area.left() - px(scroll_x) + x_to)
            .max(left)
            .min(text_area.right())
    };
    vec![fill(
        Bounds::from_corners(point(left, y), point(right, y + line_height)),
        color,
    )]
}

fn paint_split(bounds: Bounds<Pixels>, frame: SplitFrame, window: &mut gpui::Window, cx: &mut App) {
    let line_height = frame.line_height;
    let half_width = bounds.size.width / 2.0;
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for row in &frame.rows {
            if let Some(background) = row.header_background {
                window.paint_quad(fill(
                    Bounds::from_corners(
                        point(bounds.left(), row.y),
                        point(bounds.right(), row.y + line_height),
                    ),
                    background,
                ));
            }
            for (cell, column_left) in [
                (&row.old, bounds.left()),
                (&row.new, bounds.left() + half_width),
            ] {
                let Some(cell) = cell else {
                    continue;
                };
                if let Some(background) = cell.background {
                    window.paint_quad(fill(
                        Bounds::from_corners(
                            point(column_left, row.y),
                            point(column_left + half_width, row.y + line_height),
                        ),
                        background,
                    ));
                }
            }
            if row.header_background.is_none() {
                window.paint_quad(fill(
                    Bounds::from_corners(
                        point(frame.divider_x, row.y),
                        point(frame.divider_x + px(1.0), row.y + line_height),
                    ),
                    frame.divider_color,
                ));
            }
            for cell in [&row.old, &row.new].into_iter().flatten() {
                for quad in &cell.selection {
                    window.paint_quad(quad.clone());
                }
                if let Some((glyph, x)) = &cell.glyph {
                    glyph
                        .paint(
                            point(*x, row.y),
                            line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .ok();
                }
                if let Some((number, x)) = &cell.number {
                    number
                        .paint(
                            point(*x, row.y),
                            line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .ok();
                }
            }
            if let Some((header, x)) = &row.header {
                header
                    .paint(
                        point(*x, row.y),
                        line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .ok();
            }
        }

        window.with_content_mask(
            Some(ContentMask {
                bounds: frame.old_text_area,
            }),
            |window| {
                for row in &frame.rows {
                    if let Some((text, x)) = row.old.as_ref().and_then(|cell| cell.text.as_ref()) {
                        text.paint(
                            point(*x, row.y),
                            line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .ok();
                    }
                }
            },
        );
        window.with_content_mask(
            Some(ContentMask {
                bounds: frame.new_text_area,
            }),
            |window| {
                for row in &frame.rows {
                    if let Some((text, x)) = row.new.as_ref().and_then(|cell| cell.text.as_ref()) {
                        text.paint(
                            point(*x, row.y),
                            line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .ok();
                    }
                }
            },
        );
    });
}

fn register_mouse_handlers(
    view: Entity<SplitDiffView>,
    cache: Rc<RefCell<SplitRowCache>>,
    window: &mut gpui::Window,
) {
    let down_view = view.clone();
    let down_cache = cache.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, _window, cx| {
        if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
            return;
        }
        let inside = down_cache
            .borrow()
            .bounds
            .is_some_and(|bounds| bounds.contains(&event.position));
        if !inside {
            return;
        }
        if down_view.update(cx, |view, cx| view.handle_mouse_down(event, cx)) {
            cx.stop_propagation();
        }
    });

    let drag_view = view.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, _phase, _window, cx| {
        if !event.dragging() {
            return;
        }
        let key = drag_view.read(cx).selection_key;
        if drag_view
            .read(cx)
            .state
            .read(cx)
            .read_only_selection_dragging()
            != Some(key)
        {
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
        view.update(cx, |view, cx| view.handle_mouse_up(cx));
    });
}

fn selection_key_for(cx: &Context<SplitDiffView>) -> u64 {
    (9_000 + cx.entity_id().as_u64() % 1_000) * SELECTION_SCOPE_STRIDE + 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        div, point, px, size, AppContext, Bounds, Modifiers, MouseButton, Render, TestAppContext,
        VisualTestContext, Window, WindowBounds, WindowOptions,
    };

    use crate::diff::{SplitDiff, SplitDiffRow};
    use crate::document::{DocumentLine, LineDecoration};

    struct Probe {
        view: Entity<SplitDiffView>,
    }

    impl Render for Probe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.view.clone())
        }
    }

    fn client_state(cx: &mut TestAppContext) -> Entity<ClientState> {
        cx.update(|cx| cx.new(|_| ClientState::test_instance()))
    }

    fn open_view(
        cx: &mut TestAppContext,
        state: Entity<ClientState>,
        diff: SplitDiff,
        window_size: (f32, f32),
    ) -> (Entity<SplitDiffView>, VisualTestContext) {
        let view = cx.update(|cx| {
            cx.new(|cx| {
                let mut view = SplitDiffView::new(state, cx);
                view.set_diff(diff);
                view
            })
        });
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

    fn paired_line(number: u32, text: &str) -> SplitDiffRow {
        SplitDiffRow::Line {
            old: Some(DocumentLine::new(
                Some(number),
                text,
                LineDecoration::Context,
            )),
            new: Some(DocumentLine::new(
                Some(number),
                text,
                LineDecoration::Context,
            )),
        }
    }

    #[gpui::test]
    fn split_view_labels_both_columns_and_shapes_only_visible_rows(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let mut rows = vec![SplitDiffRow::HunkHeader(
            "@@ -1,2000 +1,2000 @@".to_string(),
        )];
        for number in 1..=2_000 {
            rows.push(paired_line(number, &format!("line {number}")));
        }
        let (view, mut cx) = open_view(cx, state, SplitDiff::new(rows, false), (800.0, 300.0));

        assert!(cx.debug_bounds("split-diff-view").is_some());
        assert!(cx.debug_bounds("diff-split-old").is_some());
        assert!(cx.debug_bounds("diff-split-new").is_some());
        assert!(cx.debug_bounds("split-diff-body").is_some());

        let shaped = cx.update(|_window, cx| view.read(cx).shaped_rows());
        assert!(shaped > 0, "the visible rows are shaped");
        assert!(
            shaped < 64,
            "a 2,001-row split diff must not shape the whole file (shaped {shaped})"
        );

        cx.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.scroll_to(0.0, 1_000_000.0);
                cx.notify();
            })
        });
        cx.run_until_parked();
        let shaped = cx.update(|_window, cx| view.read(cx).shaped_rows());
        assert!(
            shaped < 64,
            "the cache stays bounded after scrolling (shaped {shaped})"
        );
        assert_eq!(
            cx.update(|_window, cx| view.read(cx).diff().row_count()),
            2_001
        );
    }

    #[gpui::test]
    fn split_view_shares_horizontal_and_vertical_scroll(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let mut rows = vec![SplitDiffRow::HunkHeader("@@ -1,40 +1,40 @@".to_string())];
        for number in 1..=40 {
            rows.push(paired_line(
                number,
                &format!("{} {number}", "x".repeat(200)),
            ));
        }
        let (view, mut cx) = open_view(cx, state, SplitDiff::new(rows, true), (500.0, 260.0));

        assert!(cx.debug_bounds("split-diff-truncated").is_some());
        assert!(
            cx.update(|_window, cx| { view.update(cx, |view, _cx| view.scroll_to(120.0, 180.0)) })
        );
        let scroll = cx.update(|_window, cx| *view.read(cx).document_state());
        assert_eq!(scroll.scroll_x, 120.0);
        assert_eq!(scroll.scroll_y, 180.0);

        cx.update(|_window, cx| {
            view.update(cx, |view, _cx| {
                view.scroll_to(1_000_000.0, 1_000_000.0);
            })
        });
        let clamped = cx.update(|_window, cx| *view.read(cx).document_state());
        assert!(clamped.scroll_x > 120.0);
        assert!(clamped.scroll_x < 1_000_000.0);
        assert!(clamped.scroll_y > 180.0);
        assert!(clamped.scroll_y < 1_000_000.0);
    }

    #[gpui::test]
    fn split_view_drag_selects_and_copies_one_side(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let diff = SplitDiff::new(
            vec![paired_line(1, "alpha beta"), paired_line(2, "gamma delta")],
            false,
        );
        let (view, mut cx) = open_view(cx, state.clone(), diff, (640.0, 260.0));
        let bounds = cx
            .debug_bounds("split-diff-body")
            .expect("the split body is laid out");
        let start = point(bounds.left() + px(70.0), bounds.top() + px(8.0));
        let end = point(bounds.left() + px(105.0), bounds.top() + px(8.0));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();

        let selected = cx.update(|_window, cx| view.read(cx).selected_text());
        assert!(
            selected
                .as_deref()
                .is_some_and(|text| !text.is_empty() && "alpha beta".contains(text)),
            "the drag selected text from the base column: {selected:?}"
        );
        let copied =
            cx.update(|_window, cx| state.update(cx, |state, cx| state.copy_selection(cx)));
        assert!(copied);
        let clipboard =
            cx.update(|_window, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(clipboard, selected);
    }
}
