//! The shared read-only document element.
//!
//! It paints monospace rows with a line-number gutter, horizontal scrolling,
//! selection and copy, and lazily shapes only the visible rows. The pure model
//! (lines, decorations, truncation and selection text) lives in
//! [`crate::document`]; this module owns the GPUI paint/hit-test layer.
//!
//! The view is deliberately not an editor and not the terminal renderer. It
//! serves unified diff hunks now and a read-only file preview later
//! (docs/design/workspace-ui.md §6).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, App, Bounds, ContentMask, Context,
    DispatchPhase, Div, Entity, FocusHandle, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PaintQuad, Pixels, Render, ScrollWheelEvent, SharedString, TextAlign, TextRun,
    TextStyle, WrappedLine,
};

use crate::components;
use crate::config::{self, EditorConfig};
use crate::document::{
    Document, DocumentLine, DocumentPoint, DocumentState, LineDecoration, Selection,
};
use crate::selection::{TextSelection, SELECTION_SCOPE_STRIDE};
use crate::state::ClientState;
use crate::syntax::SyntaxClass;
use crate::theme::Theme;

/// Left/right padding inside the gutter.
pub(crate) const GUTTER_PADDING: f32 = 8.0;

/// The gutter slot reserved for the decoration glyph.
pub(crate) const DECORATION_SLOT_WIDTH: f32 = 18.0;

/// Padding between the gutter and the text column.
pub(crate) const TEXT_PADDING: f32 = 8.0;

/// Rows shaped beyond each edge of the viewport.
pub(crate) const OVERSCAN_ROWS: usize = 3;

/// The metrics derived from the saved editor/document typography.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DocumentTypography {
    pub(crate) configured_family: String,
    pub(crate) font_size: f32,
    pub(crate) line_height: f32,
    pub(crate) char_width: f32,
}

impl DocumentTypography {
    pub(crate) fn from_editor(editor: &EditorConfig) -> Self {
        let family = editor.font_family.trim();
        let configured_family = if family.is_empty() {
            config::DEFAULT_EDITOR_FONT_FAMILY.to_string()
        } else {
            family.to_string()
        };
        let font_size = config::validate_editor_font_size(editor.font_size)
            .unwrap_or(config::DEFAULT_EDITOR_FONT_SIZE);
        Self {
            configured_family,
            font_size,
            line_height: config::editor_line_height(font_size),
            char_width: config::editor_char_width(font_size),
        }
    }
}

/// The status of the document surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentStatus {
    /// No document has been selected.
    Empty,
    /// The document is being fetched.
    Loading,
    /// The document could not be loaded.
    Error(String),
    /// A document is ready to paint.
    Ready,
}

/// A read-only document view.
///
/// The view owns its scroll/selection state and a shared row cache, while the
/// clipboard selection is mirrored into [`ClientState`] so the shell's global
/// `Cmd/Ctrl+C` and `Cmd/Ctrl+A` work without a focused text field.
pub struct DocumentView {
    state: Entity<ClientState>,
    document: Document,
    status: DocumentStatus,
    view: DocumentState,
    cache: Rc<RefCell<RowCache>>,
    selection_key: u64,
    max_line_chars: usize,
    typography: DocumentTypography,
    error_copy_focus: FocusHandle,
}

impl DocumentView {
    /// An empty document surface.
    pub fn new(state: Entity<ClientState>, cx: &mut Context<Self>) -> Self {
        let typography = DocumentTypography::from_editor(state.read(cx).editor_config());
        let view = Self {
            state: state.clone(),
            document: Document::default(),
            status: DocumentStatus::Empty,
            view: DocumentState::default(),
            cache: Rc::new(RefCell::new(RowCache::default())),
            selection_key: selection_key_for(cx),
            max_line_chars: 0,
            typography,
            error_copy_focus: cx.focus_handle().tab_index(20).tab_stop(true),
        };
        cx.observe(&state, |this, _state, cx| {
            if this.sync_typography(cx) {
                let (max_x, max_y) = this.scroll_bounds();
                this.view.clamp(max_x, max_y);
                cx.notify();
            }
        })
        .detach();
        view
    }

    /// Re-read the configured editor typography and invalidate the shaped-row
    /// cache when it changed. Returns whether the metrics changed.
    fn sync_typography(&mut self, cx: &mut Context<Self>) -> bool {
        let editor = self.state.read(cx).editor_config().clone();
        let typography = DocumentTypography::from_editor(&editor);
        if self.typography == typography {
            return false;
        }
        self.typography = typography;
        self.cache.borrow_mut().clear();
        true
    }

