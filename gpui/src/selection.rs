//! A GPUI-free read-only text-selection model.
//!
//! [`crate::selectable_text`] owns shaping, hit-testing and painting. Everything
//! that can be decided from the text alone (anchor/cursor, word/line expansion,
//! clamping to grapheme-safe byte boundaries) lives here so it can be unit
//! tested without a window and without depending on `gpui`.
//!
//! A selection is a document-level anchor/cursor pair: both ends are a
//! `(region key, byte offset)` point. All regions that share a scope (one feed
//! row or one Markdown body) are ordered by their element-id key, so a drag can
//! travel from block to block and still describe one contiguous range. Each
//! region keeps a derived [`TextSelection`] for its own slice of that range;
//! painting and copying both read those derived ranges.

use std::collections::HashMap;
use std::ops::Range;

/// How many element-id slots a renderer reserves for one selectable document.
///
/// The Markdown/feed renderers seed ids in document order, so every block of a
/// single feed row or Markdown body falls into the same bucket and
/// [`scope_for_key`] recovers the document it belongs to.
pub const SELECTION_SCOPE_STRIDE: u64 = 100_000;

/// The document scope a selection key belongs to.
pub fn scope_for_key(key: u64) -> u64 {
    key / SELECTION_SCOPE_STRIDE
}

/// An anchor plus the moving edge of a selection within one region.
///
/// `anchor` stays where the drag started; `cursor` follows the pointer. The
/// visible range is always the two offsets in ascending order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextSelection {
    anchor: usize,
    cursor: usize,
}

impl TextSelection {
    /// A collapsed selection at `offset`.
    pub fn at(offset: usize) -> Self {
        Self {
            anchor: offset,
            cursor: offset,
        }
    }

    /// A selection from `anchor` to `cursor`.
    pub fn new(anchor: usize, cursor: usize) -> Self {
        Self { anchor, cursor }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.cursor
    }

    pub fn range(&self) -> Range<usize> {
        let start = self.anchor.min(self.cursor);
        let end = self.anchor.max(self.cursor);
        start..end
    }

    /// The selected substring, or `None` when the selection is collapsed.
    pub fn text<'a>(&self, text: &'a str) -> Option<&'a str> {
        let range = self.range();
        if range.is_empty() {
            None
        } else {
            text.get(range)
        }
    }

    /// The word under `offset` (double-click). A whitespace run selects the run
    /// itself, so double-clicking a gap still gives a visible range.
    pub fn word(text: &str, offset: usize) -> Self {
        if text.is_empty() {
            return Self::at(0);
        }
        let offset = snap(text, offset);
        let start_index = match text[offset..].chars().next() {
            Some(_) => offset,
            None => text
                .char_indices()
                .next_back()
                .map(|(index, _)| index)
                .unwrap_or(0),
        };
        let Some(first) = text[start_index..].chars().next() else {
            return Self::at(start_index);
        };
        let class = char_class(first);

        let mut start = start_index;
        for (index, ch) in text[..start_index].char_indices().rev() {
            if char_class(ch) != class {
                break;
            }
            start = index;
        }

        let mut end = start_index + first.len_utf8();
        for ch in text[end..].chars() {
            if char_class(ch) != class {
                break;
            }
            end += ch.len_utf8();
        }

        Self::new(start, end)
    }

    /// The paragraph under `offset` (triple-click). A blank-line boundary wins;
    /// a single-line paragraph is therefore the whole line.
    pub fn paragraph(text: &str, offset: usize) -> Self {
        if text.is_empty() {
            return Self::at(0);
        }
        let offset = snap(text, offset);
        let start = text[..offset]
            .rfind("\n\n")
            .map(|index| index + 2)
            .unwrap_or(0);
        let end = text[offset..]
            .find("\n\n")
            .map(|index| offset + index)
            .unwrap_or(text.len());
        Self::new(start, end)
    }
}

fn snap(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn char_class(ch: char) -> u8 {
    if ch.is_whitespace() {
        0
    } else if ch.is_alphanumeric() || ch == '_' {
        1
    } else {
        2
    }
}

/// One end of a document-level selection: a region plus a byte offset in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionPoint {
    key: u64,
    offset: usize,
}

impl RegionPoint {
    fn new(key: u64, offset: usize) -> Self {
        Self { key, offset }
    }

