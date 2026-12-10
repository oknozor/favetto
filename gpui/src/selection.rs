//! A GPUI-free read-only text-selection model.
//!
//! [`crate::selectable_text`] owns shaping, hit-testing and painting. Everything
//! that can be decided from the text alone (anchor/cursor, word/line expansion,
//! clamping to grapheme-safe byte boundaries) lives here so it can be unit
//! tested without a window and without depending on `gpui`.

use std::collections::HashMap;
use std::ops::Range;

/// Selectable regions whose keys fall in the same bucket belong to one logical
/// document (one feed row / Markdown body), so a drag or shift-click can extend
/// across adjacent blocks instead of stopping at the region that received the
/// mouse-down.
pub const SELECTION_GROUP_STRIDE: u64 = 100_000;

fn group_of(key: u64) -> u64 {
    // Feed/Markdown keys grow from zero by document; fixed high keys (banners,
    // transcripts, previews) are standalone regions rather than sharing a
    // numeric bucket.
    if key >= u64::MAX / 2 {
        key
    } else {
        key / SELECTION_GROUP_STRIDE
    }
}

/// A selection edge: one region plus a byte offset in that region's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SelectionPoint {
    key: u64,
    offset: usize,
}

/// An anchor plus the moving edge of a selection.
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

    pub fn clamp(&mut self, len: usize) {
        self.anchor = self.anchor.min(len);
        self.cursor = self.cursor.min(len);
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

/// One selectable text region: its source and current selection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionEntry {
    pub text: String,
    pub selection: TextSelection,
}

/// Every read-only selection the window currently knows about.
///
/// The map is keyed by the stable numeric seed the Markdown/feed renderers
/// already use for element ids. A selection is stored as a document-level
/// anchor/cursor pair so it can span every region in the same
/// [`SELECTION_GROUP_STRIDE`] bucket; each entry's [`TextSelection`] is derived
/// from that pair for painting. Only one region is `active`; that is the region
/// `Cmd/Ctrl+A` acts on.
#[derive(Debug, Default)]
pub struct SelectionStore {
    entries: HashMap<u64, SelectionEntry>,
    active: Option<u64>,
    anchor: Option<SelectionPoint>,
    cursor: Option<SelectionPoint>,
    dragging: Option<u64>,
}

impl SelectionStore {
    /// Start a selection on `key` (a mouse-down).
    ///
    /// `click_count` expands to a word (2) or paragraph (3); a plain click
    /// collapses the caret. Shift extends the active selection when the click
    /// lands anywhere in the same document group.
    pub fn begin(&mut self, key: u64, text: &str, offset: usize, click_count: usize, shift: bool) {
        self.register_text(key, text);
        let offset = offset.min(text.len());
        let group = group_of(key);

        let extending = shift
            && self
                .anchor
                .is_some_and(|anchor| group_of(anchor.key) == group)
            && self
                .cursor
                .is_some_and(|cursor| group_of(cursor.key) == group);
        if extending {
            self.cursor = Some(SelectionPoint { key, offset });
            self.active = Some(key);
            self.dragging = Some(key);
            self.resolve();
            return;
        }

        let selection = match click_count {
            2 => TextSelection::word(text, offset),
            3 => TextSelection::paragraph(text, offset),
            _ => TextSelection::at(offset),
        };
        let range = selection.range();
        self.anchor = Some(SelectionPoint {
            key,
            offset: range.start,
        });
        self.cursor = Some(SelectionPoint {
            key,
            offset: range.end,
        });
        self.active = Some(key);
        self.dragging = Some(key);
        self.resolve();
    }

    /// Extend the in-progress drag to `key`. Any region in the active document
    /// group is accepted, so a drag can cross into adjacent blocks.
    pub fn extend(&mut self, key: u64, offset: usize) {
        if self.dragging.is_none() {
            return;
        }
        let Some(anchor) = self.anchor else {
            return;
        };
        if group_of(anchor.key) != group_of(key) {
            return;
        }
        let offset = match self.entries.get(&key) {
            Some(entry) => snap(&entry.text, offset),
            None => return,
        };
        self.cursor = Some(SelectionPoint { key, offset });
        self.resolve();
    }

    /// End a drag. The active region stays active so `Cmd/Ctrl+C` still works
    /// after the mouse-up.
    pub fn end_drag(&mut self) {
        self.dragging = None;
    }

    /// Keep an entry's text in sync with a streaming render. The selection is
    /// clamped so a shrinking message never points past its buffer.
    pub fn set_text(&mut self, key: u64, text: &str) {
        self.register_text(key, text);
        if self.anchor.is_some() && self.cursor.is_some() {
            self.resolve();
        }
    }

    fn register_text(&mut self, key: u64, text: &str) {
        let entry = self.entries.entry(key).or_default();
        entry.text.clear();
        entry.text.push_str(text);
        entry.selection.clamp(text.len());
    }

