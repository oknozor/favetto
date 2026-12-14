//! The read-only document model behind the shared text/code view.
//!
//! [`crate::views::document`] paints monospace rows with a line-number gutter,
//! horizontal scrolling, selection and copy. Everything that can be decided
//! from the content alone — line numbering, diff decorations, truncation,
//! visible-row arithmetic and selection/copy text — lives here so it can be
//! unit-tested without a window and without depending on `gpui`.
//!
//! The model is editor-ready (content, selection and view state are separate)
//! but deliberately read-only: this program adds no mutation, save, undo or
//! cursor placement. See docs/design/workspace-ui.md §6.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;

use crate::syntax::SyntaxSpan;

/// A diagnostic attached to a line by a future diagnostics surface.
///
/// The document view paints the severity glyph and color but never runs a
/// diagnostics provider itself.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Diagnostic {
    /// How severe the diagnostic is.
    pub severity: DiagnosticSeverity,
    /// A human-readable message, shown by a later diagnostics surface.
    pub message: String,
}

/// The severity of a [`Diagnostic`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagnosticSeverity {
    /// A compile/analysis error.
    Error,
    /// A warning.
    Warning,
    /// Informational text.
    Info,
    /// A subtle hint.
    Hint,
}

impl DiagnosticSeverity {
    /// The one-character gutter glyph for this severity.
    ///
    /// Status is never color-only (docs §2 Accessibility), so every severity
    /// carries a distinct non-color marker.
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Error => "E",
            Self::Warning => "W",
            Self::Info => "i",
            Self::Hint => "h",
        }
    }
}

/// A per-line decoration supplied by a diff, diagnostics or search surface.
///
/// `Future` carries a diagnostic without adding a second text renderer: the
/// Changes surface (#633) uses the diff variants today.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LineDecoration {
    /// No decoration.
    None,
    /// An unchanged diff line.
    Context,
    /// A line added by the diff.
    Added,
    /// A line removed by the diff.
    Removed,
    /// A unified-diff hunk header (`@@ -1,4 +1,6 @@`).
    HunkHeader,
    /// A future diagnostic decoration.
    Future(Diagnostic),
}

impl LineDecoration {
    /// The gutter glyph for this decoration.
    ///
    /// An undecorated row keeps the gutter blank; every meaningful decoration
    /// carries a visible glyph, so status is never color-only.
    pub fn glyph(&self) -> &'static str {
        match self {
            Self::None => " ",
            Self::Context => "·",
            Self::Added => "+",
            Self::Removed => "-",
            Self::HunkHeader => "@@",
            Self::Future(diagnostic) => diagnostic.severity.glyph(),
        }
    }

    /// Whether this line belongs to a diff hunk.
    pub fn is_diff(&self) -> bool {
        matches!(
            self,
            Self::Context | Self::Added | Self::Removed | Self::HunkHeader
        )
    }

    /// The diagnostic attached to this line, if any.
    pub fn diagnostic(&self) -> Option<&Diagnostic> {
        match self {
            Self::Future(diagnostic) => Some(diagnostic),
            _ => None,
        }
    }
}

/// One row of a [`Document`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentLine {
    /// The one-based line number shown in the gutter, or `None` for an
    /// unnumbered row such as a hunk header or an ellipsis.
    pub number: Option<u32>,
    /// The line text, without its trailing newline.
    pub text: String,
    /// The decoration a diff or diagnostics surface attached.
    pub decoration: LineDecoration,
    /// Per-line syntax spans (byte offsets into `text`), painted by the shared
    /// document view from `theme.syntax`. Purely visual; selection and copy
    /// still use the unmodified raw `text`.
    pub spans: Vec<SyntaxSpan>,
}

impl DocumentLine {
    /// Build a line with an optional number.
    pub fn new(number: Option<u32>, text: impl Into<String>, decoration: LineDecoration) -> Self {
        Self {
            number,
            text: text.into(),
            decoration,
            spans: Vec::new(),
        }
    }

    /// A numbered, undecorated line.
    pub fn numbered(number: u32, text: impl Into<String>) -> Self {
        Self::new(Some(number), text, LineDecoration::None)
    }