    /// The configured editor/document font family.
    pub fn font_family(&self) -> &str {
        &self.typography.configured_family
    }

    /// The configured editor/document font size in pixels.
    pub fn font_size(&self) -> f32 {
        self.typography.font_size
    }

    /// The row height derived from the configured font size.
    pub fn line_height(&self) -> f32 {
        self.typography.line_height
    }

    /// The estimated character advance derived from the configured font size.
    pub fn char_width(&self) -> f32 {
        self.typography.char_width
    }

    /// The family the visible rows were last shaped with, if any.
    pub fn shaping_font(&self) -> Option<(String, f32)> {
        self.cache
            .borrow()
            .font
            .as_ref()
            .map(|font| (font.family.to_string(), font.font_size))
    }

    /// How many times the shaped-row cache has been cleared (tests).
    #[cfg(test)]
    pub fn cache_generation(&self) -> u64 {
        self.cache.borrow().generation
    }

    /// A surface that is ready to paint `document`.
    pub fn with_document(
        state: Entity<ClientState>,
        document: Document,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new(state, cx);
        view.set_document(document);
        view
    }

    /// Replace the document and reset scroll/selection/cache.
    pub fn set_document(&mut self, document: Document) {
        self.max_line_chars = document.max_line_chars();
        self.document = document;
        self.status = DocumentStatus::Ready;
        self.view = DocumentState::default();
        self.cache.borrow_mut().clear();
    }

    /// Show the calm empty state.
    pub fn set_empty(&mut self) {
        self.document = Document::default();
        self.max_line_chars = 0;
        self.status = DocumentStatus::Empty;
        self.view = DocumentState::default();
        self.cache.borrow_mut().clear();
    }

    /// Show the calm loading state.
    pub fn set_loading(&mut self) {
        self.document = Document::default();
        self.max_line_chars = 0;
        self.status = DocumentStatus::Loading;
        self.view = DocumentState::default();
        self.cache.borrow_mut().clear();
    }