    /// Document order: regions are ordered by key, offsets within a region.
    fn is_before(self, other: Self) -> bool {
        (self.key, self.offset) <= (other.key, other.offset)
    }
}

/// One selectable text region: its source, scope and current selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionEntry {
    pub text: String,
    pub selection: TextSelection,
    pub scope: u64,
}

/// Every read-only selection the window currently knows about.
///
/// The map is keyed by the stable numeric seed the Markdown/feed renderers
/// already use for element ids. A selection spans every entry that shares the
/// active scope; only the anchor region is `active`, so `Cmd/Ctrl+A` keeps
/// acting on the region the selection started in.
#[derive(Debug, Default)]
pub struct SelectionStore {
    entries: HashMap<u64, SelectionEntry>,
    active: Option<u64>,
    scope: Option<u64>,
    anchor: Option<RegionPoint>,
    cursor: Option<RegionPoint>,
    dragging: Option<u64>,
}

impl SelectionStore {
    /// Start a selection on `key` (a mouse-down).
    ///
    /// `click_count` expands to a word (2) or paragraph (3); a plain click
    /// collapses the caret. Shift extends the active document selection when
    /// the click lands in a region of the same scope.
    pub fn begin(&mut self, key: u64, text: &str, offset: usize, click_count: usize, shift: bool) {
        let scope = scope_for_key(key);
        let offset = snap(text, offset);

        if shift && self.scope == Some(scope) {
            if let Some(anchor) = self.anchor {
                self.put_text(key, text, scope);
                self.cursor = Some(RegionPoint::new(key, offset));
                self.active = Some(anchor.key);
                self.dragging = Some(anchor.key);
                self.recompute();
                return;
            }
        }

        self.entries.clear();
        self.entries.insert(
            key,
            SelectionEntry {
                text: text.to_string(),
                selection: TextSelection::default(),
                scope,
            },
        );
        let selection = match click_count {
            2 => TextSelection::word(text, offset),
            3 => TextSelection::paragraph(text, offset),
            _ => TextSelection::at(offset),
        };
        let range = selection.range();
        self.active = Some(key);
        self.scope = Some(scope);
        self.anchor = Some(RegionPoint::new(key, range.start));
        self.cursor = Some(RegionPoint::new(key, range.end));
        self.dragging = Some(key);
        self.recompute();
    }

    /// Extend the in-progress drag to `key`/`offset`. A drag may cross any
    /// region of the active document scope; regions of another scope are
    /// ignored so a feed row cannot swallow its neighbours' selections.
    pub fn extend(&mut self, key: u64, text: &str, offset: usize) -> bool {
        if self.dragging.is_none() || self.scope != Some(scope_for_key(key)) {
            return false;
        }
        let Some(anchor) = self.anchor else {
            return false;
        };
        self.put_text(key, text, scope_for_key(key));
        self.cursor = Some(RegionPoint::new(key, snap(text, offset)));
        self.active = Some(anchor.key);
        self.recompute();
        true
    }

    /// End a drag. The active document stays active so `Cmd/Ctrl+C` still works
    /// after the mouse-up.
    pub fn end_drag(&mut self, _key: u64) {
        self.dragging = None;
    }

    /// Keep a region's text in sync with a streaming render.
    ///
    /// While a document scope is active, every repainted region registers its
    /// text so intermediate blocks are covered by the derived selections. The
    /// anchor and cursor are clamped so a shrinking message never points past
    /// its buffer.
    pub fn set_text(&mut self, key: u64, text: &str) {
        let scope = scope_for_key(key);
        let in_scope = self.scope == Some(scope) && self.anchor.is_some();
        if !in_scope && !self.entries.contains_key(&key) {
            return;
        }
        self.put_text(key, text, scope);
        self.recompute();
    }

    fn put_text(&mut self, key: u64, text: &str, scope: u64) {
        match self.entries.get_mut(&key) {
            Some(entry) => {
                entry.text.clear();
                entry.text.push_str(text);
                entry.scope = scope;
            }
            None => {
                self.entries.insert(
                    key,
                    SelectionEntry {
                        text: text.to_string(),
                        selection: TextSelection::default(),
                        scope,
                    },
                );
            }
        }
    }