    /// Recompute every region's slice from the document-level anchor/cursor.
    fn resolve(&mut self) {
        for entry in self.entries.values_mut() {
            entry.selection = TextSelection::default();
        }
        let (Some(mut anchor), Some(mut cursor)) = (self.anchor, self.cursor) else {
            return;
        };
        if let Some(entry) = self.entries.get(&anchor.key) {
            anchor.offset = anchor.offset.min(entry.text.len());
        }
        if let Some(entry) = self.entries.get(&cursor.key) {
            cursor.offset = cursor.offset.min(entry.text.len());
        }
        self.anchor = Some(anchor);
        self.cursor = Some(cursor);

        let group = group_of(anchor.key);
        if group_of(cursor.key) != group {
            return;
        }
        let (lo, hi) = if anchor.key <= cursor.key {
            (anchor, cursor)
        } else {
            (cursor, anchor)
        };
        let mut keys: Vec<u64> = self
            .entries
            .keys()
            .copied()
            .filter(|key| group_of(*key) == group && *key >= lo.key && *key <= hi.key)
            .collect();
        keys.sort_unstable();
        for key in keys {
            let len = self
                .entries
                .get(&key)
                .map(|entry| entry.text.len())
                .unwrap_or(0);
            let selection = if lo.key == hi.key {
                TextSelection::new(lo.offset.min(len), hi.offset.min(len))
            } else if key == lo.key {
                TextSelection::new(lo.offset.min(len), len)
            } else if key == hi.key {
                TextSelection::new(0, hi.offset.min(len))
            } else {
                TextSelection::new(0, len)
            };
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.selection = selection;
            }
        }
    }

    /// Drop every selection. Called when a real text field takes focus so its
    /// caret/selection wins the next `Cmd/Ctrl+C`.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.active = None;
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

    /// The selected text of the active document selection, if non-empty.
    ///
    /// Adjacent regions are joined with `\n`, matching the line break the
    /// painted selection spans between them.
    pub fn active_selected_text(&self) -> Option<String> {
        let anchor = self.anchor?;
        let cursor = self.cursor?;
        let group = group_of(anchor.key);
        if group_of(cursor.key) != group {
            return None;
        }
        let (lo, hi) = if anchor.key <= cursor.key {
            (anchor, cursor)
        } else {
            (cursor, anchor)
        };
        let mut keys: Vec<u64> = self
            .entries
            .keys()
            .copied()
            .filter(|key| group_of(*key) == group && *key >= lo.key && *key <= hi.key)
            .collect();
        keys.sort_unstable();
        let mut selected = Vec::new();
        for key in keys {
            let entry = &self.entries[&key];
            if let Some(text) = entry.selection.text(&entry.text) {
                selected.push(text);
            }
        }
        if selected.is_empty() {
            None
        } else {
            Some(selected.join("\n"))
        }
    }

    pub fn select_all_active(&mut self) -> bool {
        let Some(key) = self.active else {
            return false;
        };
        let Some(entry) = self.entries.get(&key) else {
            return false;
        };
        let len = entry.text.len();
        self.anchor = Some(SelectionPoint { key, offset: 0 });
        self.cursor = Some(SelectionPoint { key, offset: len });
        self.resolve();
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
        let selection = TextSelection::new(5, 7);
        assert_eq!(selection.range(), 5..7);
    }

    #[test]
    fn the_store_activates_copies_and_selects_all() {
        let mut store = SelectionStore::default();
        store.begin(7, "hello world", 0, 1, false);
        store.extend(7, 5);
        store.end_drag();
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
        store.extend(3, 10);
        store.set_text(3, "short");
        assert_eq!(store.active_selected_text().as_deref(), Some("short"));
    }

    #[test]
    fn a_drag_crosses_adjacent_regions_in_the_same_document() {
        let mut store = SelectionStore::default();
        store.set_text(10, "alpha");
        store.set_text(11, "beta");
        store.set_text(12, "gamma");

        store.begin(10, "alpha", 2, 1, false);
        store.extend(10, 4);
        store.extend(11, 2);
        store.extend(12, 3);
        store.end_drag();

        assert_eq!(store.selection(10).unwrap().text("alpha"), Some("pha"));
        assert_eq!(store.selection(11).unwrap().text("beta"), Some("beta"));
        assert_eq!(store.selection(12).unwrap().text("gamma"), Some("gam"));
        assert_eq!(
            store.active_selected_text().as_deref(),
            Some("pha\nbeta\ngam")
        );
    }

    #[test]
    fn a_backwards_drag_crosses_adjacent_regions() {
        let mut store = SelectionStore::default();
        store.set_text(10, "alpha");
        store.set_text(11, "beta");
        store.set_text(12, "gamma");

        store.begin(12, "gamma", 3, 1, false);
        store.extend(11, 1);
        store.extend(10, 1);
        store.end_drag();

        assert_eq!(store.selection(10).unwrap().text("alpha"), Some("lpha"));
        assert_eq!(store.selection(11).unwrap().text("beta"), Some("beta"));
        assert_eq!(store.selection(12).unwrap().text("gamma"), Some("gam"));
        assert_eq!(
            store.active_selected_text().as_deref(),
            Some("lpha\nbeta\ngam")
        );
    }

    #[test]
    fn shift_click_extends_across_adjacent_regions() {
        let mut store = SelectionStore::default();
        store.set_text(10, "alpha");
        store.set_text(11, "beta");
        store.set_text(12, "gamma");

        store.begin(10, "alpha", 0, 1, false);
        store.begin(12, "gamma", 2, 1, true);
        store.end_drag();

        assert_eq!(
            store.active_selected_text().as_deref(),
            Some("alpha\nbeta\nga")
        );
    }

    #[test]
    fn a_drag_does_not_cross_document_groups() {
        let mut store = SelectionStore::default();
        store.set_text(10, "alpha");
        store.set_text(100_010, "other");

        store.begin(10, "alpha", 0, 1, false);
        store.extend(10, 2);
        store.extend(100_010, 3);
        store.end_drag();

        assert_eq!(store.active_selected_text().as_deref(), Some("al"));
        assert!(store.selection(100_010).unwrap().is_empty());
    }
}