    /// Show the calm error state with a copyable message.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.document = Document::default();
        self.max_line_chars = 0;
        self.status = DocumentStatus::Error(message.into());
        self.view = DocumentState::default();
        self.cache.borrow_mut().clear();
    }

    /// The current status.
    pub fn status(&self) -> &DocumentStatus {
        &self.status
    }

    /// The current document (empty in the non-ready states).
    pub fn document(&self) -> &Document {
        &self.document
    }

    /// The current scroll/selection state.
    pub fn document_state(&self) -> &DocumentState {
        &self.view
    }

    /// The current selection, if any.
    pub fn selection(&self) -> Option<Selection> {
        self.view.selection
    }

    /// The selected text, or `None` when the selection is collapsed.
    pub fn selected_text(&self) -> Option<String> {
        self.view
            .selection
            .as_ref()
            .and_then(|selection| self.document.selection_text(selection))
    }

    /// How many rows have been shaped and cached so far.
    ///
    /// The laziness test uses this: a 5,000-line document must leave the cache
    /// near the visible row count instead of shaping the whole file.
    pub fn shaped_rows(&self) -> usize {
        self.cache.borrow().rows.len()
    }

    /// Scroll to an absolute offset, clamped to the content.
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
        let char_width = self.typography.char_width;
        let content_width = gutter_width(&self.document, char_width)
            + self.max_line_chars as f32 * char_width
            + TEXT_PADDING;
        let max_x = (content_width - viewport_width).max(0.0);
        let max_y = self
            .document
            .max_scroll_y(viewport_height, self.typography.line_height);
        (max_x, max_y)
    }

    fn point_for_position(&self, position: gpui::Point<Pixels>) -> Option<DocumentPoint> {
        if self.document.lines.is_empty() {
            return None;
        }
        let bounds = self.cache.borrow().bounds?;
        let line_height = self.typography.line_height;
        let char_width = self.typography.char_width;
        let relative_y = f32::from(position.y - bounds.top()) + self.view.scroll_y;
        let row = (relative_y / line_height).floor().max(0.0) as usize;
        let row = row.min(self.document.lines.len() - 1);

        let text_left = f32::from(bounds.left()) + gutter_width(&self.document, char_width)
            - self.view.scroll_x;
        let local_x = (f32::from(position.x) - text_left).max(0.0);
        let column = {
            let cache = self.cache.borrow();
            cache
                .rows
                .get(&row)
                .and_then(|row| row.text.as_ref())
                .map(|text| {
                    match text.index_for_position(point(px(local_x), px(0.0)), px(line_height)) {
                        Ok(index) | Err(index) => index,
                    }
                })
                .unwrap_or_else(|| (local_x / char_width).round() as usize)
        };
        let line = &self.document.lines[row];
        Some(DocumentPoint::new(row, line.clamp_column(column)))
    }

    fn handle_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(point) = self.point_for_position(event.position) else {
            return false;
        };
        let text = self.document.text();
        let offset = self.document.offset_for_point(point);

        if event.modifiers.shift {
            if let Some(existing) = self.view.selection {
                let anchor_offset = self.document.offset_for_point(existing.anchor);
                self.state.update(cx, |state, _cx| {
                    state.begin_read_only_selection(
                        self.selection_key,
                        &text,
                        anchor_offset,
                        1,
                        false,
                    );
                    state.extend_read_only_selection(self.selection_key, &text, offset);
                });
                self.view.selection = Some(Selection::new(existing.anchor, point));
                cx.notify();
                return true;
            }
        }

        self.state.update(cx, |state, _cx| {
            state.begin_read_only_selection(
                self.selection_key,
                &text,
                offset,
                event.click_count,
                false,
            );
        });
        let selection = match event.click_count {
            2 => TextSelection::word(&text, offset),
            3 => TextSelection::paragraph(&text, offset),
            _ => TextSelection::at(offset),
        };
        let range = selection.range();
        self.view.selection = Some(Selection::new(
            self.document.point_for_offset(range.start),
            self.document.point_for_offset(range.end),
        ));
        cx.notify();
        true
    }

    fn handle_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let Some(selection) = self.view.selection else {
            return false;
        };
        let Some(point) = self.point_for_position(event.position) else {
            return false;
        };
        let text = self.document.text();
        let offset = self.document.offset_for_point(point);
        self.state.update(cx, |state, _cx| {
            state.extend_read_only_selection(self.selection_key, &text, offset);
        });
        self.view.selection = Some(Selection::new(selection.anchor, point));
        cx.notify();
        true
    }

    fn handle_mouse_up(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, _cx| {
            state.end_read_only_selection_drag(self.selection_key);
        });
    }

    fn error_state(&self, theme: &Theme, message: String, cx: &mut Context<Self>) -> Div {
        let body = message.clone();
        let copy = components::copy_button(
            theme,
            "document-error-copy",
            "Copy error",
            &self.error_copy_focus,
        )
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.state
                .update(cx, |state, cx| state.copy_text(message.clone(), cx));
        }));
        components::empty_state(
            theme,
            "!",
            "DOCUMENT",
            "The document could not be loaded",
            &body,
            "Copy the error or try the source again",
        )
        .child(copy)
    }

    fn truncated_footer(&self, theme: &Theme) -> Div {
        components::panel_footer_band(theme)
            .gap(px(theme.spacing.s1))
            .bg(theme.colors.surface)
            .debug_selector(|| "document-truncated".to_string())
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
                    .child(self.document.truncated_note().unwrap_or_default()),
            )
    }

    fn empty_state(theme: &Theme, empty_document: bool) -> Div {
        if empty_document {
            components::empty_state(
                theme,
                "▤",
                "DOCUMENT",
                "This document is empty",
                "The producer returned no lines to display.",
                "Read-only · select and copy",
            )
        } else {
            components::empty_state(
                theme,
                "▤",
                "DOCUMENT",
                "No document open",
                "Open a file from Changes or the Files panel to read it here.",
                "Read-only · select and copy",
            )
        }
    }
}

impl Render for DocumentView {
    fn render(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.sync_typography(cx) {
            let (max_x, max_y) = self.scroll_bounds();
            self.view.clamp(max_x, max_y);
        }
        let theme = *self.state.read(cx).theme(window.appearance());
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.colors.bg)
            .debug_selector(|| "document-view".to_string());

