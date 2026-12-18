use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    anchor: usize,
    focus: usize,
}

impl Selection {
    pub const fn new(anchor: usize, focus: usize) -> Self {
        Self { anchor, focus }
    }

    pub const fn collapsed(offset: usize) -> Self {
        Self {
            anchor: offset,
            focus: offset,
        }
    }

    pub const fn anchor(self) -> usize {
        self.anchor
    }

    pub const fn focus(self) -> usize {
        self.focus
    }

    pub const fn cursor(self) -> usize {
        self.focus()
    }

    pub const fn is_empty(self) -> bool {
        self.anchor == self.focus
    }

    pub const fn is_reversed(self) -> bool {
        self.focus < self.anchor
    }

    pub fn range(self) -> Range<usize> {
        if self.focus < self.anchor {
            self.focus..self.anchor
        } else {
            self.anchor..self.focus
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Utf16Selection {
    pub range: Range<usize>,
    pub reversed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MarkedSelection {
    NoMark,
    MarkedWithoutSelection,
    MarkedWithSelection(Range<usize>),
}

#[derive(Clone, Debug, Default)]
pub struct TextBuffer {
    text: String,
    selection: Selection,
    marked: Option<Range<usize>>,
}

impl TextBuffer {
    pub fn new(text: String) -> Self {
        let end = text.len();
        Self {
            text,
            selection: Selection::collapsed(end),
            marked: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn byte_len(&self) -> usize {
        self.text.len()
    }

    pub fn utf16_len(&self) -> usize {
        self.text.encode_utf16().count()
    }

    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub fn selection_range(&self) -> Range<usize> {
        self.selection.range()
    }

    pub fn has_selection(&self) -> bool {
        !self.selection.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.selection.cursor()
    }

    pub fn is_composing(&self) -> bool {
        self.marked.is_some()
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    pub fn unmark(&mut self) {
        self.marked = None;
    }

    pub fn selected_text(&self) -> Option<&str> {
        if self.has_selection() {
            self.text.get(self.selection_range())
        } else {
            None
        }
    }

    pub fn utf16_selection(&self) -> Utf16Selection {
        let selection = self.selection();
        Utf16Selection {
            range: self.utf16_range_from_bytes(selection.range()),
            reversed: selection.is_reversed(),
        }
    }

    pub fn marked_utf16_range(&self) -> Option<Range<usize>> {
        self.marked
            .clone()
            .map(|range| self.utf16_range_from_bytes(range))
    }

    #[cfg(test)]
    pub fn set_text(&mut self, text: String) {
        *self = Self::new(text);
    }

    pub fn select_range(&mut self, range: Range<usize>) {
        let start = self.boundary_at_or_before(range.start);
        let end = self.boundary_at_or_before(range.end).max(start);
        self.selection = Selection::new(start, end);
    }

    pub fn move_to(&mut self, offset: usize, extend: bool) {
        let offset = self.boundary_at_or_before(offset);
        self.selection = if extend {
            Selection::new(self.selection.anchor(), offset)
        } else {
            Selection::collapsed(offset)
        };
    }

    fn previous(&self) -> usize {
        self.text
            .grapheme_indices(true)
            .rev()
            .find_map(|(offset, _)| (offset < self.cursor()).then_some(offset))
            .unwrap_or(0)
    }

    fn next(&self) -> usize {
        self.text
            .grapheme_indices(true)
            .find_map(|(offset, _)| (offset > self.cursor()).then_some(offset))
            .unwrap_or(self.text.len())
    }

    fn previous_word(&self) -> usize {
        let cursor = self.cursor();
        let Some(prefix) = self.text.get(..cursor) else {
            return cursor;
        };
        prefix
            .split_word_bound_indices()
            .rev()
            .find_map(|(offset, segment)| {
                (!segment.chars().all(char::is_whitespace)).then_some(offset)
            })
            .unwrap_or(0)
    }

    fn next_word(&self) -> usize {
        let cursor = self.cursor();
        self.text
            .split_word_bound_indices()
            .find_map(|(offset, segment)| {
                let end = offset + segment.len();
                (end > cursor && !segment.chars().all(char::is_whitespace)).then_some(end)
            })
            .unwrap_or(self.text.len())
    }

    fn boundary_at_or_before(&self, offset: usize) -> usize {
        let mut offset = offset.min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn byte_offset_from_utf16(text: &str, offset: usize) -> usize {
        let mut count = 0;
        for (byte, ch) in text.char_indices() {
            if count >= offset {
                return byte;
            }
            count += ch.len_utf16();
        }
        text.len()
    }

    pub fn byte_range_from_utf16(&self, range: Range<usize>) -> Range<usize> {
        let start = Self::byte_offset_from_utf16(&self.text, range.start);
        let end = Self::byte_offset_from_utf16(&self.text, range.end).max(start);
        start..end
    }

    fn utf16_len_to_boundary(&self, offset: usize) -> usize {
        match self.text.get(..offset) {
            Some(prefix) => prefix.encode_utf16().count(),
            None => self.text.encode_utf16().count(),
        }
    }

    pub fn utf16_range_from_bytes(&self, range: Range<usize>) -> Range<usize> {
        let start = self.boundary_at_or_before(range.start);
        let end = self.boundary_at_or_before(range.end).max(start);
        self.utf16_len_to_boundary(start)..self.utf16_len_to_boundary(end)
    }

    pub fn utf16_prefix_len(&self, byte_offset: usize) -> usize {
        let offset = self.boundary_at_or_before(byte_offset);
        self.utf16_len_to_boundary(offset)
    }

    pub fn nearest_grapheme_boundary(&self, index: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .map(|(offset, _)| offset)
            .chain(std::iter::once(self.text.len()))
            .min_by_key(|offset| offset.abs_diff(index))
            .unwrap_or(0)
    }

    pub fn replace_text_utf16(&mut self, range: Option<Range<usize>>, text: &str) {
        self.replace(range, text, MarkedSelection::NoMark);
    }

    pub fn replace_and_mark_text_utf16(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
    ) {
        let marked = match selection {
            Some(selection) => MarkedSelection::MarkedWithSelection(selection),
            None => MarkedSelection::MarkedWithoutSelection,
        };
        self.replace(range, text, marked);
    }

    fn replace(&mut self, range: Option<Range<usize>>, text: &str, marked: MarkedSelection) {
        let range = range
            .map(|range| self.byte_range_from_utf16(range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection_range());
        let sanitized = text.replace(['\n', '\r', '\t'], " ");
        let start = range.start;
        self.text.replace_range(range, &sanitized);
        let end = start + sanitized.len();
        self.selection = Selection::collapsed(end);
        self.marked = None;
        match marked {
            MarkedSelection::NoMark => {}
            MarkedSelection::MarkedWithoutSelection => {
                self.marked = (!sanitized.is_empty()).then_some(start..end);
            }
            MarkedSelection::MarkedWithSelection(selection) => {
                self.marked = (!sanitized.is_empty()).then_some(start..end);
                let selection_start = Self::byte_offset_from_utf16(&sanitized, selection.start);
                let selection_end =
                    Self::byte_offset_from_utf16(&sanitized, selection.end).max(selection_start);
                self.selection = Selection::new(start + selection_start, start + selection_end);
            }
        }
    }

    pub fn move_left(&mut self) {
        let offset = if self.selection.is_empty() {
            self.previous()
        } else {
            self.selection_range().start
        };
        self.move_to(offset, false);
    }

    pub fn move_right(&mut self) {
        let offset = if self.selection.is_empty() {
            self.next()
        } else {
            self.selection_range().end
        };
        self.move_to(offset, false);
    }

    pub fn move_word_left(&mut self) {
        self.move_to(self.previous_word(), false);
    }

    pub fn move_word_right(&mut self) {
        self.move_to(self.next_word(), false);
    }

    pub fn select_left(&mut self) {
        self.move_to(self.previous(), true);
    }

    pub fn select_right(&mut self) {
        self.move_to(self.next(), true);
    }

    pub fn select_word_left(&mut self) {
        self.move_to(self.previous_word(), true);
    }

    pub fn select_word_right(&mut self) {
        self.move_to(self.next_word(), true);
    }

    pub fn select_home(&mut self) {
        self.move_to(0, true);
    }

    pub fn select_end(&mut self) {
        self.move_to(self.text.len(), true);
    }

    pub fn select_all(&mut self) {
        self.selection = Selection::new(0, self.text.len());
    }

    pub fn home(&mut self) {
        self.move_to(0, false);
    }

    pub fn end(&mut self) {
        self.move_to(self.text.len(), false);
    }

    fn clear_active_range(&mut self) {
        self.replace(None, "", MarkedSelection::NoMark);
    }

    pub fn backspace(&mut self) {
        if self.selection.is_empty() {
            self.move_to(self.previous(), true);
        }
        self.clear_active_range();
    }

    pub fn delete(&mut self) {
        if self.selection.is_empty() {
            self.move_to(self.next(), true);
        }
        self.clear_active_range();
    }

    pub fn delete_word_backward(&mut self) {
        if self.selection.is_empty() {
            self.move_to(self.previous_word(), true);
        }
        self.clear_active_range();
    }

    pub fn delete_word_forward(&mut self) {
        if self.selection.is_empty() {
            self.move_to(self.next_word(), true);
        }
        self.clear_active_range();
    }

    pub fn delete_to_start(&mut self) {
        if self.selection.is_empty() {
            self.move_to(0, true);
        }
        self.clear_active_range();
    }

    pub fn delete_to_end(&mut self) {
        if self.selection.is_empty() {
            self.move_to(self.text.len(), true);
        }
        self.clear_active_range();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_tracks_anchor_and_focus_with_derived_range() {
        let mut selection = Selection::new(4, 4);
        assert!(selection.is_empty());
        assert!(!selection.is_reversed());
        assert_eq!(selection.range(), 4..4);
        assert_eq!(selection.cursor(), 4);

        selection = Selection::new(2, 7);
        assert!(!selection.is_empty());
        assert!(!selection.is_reversed());
        assert_eq!(selection.range(), 2..7);
        assert_eq!(selection.cursor(), 7);

        selection = Selection::new(9, 3);
        assert!(!selection.is_empty());
        assert!(selection.is_reversed());
        assert_eq!(selection.range(), 3..9);
        assert_eq!(selection.anchor(), 9);
        assert_eq!(selection.focus(), 3);
        assert_eq!(selection.cursor(), 3);
    }

    #[test]
    fn composition_uses_replacement_relative_utf16_ranges() {
        let mut buffer = TextBuffer::new("A🧪B".into());
        buffer.replace_and_mark_text_utf16(Some(1..3), "に🧪", Some(1..3));
        assert_eq!(buffer.text(), "Aに🧪B");
        assert_eq!(buffer.marked_range(), Some(1..8));
        assert_eq!(buffer.selection_range(), 4..8);
        assert_eq!(
            buffer.utf16_range_from_bytes(buffer.selection_range()),
            2..4
        );
        buffer.replace_text_utf16(None, "日本");
        assert_eq!(buffer.text(), "A日本B");
        assert_eq!(buffer.selection_range(), 7..7);
        assert_eq!(buffer.marked_range(), None);
    }

    #[test]
    fn navigation_keeps_combining_marks_and_emoji_sequences_together() {
        let mut buffer = TextBuffer::new("e\u{301}👩🏽‍🔬".into());
        buffer.select_left();
        assert_eq!(buffer.selected_text(), Some("👩🏽‍🔬"));
        buffer.backspace();
        assert_eq!(buffer.text(), "e\u{301}");
        buffer.backspace();
        assert_eq!(buffer.text(), "");
    }

    #[test]
    fn selection_navigation_is_anchor_and_focus_based() {
        let mut buffer = TextBuffer::new("alpha beta".into());
        buffer.home();
        buffer.select_right();
        buffer.select_right();
        assert_eq!(buffer.selection().anchor(), 0);
        assert_eq!(buffer.selection().focus(), 2);
        assert_eq!(buffer.selection_range(), 0..2);
        assert!(!buffer.selection().is_reversed());
        buffer.select_left();
        buffer.select_left();
        buffer.select_left();
        assert_eq!(buffer.selection().anchor(), 0);
        assert_eq!(buffer.selection().focus(), 0);
        buffer.select_all();
        assert_eq!(buffer.selection_range(), 0..10);
        assert_eq!(buffer.selected_text(), Some("alpha beta"));
        buffer.move_left();
        assert_eq!(buffer.selection_range(), 0..0);
        buffer.end();
        buffer.select_word_left();
        assert_eq!(buffer.selected_text(), Some("beta"));
        assert!(buffer.selection().is_reversed());
        buffer.select_right();
        assert_eq!(buffer.selection_range(), 7..10);
        assert!(buffer.selection().is_reversed());
        buffer.move_right();
        assert_eq!(buffer.selection_range(), 10..10);
        assert!(!buffer.selection().is_reversed());
    }

    #[test]
    fn selection_and_editing_are_utf16_safe() {
        let mut buffer = TextBuffer::new("a🧪b".into());
        assert_eq!(buffer.utf16_len(), 4);
        assert_eq!(buffer.byte_range_from_utf16(1..3), 1..5);
        assert_eq!(buffer.utf16_range_from_bytes(1..5), 1..3);
        assert_eq!(buffer.utf16_prefix_len(5), 3);
        assert_eq!(buffer.utf16_selection().range, 4..4);
        assert!(!buffer.utf16_selection().reversed);

        buffer.select_range(1..5);
        assert_eq!(buffer.selected_text(), Some("🧪"));
        let selection = buffer.utf16_selection();
        assert_eq!(selection.range, 1..3);
        assert!(!selection.reversed);

        buffer.replace_text_utf16(Some(1..3), "X");
        assert_eq!(buffer.text(), "aXb");
        assert_eq!(buffer.selection_range(), 2..2);

        buffer.replace_and_mark_text_utf16(None, "界\n\t", Some(0..1));
        assert_eq!(buffer.text(), "aX界  b");
        assert_eq!(buffer.marked_range(), Some(2..7));
        assert_eq!(buffer.selection_range(), 2..5);
    }

    #[test]
    fn replacement_mode_selects_no_mark_mark_only_or_mark_and_selection() {
        let mut buffer = TextBuffer::new("ab".into());
        buffer.select_range(0..1);
        buffer.replace(None, "X", MarkedSelection::NoMark);
        assert_eq!(buffer.text(), "Xb");
        assert_eq!(buffer.marked_range(), None);
        assert_eq!(buffer.selection_range(), 1..1);

        buffer.select_range(0..1);
        buffer.replace(None, "🧪", MarkedSelection::MarkedWithoutSelection);
        assert_eq!(buffer.text(), "🧪b");
        assert_eq!(buffer.marked_range(), Some(0..4));
        assert_eq!(buffer.selection_range(), 4..4);

        buffer.select_range(0..4);
        buffer.replace(None, "Y", MarkedSelection::MarkedWithSelection(0..0));
        assert_eq!(buffer.text(), "Yb");
        assert_eq!(buffer.marked_range(), Some(0..1));
        assert_eq!(buffer.selection_range(), 0..0);
    }

    #[test]
    fn marked_range_uses_marked_conversion_and_unmark_clears_it() {
        let mut buffer = TextBuffer::new("ab".into());
        buffer.replace_and_mark_text_utf16(None, "🧪", None);
        assert!(buffer.is_composing());
        assert_eq!(buffer.marked_range(), Some(2..6));
        assert_eq!(buffer.marked_utf16_range(), Some(2..4));
        buffer.unmark();
        assert!(!buffer.is_composing());
        assert_eq!(buffer.marked_utf16_range(), None);
    }

    #[test]
    fn edits_follow_macos_word_and_line_boundaries() {
        let mut buffer = TextBuffer::new("alpha beta gamma".into());
        buffer.delete_word_backward();
        assert_eq!(buffer.text(), "alpha beta ");
        buffer.delete_word_backward();
        assert_eq!(buffer.text(), "alpha ");
        let mut buffer = TextBuffer::new("alpha beta gamma".into());
        buffer.select_range(6..6);
        buffer.delete_word_forward();
        assert_eq!(buffer.text(), "alpha  gamma");
        let mut buffer = TextBuffer::new("alpha beta".into());
        buffer.delete_to_start();
        assert_eq!(buffer.text(), "");
        let mut buffer = TextBuffer::new("alpha beta".into());
        buffer.select_range(2..2);
        buffer.delete_to_end();
        assert_eq!(buffer.text(), "al");
        let mut buffer = TextBuffer::new("alpha beta".into());
        buffer.select_range(6..6);
        buffer.delete();
        assert_eq!(buffer.text(), "alpha eta");
        let mut buffer = TextBuffer::new("A🧪B".into());
        buffer.move_left();
        buffer.backspace();
        assert_eq!(buffer.text(), "AB");
    }

    #[test]
    fn replacement_sanitizes_control_whitespace_and_resets_selection() {
        let mut buffer = TextBuffer::new("ab".into());
        buffer.select_range(0..2);
        buffer.replace_text_utf16(None, "line\nnext\r\tcell");
        assert_eq!(buffer.text(), "line next  cell");
        assert_eq!(buffer.selection_range(), 15..15);
        assert_eq!(buffer.marked_range(), None);
    }

    #[test]
    fn nearest_grapheme_boundary_snaps_to_cluster_edges() {
        let buffer = TextBuffer::new("e\u{301}👩🏽‍🔬x".into());
        assert_eq!(buffer.nearest_grapheme_boundary(0), 0);
        assert_eq!(buffer.nearest_grapheme_boundary(2), 3);
        assert_eq!(buffer.nearest_grapheme_boundary(3), 3);
        assert_eq!(buffer.nearest_grapheme_boundary(16), 18);
        assert_eq!(
            buffer.nearest_grapheme_boundary(buffer.byte_len() - 1),
            buffer.byte_len() - 1
        );
        assert_eq!(
            buffer.nearest_grapheme_boundary(buffer.byte_len()),
            buffer.byte_len()
        );
        assert_eq!(
            TextBuffer::new(String::new()).nearest_grapheme_boundary(5),
            0
        );
    }

    #[test]
    fn selection_clamps_outside_offsets_and_char_boundaries() {
        let mut buffer = TextBuffer::new("a🧪b".into());
        buffer.select_range(1..99);
        assert_eq!(buffer.selection_range(), 1..6);
        buffer.select_range(2..3);
        assert_eq!(buffer.selection_range(), 1..1);
        buffer.move_to(50, false);
        assert_eq!(buffer.selection_range(), 6..6);
    }
}