    /// An unnumbered, undecorated line.
    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(None, text, LineDecoration::None)
    }

    /// A content revision for this row.
    ///
    /// The view caches the shaped row by this value, so an unchanged row is
    /// never re-shaped even when the document is rebuilt around it.
    pub fn revision(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.number.hash(&mut hasher);
        self.text.hash(&mut hasher);
        self.decoration.hash(&mut hasher);
        self.spans.hash(&mut hasher);
        hasher.finish()
    }

    /// Attach syntax spans (chainable).
    pub fn with_spans(mut self, spans: Vec<SyntaxSpan>) -> Self {
        self.spans = spans;
        self
    }

    /// Clamp a byte column to this line and snap it to a character boundary.
    pub fn clamp_column(&self, column: usize) -> usize {
        snap_column(&self.text, column)
    }
}

/// A read-only document: numbered lines plus whether the source was truncated.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    /// The rows in display order.
    pub lines: Vec<DocumentLine>,
    /// Whether the producer stopped before the whole file was loaded.
    pub truncated: bool,
}

impl Document {
    /// Number every line of `text`, one-based.
    ///
    /// `\r\n` line endings are normalized to `\n`; a trailing newline does not
    /// add an extra empty row beyond the split's final line.
    pub fn from_text(text: &str) -> Self {
        Self::from_text_with_spans(text, Vec::new())
    }

    /// Number every line and attach precomputed per-line syntax spans.
    ///
    /// `line_spans` may be shorter than the row count (missing rows are plain);
    /// spans are clamped to their row's byte length so malformed input can
    /// never make the painter slice out of bounds.
    pub fn from_text_with_spans(text: &str, line_spans: Vec<Vec<SyntaxSpan>>) -> Self {
        let mut spans = line_spans.into_iter();
        let lines = text
            .split('\n')
            .enumerate()
            .map(|(index, line)| {
                let text = line.strip_suffix('\r').unwrap_or(line).to_string();
                let mut row_spans = spans.next().unwrap_or_default();
                row_spans.retain(|span| {
                    span.start < span.end
                        && span.end <= text.len()
                        && text.is_char_boundary(span.start)
                        && text.is_char_boundary(span.end)
                });
                DocumentLine::numbered(index as u32 + 1, text).with_spans(row_spans)
            })
            .collect();
        Self {
            lines,
            truncated: false,
        }
    }

    /// Build a document from producer-supplied rows.
    pub fn from_lines(lines: Vec<DocumentLine>) -> Self {
        Self {
            lines,
            truncated: false,
        }
    }

    /// Mark the document as truncated.
    pub fn with_truncated(mut self, truncated: bool) -> Self {
        self.truncated = truncated;
        self
    }

    /// Whether the document has no rows.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The number of rows.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// The row at `index`, if it exists.
    pub fn line(&self, index: usize) -> Option<&DocumentLine> {
        self.lines.get(index)
    }

    /// The largest line number in the gutter, or `0` when no row is numbered.
    pub fn max_line_number(&self) -> u32 {
        self.lines
            .iter()
            .filter_map(|line| line.number)
            .max()
            .unwrap_or(0)
    }

    /// The number of characters in the longest row.
    ///
    /// The view estimates the horizontal content width from this without
    /// shaping every row.
    pub fn max_line_chars(&self) -> usize {
        self.lines
            .iter()
            .map(|line| line.text.chars().count())
            .max()
            .unwrap_or(0)
    }