        match &self.status {
            DocumentStatus::Empty => root
                .child(Self::empty_state(&theme, false))
                .into_any_element(),
            DocumentStatus::Loading => root
                .child(components::animated_empty_state(
                    &theme,
                    "◐",
                    true,
                    "DOCUMENT",
                    "Loading the document…",
                    "The file contents will appear as soon as the daemon replies.",
                    "Read-only · select and copy",
                ))
                .into_any_element(),
            DocumentStatus::Error(message) => {
                let message = message.clone();
                root.child(self.error_state(&theme, message, cx))
                    .into_any_element()
            }
            DocumentStatus::Ready if self.document.lines.is_empty() => root
                .child(Self::empty_state(&theme, true))
                .into_any_element(),
            DocumentStatus::Ready => {
                let view = cx.entity();
                let prepaint_view = view.clone();
                let paint_view = view.clone();
                let prepaint_cache = self.cache.clone();
                let paint_cache = self.cache.clone();
                let body = div()
                    .flex_1()
                    .min_h(px(0.0))
                    .relative()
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
                                prepaint_document(
                                    &prepaint_view,
                                    &prepaint_cache,
                                    bounds,
                                    theme,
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
                                paint_document(bounds, frame, window, cx);
                            },
                        )
                        .size_full(),
                    );

                let mut ready = root.child(body);
                if self.document.truncated {
                    ready = ready.child(self.truncated_footer(&theme));
                }
                ready.into_any_element()
            }
        }
    }
}

/// The gutter width for the document's widest line number.
fn gutter_width(document: &Document, char_width: f32) -> f32 {
    let digits = document.max_line_number().max(1).to_string().len();
    GUTTER_PADDING * 2.0 + DECORATION_SLOT_WIDTH + digits as f32 * char_width + TEXT_PADDING
}

/// One shaped row ready to paint.
struct FrameRow {
    y: Pixels,
    background: Option<Hsla>,
    glyph: Option<(WrappedLine, Pixels)>,
    number: Option<(WrappedLine, Pixels)>,
    text: Option<(WrappedLine, Pixels)>,
    selection: Vec<PaintQuad>,
}

/// The rows and geometry captured during prepaint.
struct DocumentFrame {
    rows: Vec<FrameRow>,
    text_area: Bounds<Pixels>,
    line_height: Pixels,
}

/// A shaped row cached by its [`crate::document::DocumentLine::revision`].
#[derive(Clone)]
struct CachedRow {
    revision: u64,
    glyph: Option<WrappedLine>,
    number: Option<WrappedLine>,
    text: Option<WrappedLine>,
}

/// The resolved font metrics a cached row was shaped with.
#[derive(Clone, Debug, PartialEq)]
struct ShapingFont {
    family: SharedString,
    font_size: f32,
    line_height: f32,
}

/// Shaped rows plus the last painted geometry.
#[derive(Default)]
struct RowCache {
    theme: Option<Theme>,
    font: Option<ShapingFont>,
    resolved_font: Option<(String, String)>,
    rows: HashMap<usize, CachedRow>,
    bounds: Option<Bounds<Pixels>>,
    viewport: (f32, f32),
    generation: u64,
}

impl RowCache {
    fn clear(&mut self) {
        self.rows.clear();
        self.generation = self.generation.wrapping_add(1);
    }
}

fn prepaint_document(
    view: &Entity<DocumentView>,
    cache: &Rc<RefCell<RowCache>>,
    bounds: Bounds<Pixels>,
    theme: Theme,
    window: &mut gpui::Window,
    cx: &mut App,
) -> DocumentFrame {
    let view = view.read(cx);
    let document = &view.document;
    let scroll = view.view;
    let typography = view.typography.clone();
    let line_height = px(typography.line_height);
    let gutter = gutter_width(document, typography.char_width);
    let text_left = bounds.left() + px(gutter);
    let text_width = (bounds.size.width - px(gutter)).max(Pixels::ZERO);
    let text_area = Bounds::new(
        point(text_left, bounds.top()),
        size(text_width, bounds.size.height),
    );
    let visible = document.visible_range(
        scroll.scroll_y,
        typography.line_height,
        f32::from(bounds.size.height),
        OVERSCAN_ROWS,
    );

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
    let shaping_font = ShapingFont {
        family: resolved_family.into(),
        font_size: typography.font_size,
        line_height: typography.line_height,
    };
    {
        let mut cache = cache.borrow_mut();
        if cache.theme != Some(theme) || cache.font.as_ref() != Some(&shaping_font) {
            cache.clear();
            cache.theme = Some(theme);
            cache.font = Some(shaping_font.clone());
        }
        cache.bounds = Some(bounds);
        cache.viewport = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    }

    let mut rows = Vec::with_capacity(visible.len());
    for index in visible {
        let line = &document.lines[index];
        let shaped = {
            let mut cache = cache.borrow_mut();
            ensure_row(&mut cache, index, line, &shaping_font, window, &theme)
        };
        let y = bounds.top() + px(index as f32 * typography.line_height - scroll.scroll_y);
        let glyph = shaped
            .glyph
            .as_ref()
            .map(|glyph| (glyph.clone(), bounds.left() + px(GUTTER_PADDING)));
        let number = shaped.number.as_ref().map(|number| {
            (
                number.clone(),
                text_left - px(TEXT_PADDING) - number.size(line_height).width,
            )
        });
        let text = shaped
            .text
            .as_ref()
            .map(|text| (text.clone(), text_area.left() - px(scroll.scroll_x)));
        let selection = selection_quads(
            document,
            scroll.selection,
            index,
            shaped.text.as_ref(),
            text_area,
            scroll.scroll_x,
            y,
            line_height,
            Hsla::from(theme.colors.accent).opacity(0.28),
        );
        rows.push(FrameRow {
            y,
            background: decoration_background(&theme, &line.decoration),
            glyph,
            number,
            text,
            selection,
        });
    }

    DocumentFrame {
        rows,
        text_area,
        line_height,
    }
}