    /// Derive every region's slice from the document anchor/cursor pair.
    fn recompute(&mut self) {
        let (Some(mut anchor), Some(mut cursor)) = (self.anchor, self.cursor) else {
            return;
        };
        anchor.offset = self
            .entries
            .get(&anchor.key)
            .map(|entry| anchor.offset.min(entry.text.len()))
            .unwrap_or(0);
        cursor.offset = self
            .entries
            .get(&cursor.key)
            .map(|entry| cursor.offset.min(entry.text.len()))
            .unwrap_or(0);
        self.anchor = Some(anchor);
        self.cursor = Some(cursor);

        let forward = anchor.is_before(cursor);
        for (key, entry) in self.entries.iter_mut() {
            let len = entry.text.len();
            let range = if *key == anchor.key && *key == cursor.key {
                let start = anchor.offset.min(len);
                let end = cursor.offset.min(len);
                start.min(end)..start.max(end)
            } else if *key == anchor.key {
                if forward {
                    anchor.offset.min(len)..len
                } else {
                    0..anchor.offset.min(len)
                }
            } else if *key == cursor.key {
                if forward {
                    0..cursor.offset.min(len)
                } else {
                    cursor.offset.min(len)..len
                }
            } else if (anchor.key < *key && *key < cursor.key)
                || (cursor.key < *key && *key < anchor.key)
            {
                0..len
            } else {
                0..0
            };
            entry.selection = TextSelection::new(range.start, range.end);
        }
    }