    /// The whole document as one `\n`-joined string.
    ///
    /// This is the buffer the read-only selection store copies from, so it must
    /// match the row order and the line offsets used by [`Self::offset_for_point`].
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            text.push_str(&line.text);
        }
        text
    }

    /// The full height of the rows at `line_height`.
    pub fn content_height(&self, line_height: f32) -> f32 {
        self.lines.len() as f32 * line_height.max(0.0)
    }

    /// The furthest the view may scroll vertically.
    pub fn max_scroll_y(&self, viewport_height: f32, line_height: f32) -> f32 {
        (self.content_height(line_height) - viewport_height.max(0.0)).max(0.0)
    }

    /// The row range that needs shaping for a viewport.
    ///
    /// `overscan` rows are included on either side so a small scroll does not
    /// reveal an unshaped row before the next paint.
    pub fn visible_range(
        &self,
        scroll_y: f32,
        line_height: f32,
        viewport_height: f32,
        overscan: usize,
    ) -> Range<usize> {
        if self.lines.is_empty() || line_height <= 0.0 {
            return 0..0;
        }
        let line_height = line_height as f64;
        let max_scroll_y = self.max_scroll_y(viewport_height, line_height as f32) as f64;
        let scroll_y = (finite_non_negative(scroll_y) as f64).min(max_scroll_y);
        let rows = (viewport_height.max(0.0) as f64 / line_height).ceil() as usize;
        let first = (scroll_y / line_height).floor() as usize;
        let start = first.saturating_sub(overscan).min(self.lines.len());
        let end = first
            .saturating_add(rows)
            .saturating_add(overscan)
            .min(self.lines.len());
        start..end
    }

    /// The document-text byte offset for a selection point.
    ///
    /// A point beyond the content clamps to the last row; `column` is a byte
    /// offset into that row and is snapped to a character boundary.
    pub fn offset_for_point(&self, point: DocumentPoint) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        let line_index = point.line.min(self.lines.len() - 1);
        let mut offset = 0;
        for line in &self.lines[..line_index] {
            offset += line.text.len() + 1;
        }
        offset + self.lines[line_index].clamp_column(point.column)
    }

    /// The selection point for a document-text byte offset.
    pub fn point_for_offset(&self, offset: usize) -> DocumentPoint {
        if self.lines.is_empty() {
            return DocumentPoint::default();
        }
        let mut remaining = offset;
        for (index, line) in self.lines.iter().enumerate() {
            if remaining <= line.text.len() {
                return DocumentPoint::new(index, line.clamp_column(remaining));
            }
            remaining -= line.text.len();
            if remaining == 0 {
                return DocumentPoint::new(index, line.text.len());
            }
            remaining -= 1;
        }
        let last = self.lines.len() - 1;
        DocumentPoint::new(last, self.lines[last].text.len())
    }

    /// The selected document text, or `None` when the selection is collapsed.
    ///
    /// Rows are joined with one newline; a selection that crosses a line break
    /// therefore copies the same text a terminal or editor would.
    pub fn selection_text(&self, selection: &Selection) -> Option<String> {
        if self.lines.is_empty() || selection.is_empty() {
            return None;
        }
        let (start, end) = selection.points();
        let start_line = start.line.min(self.lines.len() - 1);
        let end_line = end.line.min(self.lines.len() - 1);
        let mut parts = Vec::new();
        for index in start_line..=end_line {
            let line = &self.lines[index];
            let from = if index == start_line {
                line.clamp_column(start.column)
            } else {
                0
            };
            let to = if index == end_line {
                line.clamp_column(end.column)
            } else {
                line.text.len()
            };
            if from < to {
                parts.push(line.text[from..to].to_string());
            } else if index < end_line {
                // An empty row inside the selection still owns its newline.
                parts.push(String::new());
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n"))
        }
    }

    /// The calm footer message for a truncated document.
    pub fn truncated_note(&self) -> Option<String> {
        self.truncated.then(|| {
            format!(
                "Showing the first {} line{}; the document is larger than the preview limit.",
                self.lines.len(),
                if self.lines.len() == 1 { "" } else { "s" }
            )
        })
    }
}

/// One end of a document selection: a row plus a byte column into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocumentPoint {
    /// Zero-based row.
    pub line: usize,
    /// Byte offset into [`DocumentLine::text`].
    pub column: usize,
}

impl DocumentPoint {
    /// Build a point.
    pub const fn new(line: usize, column: usize) -> Self {
        Self { line, column }
    }
}

/// An anchor plus the moving edge of a read-only document selection.
///
/// Selection is stored separately from the content so a later editor issue can
/// add mutation without rewriting the model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// Where the drag started.
    pub anchor: DocumentPoint,
    /// The moving edge of the drag.
    pub cursor: DocumentPoint,
}