fn ensure_row(
    cache: &mut RowCache,
    index: usize,
    line: &crate::document::DocumentLine,
    font: &ShapingFont,
    window: &mut gpui::Window,
    theme: &Theme,
) -> CachedRow {
    let revision = line.revision();
    if let Some(row) = cache.rows.get(&index) {
        if row.revision == revision {
            return row.clone();
        }
    }
    let font_size = px(font.font_size);
    let glyph = shape_row(
        window,
        &font.family,
        line.decoration.glyph(),
        font_size,
        Hsla::from(decoration_color(theme, &line.decoration)),
    );
    let number = line.number.and_then(|number| {
        shape_row(
            window,
            &font.family,
            &number.to_string(),
            font_size,
            Hsla::from(theme.colors.muted),
        )
    });
    let text = shape_document_row(window, &font.family, line, font_size, theme);
    let row = CachedRow {
        revision,
        glyph,
        number,
        text,
    };
    cache.rows.insert(index, row.clone());
    row
}

fn shape_document_row(
    window: &mut gpui::Window,
    font_family: &SharedString,
    line: &DocumentLine,
    font_size: Pixels,
    theme: &Theme,
) -> Option<WrappedLine> {
    if line.text.is_empty() {
        return None;
    }
    if line.spans.is_empty() {
        return shape_row(
            window,
            font_family,
            &line.text,
            font_size,
            Hsla::from(theme.colors.text),
        );
    }
    let base = TextStyle {
        font_family: font_family.clone(),
        font_size: font_size.into(),
        color: Hsla::from(theme.colors.text),
        ..TextStyle::default()
    };
    let mut runs: Vec<TextRun> = Vec::new();
    let mut cursor = 0usize;
    for span in &line.spans {
        let start = span.start.max(cursor);
        let end = span.end.min(line.text.len());
        if start >= end || start < cursor {
            continue;
        }
        if start > cursor {
            runs.push(base.to_run(start - cursor));
        }
        let mut style = base.clone();
        style.color = Hsla::from(syntax_color(theme, span.class));
        runs.push(style.to_run(end - start));
        cursor = end;
    }
    if cursor < line.text.len() {
        runs.push(base.to_run(line.text.len() - cursor));
    }
    if runs.is_empty() {
        return None;
    }
    let text: SharedString = line.text.clone().into();
    window
        .text_system()
        .shape_text(text, font_size, &runs, None, None)
        .ok()?
        .into_iter()
        .next()
}

/// Map a semantic token class to the active theme's syntax palette.
pub fn syntax_color(theme: &Theme, class: SyntaxClass) -> gpui::Rgba {
    match class {
        SyntaxClass::Plain => theme.colors.text,
        SyntaxClass::Keyword => theme.syntax.keyword,
        SyntaxClass::String => theme.syntax.string,
        SyntaxClass::Number => theme.syntax.number,
        SyntaxClass::Comment => theme.syntax.comment,
        SyntaxClass::TypeName => theme.syntax.type_name,
        SyntaxClass::Function => theme.syntax.function,
        SyntaxClass::Key => theme.syntax.key,
        SyntaxClass::Punctuation => theme.syntax.punctuation,
    }
}