    /// Drop every selection. Called when a real text field takes focus so its
    /// caret/selection wins the next `Cmd/Ctrl+C`.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.active = None;
        self.scope = None;
        self.anchor = None;
        self.cursor = None;
        self.dragging = None;
    }

    pub fn selection(&self, key: u64) -> Option<&TextSelection> {
        self.entries.get(&key).map(|entry| &entry.selection)
    }

    pub fn dragging_key(&self) -> Option<u64> {
        self.dragging
    }

    /// The selected text of the active document, if the selection is non-empty.
    /// Adjacent regions are joined with one newline, matching the visual line
    /// break between them.
    pub fn active_selected_text(&self) -> Option<String> {
        let scope = self.scope?;
        let mut keys: Vec<u64> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.scope == scope && !entry.selection.is_empty())
            .map(|(key, _)| *key)
            .collect();
        keys.sort_unstable();

        let mut parts = Vec::with_capacity(keys.len());
        for key in keys {
            let entry = &self.entries[&key];
            if let Some(text) = entry.selection.text(&entry.text) {
                if !text.is_empty() {
                    parts.push(text);
                }
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n"))
        }
    }

    /// Select the anchor region's whole text (`Cmd/Ctrl+A`), keeping the
    /// existing per-region shortcut behaviour.
    pub fn select_all_active(&mut self) -> bool {
        let Some(key) = self.active else {
            return false;
        };
        let Some(len) = self.entries.get(&key).map(|entry| entry.text.len()) else {
            return false;
        };
        self.anchor = Some(RegionPoint::new(key, 0));
        self.cursor = Some(RegionPoint::new(key, len));
        self.dragging = None;
        self.recompute();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_selection_stops_at_the_class_boundary() {
        let text = "call render_code_block(...) now";
        let word = TextSelection::word(text, 7);
        assert_eq!(word.text(text), Some("render_code_block"));

        let punctuation = TextSelection::word(text, text.find('(').unwrap());
        assert_eq!(punctuation.text(text), Some("(...)"));

        let whitespace = TextSelection::word(text, text.find(" now").unwrap());
        assert_eq!(whitespace.text(text), Some(" "));
    }

    #[test]
    fn word_selection_handles_unicode_and_the_end_of_the_buffer() {
        let text = "héllo wörld";
        let word = TextSelection::word(text, 8);
        assert_eq!(word.text(text), Some("wörld"));

        let tail = TextSelection::word(text, text.len());
        assert_eq!(tail.text(text), Some("wörld"));
    }

    #[test]
    fn paragraph_selection_uses_blank_lines() {
        let text = "one\ntwo\n\nthree\nfour\n\nfive";
        let paragraph = TextSelection::paragraph(text, 10);
        assert_eq!(paragraph.text(text), Some("three\nfour"));
    }

    #[test]
    fn selection_range_normalizes_a_backwards_drag() {
        let selection = TextSelection::new(5, 2);
        assert_eq!(selection.range(), 2..5);
        assert_eq!(selection.text("abcdefgh"), Some("cde"));
        let forward = TextSelection::new(5, 7);
        assert_eq!(forward.range(), 5..7);
    }

    #[test]
    fn the_store_activates_copies_and_selects_all() {
        let mut store = SelectionStore::default();
        store.begin(7, "hello world", 0, 1, false);
        store.extend(7, "hello world", 5);
        store.end_drag(7);
        assert_eq!(store.active_selected_text().as_deref(), Some("hello"));
        assert!(store.select_all_active());
        assert_eq!(store.active_selected_text().as_deref(), Some("hello world"));

        store.clear();
        assert_eq!(store.active_selected_text(), None);
        assert!(store.selection(7).is_none());
    }

    #[test]
    fn a_streaming_shrink_clamps_the_selection() {
        let mut store = SelectionStore::default();
        store.begin(3, "a long streaming answer", 0, 1, false);
        store.extend(3, "a long streaming answer", 10);
        store.set_text(3, "short");
        assert_eq!(store.active_selected_text().as_deref(), Some("short"));
    }

    #[test]
    fn a_drag_extends_across_regions_in_the_same_scope() {
        let mut store = SelectionStore::default();
        store.begin(1, "one", 1, 1, false);
        store.extend(2, "two", 2);
        store.end_drag(2);
        assert_eq!(store.active_selected_text().as_deref(), Some("ne\ntw"));
    }

    #[test]
    fn a_backwards_cross_region_drag_copies_document_order() {
        let mut store = SelectionStore::default();
        store.begin(2, "two", 2, 1, false);
        store.extend(1, "one", 1);
        store.end_drag(1);
        assert_eq!(store.active_selected_text().as_deref(), Some("ne\ntw"));
    }

    #[test]
    fn shift_click_extends_into_an_adjacent_region() {
        let mut store = SelectionStore::default();
        store.begin(1, "one", 0, 1, false);
        store.end_drag(1);
        store.begin(2, "two", 2, 1, true);
        assert_eq!(store.active_selected_text().as_deref(), Some("one\ntw"));
    }

    #[test]
    fn intermediate_regions_are_selected_whole() {
        let mut store = SelectionStore::default();
        store.begin(1, "one", 0, 1, false);
        store.extend(2, "two", 0);
        store.extend(3, "three", 2);
        assert_eq!(
            store.active_selected_text().as_deref(),
            Some("one\ntwo\nth")
        );
        assert_eq!(store.selection(2).map(TextSelection::range), Some(0..3));
    }

    #[test]
    fn a_drag_cannot_cross_into_another_scope() {
        let mut store = SelectionStore::default();
        store.begin(1, "one", 0, 1, false);
        let other = crate::selection::SELECTION_SCOPE_STRIDE + 1;
        assert!(!store.extend(other, "another row", 3));
        assert_eq!(store.active_selected_text(), None);
        assert!(store.selection(other).is_none());
    }

    #[test]
    fn a_repainted_region_joins_the_active_document() {
        let mut store = SelectionStore::default();
        store.begin(1, "one", 0, 1, false);
        store.extend(3, "three", 2);
        // The middle block repaints while the drag is in progress.
        store.set_text(2, "two");
        assert_eq!(
            store.active_selected_text().as_deref(),
            Some("one\ntwo\nth")
        );
    }

    #[test]
    fn a_cross_region_shrink_clamps_both_ends() {
        let mut store = SelectionStore::default();
        store.begin(1, "one", 0, 1, false);
        store.extend(2, "two", 3);
        store.set_text(1, "");
        store.set_text(2, "t");
        assert_eq!(store.active_selected_text().as_deref(), Some("t"));
    }

    #[test]
    fn select_all_stays_on_the_anchor_region() {
        let mut store = SelectionStore::default();
        store.begin(1, "one", 0, 1, false);
        store.extend(2, "two", 3);
        assert!(store.select_all_active());
        assert_eq!(store.active_selected_text().as_deref(), Some("one"));
        assert_eq!(store.selection(2).map(TextSelection::is_empty), Some(true));
    }
}