impl Selection {
    /// Build a selection from its two ends.
    pub const fn new(anchor: DocumentPoint, cursor: DocumentPoint) -> Self {
        Self { anchor, cursor }
    }

    /// A collapsed selection at `point`.
    pub const fn at(point: DocumentPoint) -> Self {
        Self {
            anchor: point,
            cursor: point,
        }
    }

    /// Whether both ends are the same point.
    pub fn is_empty(self) -> bool {
        self.anchor == self.cursor
    }

    /// The selection ends in document order.
    pub fn points(self) -> (DocumentPoint, DocumentPoint) {
        if (self.anchor.line, self.anchor.column) <= (self.cursor.line, self.cursor.column) {
            (self.anchor, self.cursor)
        } else {
            (self.cursor, self.anchor)
        }
    }
}

/// Scrolling and selection state for one document view.
///
/// The content lives in [`Document`]; keeping the view state separate means a
/// later editor can keep a caret, undo stack and scroll position here without
/// touching the model.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DocumentState {
    /// Vertical scroll in pixels, from the top row.
    pub scroll_y: f32,
    /// Horizontal scroll in pixels, from the gutter's right edge.
    pub scroll_x: f32,
    /// The current selection, if the user has made one.
    pub selection: Option<Selection>,
}

impl DocumentState {
    /// Clamp both scroll offsets into `0..=max`.
    pub fn clamp(&mut self, max_scroll_x: f32, max_scroll_y: f32) {
        self.scroll_x = finite_non_negative(self.scroll_x).min(finite_non_negative(max_scroll_x));
        self.scroll_y = finite_non_negative(self.scroll_y).min(finite_non_negative(max_scroll_y));
    }

    /// Add a scroll delta. Non-finite deltas are ignored.
    pub fn scroll_by(&mut self, dx: f32, dy: f32) {
        if dx.is_finite() {
            self.scroll_x = (self.scroll_x + dx).max(0.0);
        }
        if dy.is_finite() {
            self.scroll_y = (self.scroll_y + dy).max(0.0);
        }
    }

    /// Jump to an absolute scroll offset. Non-finite values are ignored.
    pub fn scroll_to(&mut self, x: f32, y: f32) {
        if x.is_finite() {
            self.scroll_x = x;
        }
        if y.is_finite() {
            self.scroll_y = y;
        }
    }

    /// Whether either axis is scrolled away from the origin.
    pub fn is_scrolled(&self) -> bool {
        self.scroll_x > 0.0 || self.scroll_y > 0.0
    }

    /// The row range visible with this scroll state.
    pub fn visible_range(
        &self,
        document: &Document,
        line_height: f32,
        viewport_height: f32,
        overscan: usize,
    ) -> Range<usize> {
        document.visible_range(self.scroll_y, line_height, viewport_height, overscan)
    }
}

fn snap_column(text: &str, column: usize) -> usize {
    let mut column = column.min(text.len());
    while column > 0 && !text.is_char_boundary(column) {
        column -= 1;
    }
    column
}