pub(crate) fn shape_row(
    window: &mut gpui::Window,
    font_family: &SharedString,
    text: &str,
    font_size: Pixels,
    color: Hsla,
) -> Option<WrappedLine> {
    if text.is_empty() {
        return None;
    }
    let text: SharedString = text.to_string().into();
    let style = TextStyle {
        font_family: font_family.clone(),
        font_size: font_size.into(),
        color,
        ..TextStyle::default()
    };
    let run = style.to_run(text.len());
    window
        .text_system()
        .shape_text(text, font_size, &[run], None, None)
        .ok()?
        .into_iter()
        .next()
}

pub(crate) fn decoration_color(theme: &Theme, decoration: &LineDecoration) -> gpui::Rgba {
    match decoration {
        LineDecoration::None | LineDecoration::Context => theme.colors.muted,
        LineDecoration::Added => theme.colors.success,
        LineDecoration::Removed => theme.colors.danger,
        LineDecoration::HunkHeader => theme.colors.accent,
        LineDecoration::Future(diagnostic) => match diagnostic.severity {
            crate::document::DiagnosticSeverity::Error => theme.colors.danger,
            crate::document::DiagnosticSeverity::Warning => theme.colors.warning,
            crate::document::DiagnosticSeverity::Info => theme.colors.accent,
            crate::document::DiagnosticSeverity::Hint => theme.colors.muted,
        },
    }
}

pub(crate) fn decoration_background(theme: &Theme, decoration: &LineDecoration) -> Option<Hsla> {
    let color = match decoration {
        LineDecoration::Added => theme.colors.success,
        LineDecoration::Removed => theme.colors.danger,
        LineDecoration::HunkHeader => theme.colors.accent,
        LineDecoration::Future(diagnostic) => match diagnostic.severity {
            crate::document::DiagnosticSeverity::Error => theme.colors.danger,
            crate::document::DiagnosticSeverity::Warning => theme.colors.warning,
            crate::document::DiagnosticSeverity::Info => theme.colors.accent,
            crate::document::DiagnosticSeverity::Hint => theme.colors.muted,
        },
        LineDecoration::None | LineDecoration::Context => return None,
    };
    Some(Hsla::from(color).opacity(0.08))
}

