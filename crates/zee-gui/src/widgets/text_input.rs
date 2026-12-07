//! Reusable single-line text input state with full UTF-16 IME composition,
//! cursor navigation, selection, and clipboard editing support.
//!
//! # Architecture & Threading
//! `SingleLineInput` is a pure, GPUI-independent state machine (plus a small
//! rendering helper) so that all cursor math, UTF-16 <-> UTF-8 conversions for
//! `gpui::EntityInputHandler`, IME marked-text composition, selection edits,
//! and clipboard operations can be thoroughly unit-tested headlessly across
//! macOS, Windows, and Linux.
//!
//! # IME Marked-Text Invariant
//! While an OS Input Method Editor (e.g., Japanese Kana-Kanji conversion) is
//! composing text, the preedit string lives directly inside `self.text` and
//! `self.marked_range` stores its exact UTF-8 byte span. This mirrors Zed/GPUI's
//! native `EntityInputHandler` contract so `text_for_range`, `selected_text_range`,
//! `marked_text_range`, and OS candidate-window positioning stay exact for ASCII,
//! CJK, and multi-unit UTF-16 surrogate pairs (emoji).

use std::ops::Range;
use gpui::*;
use crate::widgets::with_alpha;

/// Strips line breaks from text inserted into a single-line input so pasting
/// multi-line clipboard contents never corrupts single-line fields.
pub fn sanitize_single_line(text: &str) -> String {
    text.replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SingleLineInput {
    /// Current UTF-8 text (including any active IME preedit span).
    text: String,
    /// Caret position as a UTF-8 byte offset (`0..=text.len()`, always on a char boundary).
    cursor: usize,
    /// Selection anchor as a UTF-8 byte offset when a selection is active.
    selection_anchor: Option<usize>,
    /// Active IME marked/preedit UTF-8 byte range inside `text`.
    marked_range: Option<Range<usize>>,
}

impl SingleLineInput {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_text(text: impl Into<String>) -> Self {
        let mut input = Self::new();
        input.set_text(text);
        input
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_composing(&self) -> bool {
        self.marked_range.is_some()
    }

    pub fn marked_range_bytes(&self) -> Option<Range<usize>> {
        self.marked_range.clone()
    }

    /// Replaces the entire text, clears selection and IME state, and moves caret to the end.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = sanitize_single_line(&text.into());
        self.cursor = self.text.len();
        self.selection_anchor = None;
        self.marked_range = None;
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.selection_anchor = None;
        self.marked_range = None;
    }

    /// Returns the ordered UTF-8 byte selection range if a non-empty selection exists.
    pub fn selection_range(&self) -> Option<Range<usize>> {
        let anchor = self.selection_anchor?;
        if anchor == self.cursor {
            None
        } else if anchor < self.cursor {
            Some(anchor..self.cursor)
        } else {
            Some(self.cursor..anchor)
        }
    }

    pub fn selection_reversed(&self) -> bool {
        self.selection_anchor
            .map(|anchor| self.cursor < anchor)
            .unwrap_or(false)
    }

    pub fn selected_text(&self) -> Option<&str> {
        let range = self.selection_range()?;
        self.text.get(range)
    }

    pub fn select_all(&mut self) {
        self.marked_range = None;
        if self.text.is_empty() {
            self.selection_anchor = None;
            self.cursor = 0;
        } else {
            self.selection_anchor = Some(0);
            self.cursor = self.text.len();
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    /// Clamps a UTF-8 byte offset to a valid char boundary inside `self.text`.
    fn clamp_to_char_boundary(&self, offset: usize) -> usize {
        let mut idx = offset.min(self.text.len());
        while idx > 0 && !self.text.is_char_boundary(idx) {
            idx -= 1;
        }
        idx
    }

    fn prev_char_boundary(&self, offset: usize) -> usize {
        let idx = self.clamp_to_char_boundary(offset);
        self.text[..idx]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn next_char_boundary(&self, offset: usize) -> usize {
        let idx = self.clamp_to_char_boundary(offset);
        if idx >= self.text.len() {
            return self.text.len();
        }
        self.text[idx..]
            .chars()
            .next()
            .map(|ch| idx + ch.len_utf8())
            .unwrap_or(self.text.len())
    }

    /// Converts a UTF-16 code-unit offset into a UTF-8 byte offset inside `self.text`.
    pub fn offset_from_utf16(&self, utf16_offset: usize) -> usize {
        let mut utf16_count = 0usize;
        for (byte_idx, ch) in self.text.char_indices() {
            if utf16_count >= utf16_offset {
                return byte_idx;
            }
            utf16_count += ch.len_utf16();
        }
        self.text.len()
    }

    /// Converts a UTF-8 byte offset into a UTF-16 code-unit offset inside `self.text`.
    pub fn offset_to_utf16(&self, byte_offset: usize) -> usize {
        let idx = self.clamp_to_char_boundary(byte_offset);
        self.text[..idx].chars().map(char::len_utf16).sum()
    }

    pub fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        let start = self.offset_from_utf16(range_utf16.start);
        let end = self.offset_from_utf16(range_utf16.end);
        if start <= end { start..end } else { end..start }
    }

    pub fn range_to_utf16(&self, range_bytes: &Range<usize>) -> Range<usize> {
        let start = self.offset_to_utf16(range_bytes.start);
        let end = self.offset_to_utf16(range_bytes.end);
        if start <= end { start..end } else { end..start }
    }

    /// Implements `EntityInputHandler::text_for_range`.
    pub fn text_for_range_utf16(&self, range_utf16: Range<usize>) -> Option<(String, Range<usize>)> {
        let byte_range = self.range_from_utf16(&range_utf16);
        let adjusted_utf16 = self.range_to_utf16(&byte_range);
        let slice = self.text.get(byte_range)?;
        Some((slice.to_string(), adjusted_utf16))
    }

    /// Implements `EntityInputHandler::selected_text_range`.
    pub fn selected_range_utf16(&self) -> (Range<usize>, bool) {
        if let Some(sel) = self.selection_range() {
            (self.range_to_utf16(&sel), self.selection_reversed())
        } else {
            let pos = self.offset_to_utf16(self.cursor);
            (pos..pos, false)
        }
    }

    /// Implements `EntityInputHandler::marked_text_range`.
    pub fn marked_range_utf16(&self) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    /// Implements `EntityInputHandler::unmark_text`.
    pub fn unmark_text(&mut self) {
        self.marked_range = None;
    }

    /// Resolves the target byte range to replace for an incoming text/IME edit.
    fn resolve_replacement_byte_range(&self, range_utf16: Option<Range<usize>>) -> Range<usize> {
        if let Some(r_u16) = range_utf16 {
            self.range_from_utf16(&r_u16)
        } else if let Some(marked) = &self.marked_range {
            marked.clone()
        } else if let Some(sel) = self.selection_range() {
            sel
        } else {
            self.cursor..self.cursor
        }
    }

    /// Implements `EntityInputHandler::replace_text_in_range` (committed text / ASCII / IME commit).
    pub fn replace_text_in_range_utf16(&mut self, range_utf16: Option<Range<usize>>, new_text: &str) {
        let sanitized = sanitize_single_line(new_text);
        let byte_range = self.resolve_replacement_byte_range(range_utf16);
        let start = byte_range.start;
        self.text.replace_range(byte_range, &sanitized);
        self.cursor = start + sanitized.len();
        self.selection_anchor = None;
        self.marked_range = None;
    }

    /// Implements `EntityInputHandler::replace_and_mark_text_in_range` (live IME preedit composition).
    pub fn replace_and_mark_text_in_range_utf16(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
    ) {
        let sanitized = sanitize_single_line(new_text);
        let byte_range = self.resolve_replacement_byte_range(range_utf16);
        let start = byte_range.start;
        self.text.replace_range(byte_range, &sanitized);

        if sanitized.is_empty() {
            self.marked_range = None;
            self.cursor = start;
            self.selection_anchor = None;
            return;
        }

        let end = start + sanitized.len();
        self.marked_range = Some(start..end);

        if let Some(sel_rel_u16) = new_selected_range_utf16 {
            let start_u16 = self.offset_to_utf16(start);
            let sel_start = self.offset_from_utf16(start_u16 + sel_rel_u16.start).min(end);
            let sel_end = self.offset_from_utf16(start_u16 + sel_rel_u16.end).min(end);
            if sel_start == sel_end {
                self.cursor = sel_end;
                self.selection_anchor = None;
            } else {
                self.selection_anchor = Some(sel_start);
                self.cursor = sel_end;
            }
        } else {
            self.cursor = end;
            self.selection_anchor = None;
        }
    }

    /// Inserts pasted or programmatic text at the cursor (replacing any active selection/preedit).
    pub fn insert_text(&mut self, text: &str) {
        self.replace_text_in_range_utf16(None, text);
    }

    /// Deletes the active selection or the character immediately before the cursor.
    /// Returns `true` if the buffer changed.
    pub fn backspace(&mut self) -> bool {
        self.marked_range = None;
        if let Some(sel) = self.selection_range() {
            self.text.replace_range(sel.clone(), "");
            self.cursor = sel.start;
            self.selection_anchor = None;
            return true;
        }
        self.selection_anchor = None;
        if self.cursor == 0 {
            return false;
        }
        let prev = self.prev_char_boundary(self.cursor);
        self.text.replace_range(prev..self.cursor, "");
        self.cursor = prev;
        true
    }

    /// Deletes the active selection or the character immediately after the cursor.
    /// Returns `true` if the buffer changed.
    pub fn delete_forward(&mut self) -> bool {
        self.marked_range = None;
        if let Some(sel) = self.selection_range() {
            self.text.replace_range(sel.clone(), "");
            self.cursor = sel.start;
            self.selection_anchor = None;
            return true;
        }
        self.selection_anchor = None;
        if self.cursor >= self.text.len() {
            return false;
        }
        let next = self.next_char_boundary(self.cursor);
        self.text.replace_range(self.cursor..next, "");
        true
    }

    pub fn move_left(&mut self, extend_selection: bool) {
        self.marked_range = None;
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
            self.cursor = self.prev_char_boundary(self.cursor);
            if self.selection_anchor == Some(self.cursor) {
                self.selection_anchor = None;
            }
        } else if let Some(sel) = self.selection_range() {
            self.cursor = sel.start;
            self.selection_anchor = None;
        } else {
            self.cursor = self.prev_char_boundary(self.cursor);
            self.selection_anchor = None;
        }
    }

    pub fn move_right(&mut self, extend_selection: bool) {
        self.marked_range = None;
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
            self.cursor = self.next_char_boundary(self.cursor);
            if self.selection_anchor == Some(self.cursor) {
                self.selection_anchor = None;
            }
        } else if let Some(sel) = self.selection_range() {
            self.cursor = sel.end;
            self.selection_anchor = None;
        } else {
            self.cursor = self.next_char_boundary(self.cursor);
            self.selection_anchor = None;
        }
    }

    pub fn move_home(&mut self, extend_selection: bool) {
        self.marked_range = None;
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
        } else {
            self.selection_anchor = None;
        }
        self.cursor = 0;
        if self.selection_anchor == Some(self.cursor) {
            self.selection_anchor = None;
        }
    }

    pub fn move_end(&mut self, extend_selection: bool) {
        self.marked_range = None;
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
        } else {
            self.selection_anchor = None;
        }
        self.cursor = self.text.len();
        if self.selection_anchor == Some(self.cursor) {
            self.selection_anchor = None;
        }
    }

    /// Returns the selected text if a selection exists, or the full text when non-empty.
    pub fn copy_text(&self) -> Option<String> {
        if let Some(sel) = self.selected_text() {
            Some(sel.to_string())
        } else if !self.text.is_empty() {
            Some(self.text.clone())
        } else {
            None
        }
    }

    /// Cuts the selected text if a selection exists, or cuts the entire field if non-empty.
    pub fn cut_text(&mut self) -> Option<String> {
        self.marked_range = None;
        if let Some(sel) = self.selection_range() {
            let copied = self.text[sel.clone()].to_string();
            self.text.replace_range(sel.clone(), "");
            self.cursor = sel.start;
            self.selection_anchor = None;
            Some(copied)
        } else if !self.text.is_empty() {
            let copied = std::mem::take(&mut self.text);
            self.cursor = 0;
            self.selection_anchor = None;
            Some(copied)
        } else {
            None
        }
    }

    /// Estimates the IME candidate popup anchor bounds for a UTF-16 range within the
    /// rendered input box bounds.
    pub fn ime_bounds_for_range(
        &self,
        range_utf16: Range<usize>,
        box_bounds: Bounds<Pixels>,
        font_size_px: f32,
        padding_left_px: f32,
    ) -> Bounds<Pixels> {
        use unicode_width::UnicodeWidthChar;

        let start_byte = self.offset_from_utf16(range_utf16.start);
        let prefix = &self.text[..start_byte];
        let char_w = font_size_px * 0.6;
        let visual_cols: f32 = prefix
            .chars()
            .map(|c| UnicodeWidthChar::width(c).unwrap_or(1) as f32)
            .sum();
        let x_offset = (padding_left_px + visual_cols * char_w)
            .min((box_bounds.size.width / px(1.0) - 8.0).max(padding_left_px));
        let span_w = (range_utf16.end.saturating_sub(range_utf16.start)).max(1) as f32 * char_w;

        Bounds {
            origin: Point::new(box_bounds.origin.x + px(x_offset), box_bounds.origin.y),
            size: Size::new(px(span_w), box_bounds.size.height.max(px(22.0))),
        }
    }

    /// Renders this single-line input with placeholder, selection highlight,
    /// IME composition underline, and blinking caret at the exact cursor position.
    #[allow(clippy::too_many_arguments)]
    pub fn render_content(
        &self,
        placeholder: &str,
        is_focused: bool,
        blink_visible: bool,
        font_size_px: f32,
        fg: Rgba,
        caret_color: Rgba,
        selection_bg: Rgba,
    ) -> Div {
        let show_caret = is_focused;
        let active_caret_bg = if is_focused && blink_visible {
            caret_color
        } else {
            gpui::rgba(0x00000000)
        };
        let caret_height = px((font_size_px + 2.0).max(12.0));
        let make_caret = || {
            div()
                .flex_none()
                .w(px(2.0))
                .h(caret_height)
                .rounded_xs()
                .bg(active_caret_bg)
        };

        if self.text.is_empty() {
            return div()
                .flex()
                .items_center()
                .gap(px(1.0))
                .overflow_hidden()
                .children(if show_caret { Some(make_caret()) } else { None })
                .child(
                    div()
                        .text_color(with_alpha(fg, 0.45))
                        .text_size(px(font_size_px))
                        .whitespace_nowrap()
                        .child(placeholder.to_string()),
                );
        }

        let mut row = div()
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap();

        // Active IME preedit rendering: show preedit span with an underline
        if let Some(marked) = &self.marked_range {
            let before = &self.text[..marked.start];
            let composing = &self.text[marked.clone()];
            let after = &self.text[marked.end..];

            if !before.is_empty() {
                row = row.child(
                    div()
                        .text_size(px(font_size_px))
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(before.to_string()),
                );
            }
            if !composing.is_empty() {
                row = row.child(
                    div()
                        .text_size(px(font_size_px))
                        .text_color(fg)
                        .border_b_1()
                        .border_color(caret_color)
                        .whitespace_nowrap()
                        .child(composing.to_string()),
                );
            }
            if show_caret {
                row = row.child(make_caret());
            }
            if !after.is_empty() {
                row = row.child(
                    div()
                        .text_size(px(font_size_px))
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(after.to_string()),
                );
            }
            return row;
        }

        // Selection rendering
        if let Some(sel) = self.selection_range() {
            let before = &self.text[..sel.start];
            let selected = &self.text[sel.clone()];
            let after = &self.text[sel.end..];

            if !before.is_empty() {
                row = row.child(
                    div()
                        .text_size(px(font_size_px))
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(before.to_string()),
                );
            }
            if show_caret && self.cursor == sel.start {
                row = row.child(make_caret());
            }
            row = row.child(
                div()
                    .text_size(px(font_size_px))
                    .text_color(fg)
                    .bg(selection_bg)
                    .rounded_xs()
                    .whitespace_nowrap()
                    .child(selected.to_string()),
            );
            if show_caret && self.cursor == sel.end {
                row = row.child(make_caret());
            }
            if !after.is_empty() {
                row = row.child(
                    div()
                        .text_size(px(font_size_px))
                        .text_color(fg)
                        .whitespace_nowrap()
                        .child(after.to_string()),
                );
            }
            return row;
        }

        // Standard cursor split rendering (supports caret in middle of text)
        let cursor = self.clamp_to_char_boundary(self.cursor);
        let before = &self.text[..cursor];
        let after = &self.text[cursor..];
        if !before.is_empty() {
            row = row.child(
                div()
                    .text_size(px(font_size_px))
                    .text_color(fg)
                    .whitespace_nowrap()
                    .child(before.to_string()),
            );
        }
        if show_caret {
            row = row.child(make_caret());
        }
        if !after.is_empty() {
            row = row.child(
                div()
                    .text_size(px(font_size_px))
                    .text_color(fg)
                    .whitespace_nowrap()
                    .child(after.to_string()),
            );
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::{sanitize_single_line, SingleLineInput};

    #[test]
    fn test_japanese_ime_composition_commit_and_utf16_surrogates() {
        let mut input = SingleLineInput::from_text("hello 世界");
        // Move cursor left before '界'
        input.move_left(false);
        assert_eq!(input.cursor(), "hello 世".len());

        // Start Japanese IME preedit in the middle of the string
        input.replace_and_mark_text_in_range_utf16(None, "にほん", None);
        assert_eq!(input.text(), "hello 世にほん界");
        assert!(input.is_composing());
        let marked_u16 = input.marked_range_utf16().expect("marked range must be set");
        assert_eq!(marked_u16, 7..10);

        // Update preedit to kanji candidate
        input.replace_and_mark_text_in_range_utf16(None, "日本", None);
        assert_eq!(input.text(), "hello 世日本界");
        assert_eq!(input.marked_range_utf16(), Some(7..9));

        // Commit IME text via OS passing marked range
        input.replace_text_in_range_utf16(Some(7..9), "日本");
        assert_eq!(input.text(), "hello 世日本界");
        assert!(!input.is_composing());
        assert_eq!(input.cursor(), "hello 世日本".len());

        // Surrogate pair emoji (2 UTF-16 code units, 4 UTF-8 bytes)
        input.set_text("a😀b");
        assert_eq!(input.offset_to_utf16(input.text().len()), 4);
        assert_eq!(input.offset_from_utf16(3), "a😀".len());
        let (slice, adjusted) = input.text_for_range_utf16(1..3).unwrap();
        assert_eq!(slice, "😀");
        assert_eq!(adjusted, 1..3);
    }

    #[test]
    fn test_cursor_navigation_selection_and_clipboard_operations() {
        let mut input = SingleLineInput::from_text("abc日本語def");
        input.move_home(false);
        assert_eq!(input.cursor(), 0);

        // Extend selection over "abc"
        input.move_right(true);
        input.move_right(true);
        input.move_right(true);
        assert_eq!(input.selected_text(), Some("abc"));
        assert_eq!(input.copy_text().as_deref(), Some("abc"));

        // Cut selected range only
        assert_eq!(input.cut_text().as_deref(), Some("abc"));
        assert_eq!(input.text(), "日本語def");
        assert_eq!(input.cursor(), 0);

        // Paste multi-line clipboard content -> sanitized to single line
        input.insert_text("検索\r\nテスト");
        assert_eq!(input.text(), "検索 テスト日本語def");

        // Select all & replace via typing
        input.select_all();
        assert_eq!(input.selected_text(), Some("検索 テスト日本語def"));
        input.replace_text_in_range_utf16(None, "新しい語");
        assert_eq!(input.text(), "新しい語");

        // Backspace and forward delete across multi-byte boundaries
        input.move_left(false);
        assert!(input.backspace());
        assert_eq!(input.text(), "新し語");
        assert!(input.delete_forward());
        assert_eq!(input.text(), "新し");
    }

    #[test]
    fn test_sanitize_single_line() {
        assert_eq!(sanitize_single_line("foo\r\nbar\nbaz\rqux"), "foo bar baz qux");
    }

    #[test]
    fn test_collapsed_selection_anchor_cleared_prevents_oob_and_utf8_panic() {
        // Case 1: Shift+Right at EOL followed by Backspace must not leave stale anchor past text.len()
        let mut input = SingleLineInput::from_text("ab");
        input.move_right(true);
        assert_eq!(input.selection_range(), None);
        assert!(input.backspace());
        assert_eq!(input.text(), "a");
        assert_eq!(input.selection_range(), None);
        assert_eq!(input.selected_text(), None);

        // Case 2: Shift+Right then Shift+Left before CJK char followed by Backspace must not
        // leave a mid-UTF-8-char selection anchor
        let mut utf8 = SingleLineInput::from_text("ab日");
        utf8.move_home(false);
        utf8.move_right(false);
        utf8.move_right(false); // cursor = 2 (before '日')
        utf8.move_right(true);
        utf8.move_left(true); // collapsed back to 2
        assert!(utf8.backspace());
        assert_eq!(utf8.text(), "a日");
        assert_eq!(utf8.selection_range(), None);
        assert_eq!(utf8.selected_text(), None);

        // Case 3: delete_forward with collapsed anchor followed by backspace
        let mut del = SingleLineInput::from_text("ab日");
        del.move_home(false);
        del.move_right(false);
        del.move_right(false);
        del.move_right(true);
        del.move_left(true);
        assert!(del.delete_forward());
        assert!(del.backspace());
        assert_eq!(del.text(), "a");
        assert_eq!(del.selection_range(), None);
    }
}