fn finite_non_negative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_lines_are_numbered_from_one_and_keep_blank_rows() {
        let document = Document::from_text("alpha\n\nbeta\r\n");
        let texts: Vec<&str> = document
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(texts, ["alpha", "", "beta", ""]);
        assert_eq!(
            document
                .lines
                .iter()
                .map(|line| line.number)
                .collect::<Vec<_>>(),
            [Some(1), Some(2), Some(3), Some(4)]
        );
        assert_eq!(document.text(), "alpha\n\nbeta\n");
    }

    #[test]
    fn unnumbered_rows_keep_a_blank_gutter_slot() {
        let document = Document::from_lines(vec![
            DocumentLine::new(Some(1), "one", LineDecoration::None),
            DocumentLine::new(None, "@@ -1 +1 @@", LineDecoration::HunkHeader),
            DocumentLine::new(Some(2), "two", LineDecoration::Added),
        ]);
        assert_eq!(document.max_line_number(), 2);
        assert_eq!(document.line(1).and_then(|line| line.number), None);
        assert_eq!(document.line_count(), 3);
    }

    #[test]
    fn diff_decorations_are_never_color_only() {
        let added = LineDecoration::Added;
        let removed = LineDecoration::Removed;
        let hunk = LineDecoration::HunkHeader;
        let context = LineDecoration::Context;
        let diagnostic = LineDecoration::Future(Diagnostic {
            severity: DiagnosticSeverity::Warning,
            message: "unused".to_string(),
        });

        assert_eq!(added.glyph(), "+");
        assert_eq!(removed.glyph(), "-");
        assert_eq!(hunk.glyph(), "@@");
        assert_eq!(context.glyph(), "·");
        assert_eq!(diagnostic.glyph(), "W");
        assert!(added.is_diff());
        assert!(removed.is_diff());
        assert!(hunk.is_diff());
        assert!(context.is_diff());
        assert!(!diagnostic.is_diff());
        assert!(diagnostic.diagnostic().is_some());

        let glyphs = [
            added.glyph(),
            removed.glyph(),
            hunk.glyph(),
            context.glyph(),
            diagnostic.glyph(),
        ];
        assert_eq!(glyphs.len(), 5);
        assert_eq!(glyphs[0], "+");
    }

    #[test]
    fn diagnostics_have_distinct_severity_glyphs() {
        let glyphs: Vec<&str> = [
            DiagnosticSeverity::Error,
            DiagnosticSeverity::Warning,
            DiagnosticSeverity::Info,
            DiagnosticSeverity::Hint,
        ]
        .iter()
        .map(|severity| severity.glyph())
        .collect();
        let unique: std::collections::HashSet<&str> = glyphs.iter().copied().collect();
        assert_eq!(unique.len(), glyphs.len());
        assert!(glyphs.iter().all(|glyph| !glyph.is_empty()));
    }

    #[test]
    fn truncation_is_reported_with_the_row_count() {
        let document = Document::from_text("one\ntwo").with_truncated(true);
        assert!(document.truncated);
        assert_eq!(
            document.truncated_note().as_deref(),
            Some("Showing the first 2 lines; the document is larger than the preview limit.")
        );
        assert!(Document::from_text("one").truncated_note().is_none());
    }

    #[test]
    fn visible_rows_include_overscan_and_clamp_at_the_ends() {
        let document = Document::from_text(
            &(0..100)
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        );

        assert_eq!(document.visible_range(0.0, 20.0, 100.0, 2), 0..7);
        assert_eq!(document.visible_range(200.0, 20.0, 100.0, 2), 8..17);
        assert_eq!(document.visible_range(10_000.0, 20.0, 100.0, 2), 93..100);
        assert_eq!(document.visible_range(0.0, 0.0, 100.0, 2), 0..0);
        assert_eq!(Document::default().visible_range(0.0, 20.0, 100.0, 2), 0..0);
    }

    #[test]
    fn selection_text_joins_rows_and_clamps_backwards_drags() {
        let document = Document::from_text("alpha beta\ngamma delta\nepsilon");
        let selection = Selection::new(DocumentPoint::new(0, 6), DocumentPoint::new(1, 5));
        assert_eq!(
            document.selection_text(&selection).as_deref(),
            Some("beta\ngamma")
        );

        let backwards = Selection::new(DocumentPoint::new(1, 5), DocumentPoint::new(0, 6));
        assert_eq!(
            document.selection_text(&backwards).as_deref(),
            Some("beta\ngamma")
        );

        let whole = Selection::new(DocumentPoint::new(0, 0), DocumentPoint::new(2, 7));
        assert_eq!(
            document.selection_text(&whole).as_deref(),
            Some("alpha beta\ngamma delta\nepsilon")
        );

        assert_eq!(
            document.selection_text(&Selection::at(DocumentPoint::new(1, 2))),
            None
        );

        // A column past the end clamps to the row, not the next one.
        let clamped = Selection::new(DocumentPoint::new(0, 0), DocumentPoint::new(0, 999));
        assert_eq!(
            document.selection_text(&clamped).as_deref(),
            Some("alpha beta")
        );
    }

    #[test]
    fn selection_text_never_splits_a_unicode_character() {
        let document = Document::from_text("héllo\nwörld");
        let selection = Selection::new(DocumentPoint::new(0, 1), DocumentPoint::new(0, 3));
        assert_eq!(document.selection_text(&selection).as_deref(), Some("é"));

        // Byte 2 is inside `é` (h + two-byte é), so the column snaps back to 1.
        let snapped = Selection::new(DocumentPoint::new(0, 0), DocumentPoint::new(0, 2));
        assert_eq!(document.selection_text(&snapped).as_deref(), Some("h"));
    }

    #[test]
    fn offset_and_point_round_trip_across_rows() {
        let document = Document::from_text("one\ntwo\nthree");
        for (offset, point) in [
            (0, DocumentPoint::new(0, 0)),
            (3, DocumentPoint::new(0, 3)),
            (4, DocumentPoint::new(1, 0)),
            (7, DocumentPoint::new(1, 3)),
            (8, DocumentPoint::new(2, 0)),
            (13, DocumentPoint::new(2, 5)),
        ] {
            assert_eq!(document.point_for_offset(offset), point);
            assert_eq!(document.offset_for_point(point), offset);
        }
        assert_eq!(document.offset_for_point(DocumentPoint::new(99, 99)), 13);
        assert_eq!(document.point_for_offset(9_999), DocumentPoint::new(2, 5));
    }

    #[test]
    fn scroll_state_clamps_and_ignores_non_finite_values() {
        let mut state = DocumentState::default();
        state.scroll_by(40.0, -10.0);
        assert_eq!(state.scroll_x, 40.0);
        assert_eq!(state.scroll_y, 0.0);

        state.scroll_to(f32::NAN, 1_000.0);
        state.clamp(200.0, 300.0);
        assert_eq!(state.scroll_x, 40.0);
        assert_eq!(state.scroll_y, 300.0);
        assert!(state.is_scrolled());

        state.scroll_by(f32::INFINITY, f32::NEG_INFINITY);
        state.clamp(0.0, 0.0);
        assert_eq!(state.scroll_x, 0.0);
        assert_eq!(state.scroll_y, 0.0);
        assert!(!state.is_scrolled());
    }

    #[test]
    fn a_line_revision_changes_only_when_the_row_changes() {
        let line = DocumentLine::new(Some(1), "one", LineDecoration::None);
        let mut changed = line.clone();
        assert_eq!(line.revision(), changed.revision());
        changed.text.push('!');
        assert_ne!(line.revision(), changed.revision());

        let mut decorated = line.clone();
        decorated.decoration = LineDecoration::Added;
        assert_ne!(line.revision(), decorated.revision());
    }

    #[test]
    fn content_height_and_max_scroll_are_total() {
        let document = Document::from_text("one\ntwo\nthree");
        assert_eq!(document.content_height(20.0), 60.0);
        assert_eq!(document.max_scroll_y(100.0, 20.0), 0.0);
        assert_eq!(document.max_scroll_y(20.0, 20.0), 40.0);
        assert_eq!(Document::default().max_scroll_y(100.0, 20.0), 0.0);
    }

    #[test]
    fn syntax_spans_are_kept_and_part_of_the_row_revision() {
        let spans = vec![vec![SyntaxSpan {
            start: 0,
            end: 2,
            class: crate::syntax::SyntaxClass::Keyword,
        }]];
        let document = Document::from_text_with_spans("fn main() {}", spans.clone());
        assert_eq!(document.lines[0].spans, spans[0]);
        assert_eq!(document.text(), "fn main() {}");
        let mut changed = document.lines[0].clone();
        assert_eq!(document.lines[0].revision(), changed.revision());
        changed.spans[0].class = crate::syntax::SyntaxClass::String;
        assert_ne!(document.lines[0].revision(), changed.revision());

        // Out-of-bounds or mid-character spans are dropped, never panicking.
        let bad = Document::from_text_with_spans(
            "é",
            vec![vec![
                SyntaxSpan {
                    start: 0,
                    end: 99,
                    class: crate::syntax::SyntaxClass::String,
                },
                SyntaxSpan {
                    start: 1,
                    end: 2,
                    class: crate::syntax::SyntaxClass::String,
                },
            ]],
        );
        assert!(bad.lines[0].spans.is_empty());
    }
}