#[allow(clippy::too_many_arguments)]
fn selection_quads(
    document: &Document,
    selection: Option<Selection>,
    index: usize,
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
    let (start, end) = selection.points();
    if index < start.line || index > end.line {
        return Vec::new();
    }
    let line = &document.lines[index];
    let len = line.text.len();
    let from = if index == start.line {
        line.clamp_column(start.column)
    } else {
        0
    };
    let to = if index == end.line {
        line.clamp_column(end.column)
    } else {
        len
    };

    let x_from = shaped
        .and_then(|text| text.position_for_index(from, line_height))
        .map(|position| position.x)
        .unwrap_or(Pixels::ZERO);
    let x_to = if index < end.line {
        text_area.size.width
    } else {
        shaped
            .and_then(|text| text.position_for_index(to, line_height))
            .map(|position| position.x)
            .unwrap_or(Pixels::ZERO)
    };
    if x_to <= x_from && index == end.line {
        return Vec::new();
    }

    let left = (text_area.left() - px(scroll_x) + x_from)
        .max(text_area.left())
        .min(text_area.right());
    let right = if index < end.line {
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

fn paint_document(
    bounds: Bounds<Pixels>,
    frame: DocumentFrame,
    window: &mut gpui::Window,
    cx: &mut App,
) {
    let line_height = frame.line_height;
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for row in &frame.rows {
            if let Some(background) = row.background {
                window.paint_quad(fill(
                    Bounds::from_corners(
                        point(bounds.left(), row.y),
                        point(bounds.right(), row.y + line_height),
                    ),
                    background,
                ));
            }
            for quad in &row.selection {
                window.paint_quad(quad.clone());
            }
            if let Some((glyph, x)) = &row.glyph {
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
            if let Some((number, x)) = &row.number {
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

        window.with_content_mask(
            Some(ContentMask {
                bounds: frame.text_area,
            }),
            |window| {
                for row in &frame.rows {
                    if let Some((text, x)) = &row.text {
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
    view: Entity<DocumentView>,
    cache: Rc<RefCell<RowCache>>,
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

/// Keep document selection scopes out of the Markdown/feed key range.
fn selection_key_for(cx: &Context<DocumentView>) -> u64 {
    (9_000 + cx.entity_id().as_u64() % 1_000) * SELECTION_SCOPE_STRIDE + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        div, point, px, size, AppContext, Bounds, Modifiers, MouseButton, Render, ScrollDelta,
        TestAppContext, TouchPhase, VisualTestContext, Window, WindowBounds, WindowOptions,
    };

    use crate::document::Document;

    struct Probe {
        view: Entity<DocumentView>,
    }

    impl Render for Probe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.view.clone())
        }
    }

    fn open_view(
        cx: &mut TestAppContext,
        state: Entity<ClientState>,
        document: Option<Document>,
        window_size: (f32, f32),
    ) -> (Entity<DocumentView>, VisualTestContext) {
        let view = cx.update(|cx| match document {
            Some(document) => cx.new(|cx| DocumentView::with_document(state, document, cx)),
            None => cx.new(|cx| DocumentView::new(state, cx)),
        });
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
        for _ in 0..3 {
            cx.run_until_parked();
        }
        (view, cx)
    }

    fn client_state(cx: &mut TestAppContext) -> Entity<ClientState> {
        cx.update(|cx| cx.new(|_| ClientState::test_instance()))
    }

    #[gpui::test]
    fn empty_loading_and_error_states_render(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let (view, mut cx) = open_view(cx, state.clone(), None, (480.0, 320.0));
        assert_eq!(
            cx.update(|_window, cx| view.read(cx).status().clone()),
            DocumentStatus::Empty
        );

        cx.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.set_loading();
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, cx| view.read(cx).status().clone()),
            DocumentStatus::Loading
        );

        cx.update(|_window, cx| {
            view.update(cx, |view, cx| {
                view.set_error("the daemon returned a binary file");
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, cx| view.read(cx).status().clone()),
            DocumentStatus::Error("the daemon returned a binary file".to_string())
        );
        assert!(cx.debug_bounds("document-view").is_some());
    }

    #[gpui::test]
    fn an_empty_ready_document_renders_a_calm_state(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let (view, mut cx) = open_view(cx, state, Some(Document::default()), (480.0, 320.0));
        assert_eq!(
            cx.update(|_window, cx| view.read(cx).status().clone()),
            DocumentStatus::Ready
        );
        assert_eq!(cx.update(|_window, cx| view.read(cx).shaped_rows()), 0);
        assert!(cx.debug_bounds("document-view").is_some());
    }

    #[gpui::test]
    fn a_truncated_document_shows_its_footer(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let document = Document::from_text("one\ntwo").with_truncated(true);
        let (_view, mut cx) = open_view(cx, state, Some(document), (480.0, 320.0));
        assert!(cx.debug_bounds("document-truncated").is_some());
    }

    #[gpui::test]
    fn a_large_document_shapes_only_the_visible_rows(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let text = (0..5_000)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let document = Document::from_text(&text);
        let (view, mut cx) = open_view(cx, state, Some(document), (400.0, 300.0));

        let shaped = cx.update(|_window, cx| view.read(cx).shaped_rows());
        assert!(shaped > 0, "the visible rows are shaped");
        assert!(
            shaped < 64,
            "a 5,000-line document must not shape the whole file (shaped {shaped})"
        );

        // Scrolling to the end replaces the visible rows instead of growing
        // the cache to the whole document.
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
    }

    #[gpui::test]
    fn horizontal_scroll_moves_the_text_and_clamps_to_the_content(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let document = Document::from_text(&"x".repeat(400));
        let (view, mut cx) = open_view(cx, state, Some(document), (300.0, 200.0));

        assert!(
            cx.update(|_window, cx| { view.update(cx, |view, _cx| view.scroll_to(120.0, 0.0)) })
        );
        assert_eq!(
            cx.update(|_window, cx| view.read(cx).document_state().scroll_x),
            120.0
        );

        // The far edge is clamped to the estimated content width instead of
        // growing without bound.
        cx.update(|_window, cx| {
            view.update(cx, |view, _cx| {
                view.scroll_to(1_000_000.0, 0.0);
            })
        });
        let clamped = cx.update(|_window, cx| view.read(cx).document_state().scroll_x);
        assert!(clamped > 120.0);
        assert!(clamped < 1_000_000.0);
    }

    #[gpui::test]
    fn shift_wheel_scrolls_the_document_horizontally(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let document = Document::from_text(&"x".repeat(400));
        let (view, mut cx) = open_view(cx, state, Some(document), (300.0, 200.0));
        let bounds = cx
            .debug_bounds("document-view")
            .expect("the document is laid out");

        cx.simulate_event(ScrollWheelEvent {
            position: point(bounds.left() + px(150.0), bounds.top() + px(100.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(60.0))),
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            touch_phase: TouchPhase::Started,
        });
        cx.run_until_parked();

        let scroll_x = cx.update(|_window, cx| view.read(cx).document_state().scroll_x);
        assert!(scroll_x > 0.0, "shift-wheel scrolled horizontally");
    }

    #[gpui::test]
    fn dragging_selects_and_copies_document_text(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let document = Document::from_text("alpha beta\ngamma delta\nepsilon");
        let (view, mut cx) = open_view(cx, state.clone(), Some(document), (520.0, 260.0));

        let bounds = cx
            .debug_bounds("document-view")
            .expect("the document is laid out");
        let start = point(bounds.left() + px(70.0), bounds.top() + px(8.0));
        let end = point(bounds.left() + px(90.0), bounds.top() + px(26.0));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();

        let selected = cx.update(|_window, cx| view.read(cx).selected_text());
        assert!(
            selected.as_deref().is_some_and(|text| !text.is_empty()),
            "the drag selected document text"
        );

        let copied =
            cx.update(|_window, cx| state.update(cx, |state, cx| state.copy_selection(cx)));
        assert!(copied);
        let clipboard =
            cx.update(|_window, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(clipboard, selected);
    }

    #[gpui::test]
    fn configured_font_metrics_apply_live_and_invalidate_the_row_cache(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let document = Document::from_text("alpha beta\ngamma delta\nepsilon");
        let (view, mut cx) = open_view(cx, state.clone(), Some(document), (520.0, 260.0));

        let (family, size, line_height, char_width, generation, shaped) =
            cx.update(|_window, cx| {
                let view = view.read(cx);
                (
                    view.font_family().to_string(),
                    view.font_size(),
                    view.line_height(),
                    view.char_width(),
                    view.cache_generation(),
                    view.shaped_rows(),
                )
            });
        assert_eq!(family, config::DEFAULT_EDITOR_FONT_FAMILY);
        assert_eq!(size, config::DEFAULT_EDITOR_FONT_SIZE);
        assert_eq!(line_height, 18.0);
        assert_eq!(char_width, 7.8);
        assert!(shaped > 0, "visible rows are shaped before the change");

        let available = cx.update(|window, _cx| window.text_system().all_font_names());
        let expected_family = config::resolve_terminal_font_family("Liberation Mono", &available);
        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.set_editor_config_for_test(EditorConfig {
                    font_family: "Liberation Mono".to_string(),
                    font_size: 20.0,
                });
                cx.notify();
            });
        });
        cx.run_until_parked();

        cx.update(|_window, cx| {
            let view = view.read(cx);
            assert_eq!(view.font_family(), "Liberation Mono");
            assert_eq!(view.font_size(), 20.0);
            assert_eq!(view.line_height(), 28.0);
            assert_eq!(view.char_width(), 12.0);
            assert!(
                view.cache_generation() > generation,
                "font change clears rows"
            );
            assert!(
                view.shaped_rows() > 0,
                "the open view reshapes at the new size"
            );
            assert_eq!(view.shaping_font(), Some((expected_family, 20.0)));
            let gutter_large = gutter_width(view.document(), view.char_width());
            let gutter_small = gutter_width(view.document(), config::editor_char_width(13.0));
            assert!(
                gutter_large > gutter_small,
                "gutter follows the character advance"
            );
        });
    }

    #[gpui::test]
    fn the_document_shares_the_read_only_selection_store(cx: &mut TestAppContext) {
        let state = client_state(cx);
        let document = Document::from_text("alpha beta\ngamma delta");
        let (view, mut cx) = open_view(cx, state.clone(), Some(document), (520.0, 260.0));
        let bounds = cx
            .debug_bounds("document-view")
            .expect("the document is laid out");
        let start = point(bounds.left() + px(80.0), bounds.top() + px(8.0));
        let end = point(bounds.left() + px(120.0), bounds.top() + px(8.0));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();

        let key = cx.update(|_window, cx| view.read(cx).selection_key);
        assert!(cx.update(|_window, cx| {
            state
                .read(cx)
                .read_only_selection(key)
                .is_some_and(|selection| !selection.is_empty())
        }));
        assert!(
            cx.update(|_window, cx| state.update(cx, |state, _| { state.select_all_read_only() }))
        );
    }
}
