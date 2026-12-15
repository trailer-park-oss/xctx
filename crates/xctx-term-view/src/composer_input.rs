//! Mouse editing for the harness composer's input: hit-testing a pointer against the laid-out
//! text, word and line ranges for double and triple clicks, the selection's highlight rows,
//! and the `__xctx_input__` messages that move the harness's caret and selection.
//!
//! The harness owns the text buffer; xctx only asks it to move the caret or selection
//! (`{"cursor":C,"anchor":A}`) or to delete the selection (`{"cut":true}`), in character
//! indices, as a bracketed paste. The harness re-emits the composer state afterwards.

use std::ops::Range;

use gpui::{Bounds, Pixels, Point, SharedString, TextLayout, point, px};

/// Width given to a selected line break, so a selection across lines shows it.
const NEWLINE_WIDTH: f32 = 6.0;

/// The composer's text as last laid out, kept for hit-testing the pointer.
#[derive(Clone)]
pub(crate) struct InputGeometry {
    pub(crate) layout: TextLayout,
    /// The text as laid out: the composer's text, masked when it is secret. One char per
    /// composer char, so char indices are shared.
    pub(crate) display: SharedString,
}

impl InputGeometry {
    /// The character boundary nearest to `position` (window coordinates), never inside a
    /// grapheme cluster. Above the text is its start, below it its end; left or right of a
    /// row is that row's start or end.
    pub(crate) fn char_for_position(&self, position: Point<Pixels>) -> usize {
        let byte = byte_for_position(&self.layout, position);
        byte_to_char(&self.display, snap_to_grapheme(&self.display, byte))
    }

    /// The highlight rectangles (window coordinates) for the characters `range`, one per row.
    pub(crate) fn selection_rects(&self, range: Range<usize>) -> Vec<Bounds<Pixels>> {
        let start = char_to_byte(&self.display, range.start);
        let end = char_to_byte(&self.display, range.end);
        selection_rects(&self.layout, &self.display, start..end)
    }

    /// The caret's top-left corner (window coordinates) before character `index`.
    pub(crate) fn caret_origin(&self, index: usize) -> Option<Point<Pixels>> {
        self.layout
            .position_for_index(char_to_byte(&self.display, index))
    }

    pub(crate) fn line_height(&self) -> Pixels {
        self.layout.line_height()
    }
}

/// The byte offset of character `index` in `text` (its length past the end).
pub(crate) fn char_to_byte(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(byte, _)| byte)
}

/// The number of characters before byte `byte` of `text` (rounded down to a boundary).
pub(crate) fn byte_to_char(text: &str, byte: usize) -> usize {
    text.char_indices().take_while(|&(b, _)| b < byte).count()
}

/// The byte boundary nearest to `position` in `layout`, which must have been painted.
fn byte_for_position(layout: &TextLayout, position: Point<Pixels>) -> usize {
    let bounds = layout.bounds();
    let line_height = layout.line_height();
    let lines = layout.line_layouts();
    if position.y < bounds.top() {
        return 0;
    }
    let mut top = bounds.top();
    let mut start = 0;
    for line in lines.iter() {
        let height = line_height * (line.wrap_boundaries.len() + 1) as f32;
        if position.y < top + height {
            // Inside the line's rows, clamped to them above and below the text.
            let y = f32::from(position.y - top).clamp(0.0, f32::from(height) - 0.5);
            let local = point(position.x - bounds.left(), px(y));
            let within = match line.closest_index_for_position(local, line_height) {
                Ok(i) | Err(i) => i,
            };
            return start + within.min(line.len());
        }
        top += height;
        start += line.len() + 1;
    }
    // Below the last line: the end of the text.
    start.saturating_sub(1)
}

/// `byte` moved to the nearer edge of the grapheme cluster it falls inside, if any.
pub(crate) fn snap_to_grapheme(text: &str, byte: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation as _;
    let byte = byte.min(text.len());
    for (start, cluster) in text.grapheme_indices(true) {
        let end = start + cluster.len();
        if byte <= start {
            return start;
        }
        if byte < end {
            return if byte - start <= end - byte {
                start
            } else {
                end
            };
        }
    }
    text.len()
}

/// One highlight per visual row for the bytes `range` of `text` as laid out in `layout`.
fn selection_rects(layout: &TextLayout, text: &str, range: Range<usize>) -> Vec<Bounds<Pixels>> {
    let mut rects = Vec::new();
    if range.is_empty() {
        return rects;
    }
    let bounds = layout.bounds();
    let line_height = layout.line_height();
    let mut top = bounds.top();
    let mut start = 0;
    for line in layout.line_layouts() {
        let len = line.len();
        let rows = line.wrap_boundaries.len() + 1;
        let end = start + len;
        // The line break after this line, if the selection takes it.
        let takes_break = end < text.len() && range.start <= end && range.end > end;
        if range.start <= end && range.end > start {
            let unwrapped = &line.unwrapped_layout;
            let boundaries: Vec<usize> = line
                .wrap_boundaries
                .iter()
                .map(|b| unwrapped.runs[b.run_ix].glyphs[b.glyph_ix].index)
                .collect();
            for row in 0..rows {
                let row_start = if row == 0 { 0 } else { boundaries[row - 1] };
                let row_end = boundaries.get(row).copied().unwrap_or(len);
                let sel_start = range.start.saturating_sub(start).max(row_start);
                let sel_end = (range.end - start.min(range.end)).min(row_end);
                let last_row = row + 1 == rows;
                let with_break = last_row && takes_break;
                if sel_start >= sel_end && !(with_break && sel_start <= row_end) {
                    continue;
                }
                let origin_x = unwrapped.x_for_index(row_start);
                let left = unwrapped.x_for_index(sel_start) - origin_x;
                let mut right = unwrapped.x_for_index(sel_end.max(sel_start)) - origin_x;
                // A row the selection runs on past fills to the edge, as on macOS; the
                // last line's break shows as a sliver.
                let continues = (!last_row && range.end > start + row_end)
                    || (with_break && range.end > end + 1);
                if continues {
                    right = right.max(bounds.size.width);
                } else if with_break {
                    right += px(NEWLINE_WIDTH);
                }
                let y = top + line_height * row as f32;
                rects.push(Bounds::from_corners(
                    point(bounds.left() + left, y),
                    point(bounds.left() + right, y + line_height),
                ));
            }
        }
        top += line_height * rows as f32;
        start = end + 1;
    }
    rects
}

/// What kind of character a word is made of, for double-click selection.
#[derive(PartialEq, Eq, Clone, Copy)]
enum CharClass {
    Word,
    Space,
    Newline,
    Punct,
}

fn class(c: char) -> CharClass {
    if c == '\n' {
        CharClass::Newline
    } else if c.is_whitespace() {
        CharClass::Space
    } else if c.is_alphanumeric() || c == '_' {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

/// The run of like characters (a word, a gap, a punctuation run) at character `index`, as
/// a double-click selects it. At the end of a line it is the run before the caret.
pub(crate) fn word_range(text: &str, index: usize) -> Range<usize> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return 0..0;
    }
    let index = index.min(chars.len());
    // On a line break or past the end, take the run before it.
    let at = if index == chars.len() || chars[index] == '\n' {
        if index == 0 || chars[index - 1] == '\n' {
            return index..index;
        }
        index - 1
    } else {
        index
    };
    let kind = class(chars[at]);
    let mut start = at;
    while start > 0 && class(chars[start - 1]) == kind {
        start -= 1;
    }
    let mut end = at + 1;
    while end < chars.len() && class(chars[end]) == kind {
        end += 1;
    }
    start..end
}

/// The line (between line breaks, without them) holding character `index`.
pub(crate) fn line_range(text: &str, index: usize) -> Range<usize> {
    let chars: Vec<char> = text.chars().collect();
    let index = index.min(chars.len());
    let start = chars[..index]
        .iter()
        .rposition(|&c| c == '\n')
        .map_or(0, |p| p + 1);
    let end = chars[index..]
        .iter()
        .position(|&c| c == '\n')
        .map_or(chars.len(), |p| index + p);
    start..end
}

/// The bytes that ask the harness to put the caret at `cursor`, selecting from `anchor`.
pub(crate) fn input_message(cursor: usize, anchor: Option<usize>) -> Vec<u8> {
    let anchor = match anchor {
        Some(a) if a != cursor => a.to_string(),
        _ => "null".to_owned(),
    };
    format!("\x1b[200~__xctx_input__:{{\"cursor\":{cursor},\"anchor\":{anchor}}}\x1b[201~")
        .into_bytes()
}

/// The bytes that ask the harness to delete its selection.
pub(crate) const CUT_MESSAGE: &[u8] = b"\x1b[200~__xctx_input__:{\"cut\":true}\x1b[201~";

/// The bytes that ask the harness to drop attached image `index` (0-based).
pub(crate) fn remove_image_message(index: usize) -> Vec<u8> {
    format!("\x1b[200~__xctx_input__:{{\"remove_image\":{index}}}\x1b[201~").into_bytes()
}

/// How a drag in the composer grows the selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Granularity {
    Char,
    /// By words, from the word first clicked.
    Word(Range<usize>),
    /// By lines, from the line first clicked.
    Line(Range<usize>),
}

/// A press in the composer's input, followed until the button comes up.
#[derive(Debug, Clone)]
pub(crate) struct ComposerDrag {
    /// Where the selection is anchored: the caret before a plain press, or before a
    /// Shift-click.
    pub(crate) anchor: usize,
    pub(crate) granularity: Granularity,
    /// The last pointer position, for scrolling while it rests past the input's edge.
    pub(crate) position: Point<Pixels>,
    /// The scroll ticker runs while this is set.
    pub(crate) autoscroll: bool,
    /// The harness reported a caret or selection other than the one shown during the drag;
    /// it is told the shown one again on release.
    pub(crate) held_echo: bool,
}

impl ComposerDrag {
    /// The `(cursor, anchor)` for the pointer over character `index` of `text`.
    pub(crate) fn selection_to(&self, text: &str, index: usize) -> (usize, usize) {
        let grown = match &self.granularity {
            Granularity::Char => return (index, self.anchor),
            Granularity::Word(origin) => (origin.clone(), word_range(text, index)),
            Granularity::Line(origin) => (origin.clone(), line_range(text, index)),
        };
        let (origin, at) = grown;
        if at.start < origin.start {
            (at.start, origin.end)
        } else {
            (at.end.max(origin.end), origin.start)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_and_byte_offsets_round_trip() {
        let text = "a•b\né";
        assert_eq!(char_to_byte(text, 0), 0);
        assert_eq!(char_to_byte(text, 2), 4);
        assert_eq!(char_to_byte(text, 5), text.len());
        assert_eq!(char_to_byte(text, 99), text.len());
        assert_eq!(byte_to_char(text, 4), 2);
        assert_eq!(byte_to_char(text, text.len()), 5);
    }

    #[test]
    fn carets_never_split_a_grapheme() {
        let family = "a👨‍👩‍👧b";
        let start = 1;
        let end = 1 + "👨‍👩‍👧".len();
        assert_eq!(
            snap_to_grapheme(family, start + 4),
            start,
            "inside, nearer the start"
        );
        assert_eq!(
            snap_to_grapheme(family, end - 1),
            end,
            "inside, nearer the end"
        );
        assert_eq!(snap_to_grapheme(family, end), end);
        assert_eq!(
            snap_to_grapheme("e\u{301}x", 1),
            0,
            "a combining accent stays with its letter"
        );
        assert_eq!(snap_to_grapheme("ab", 9), 2);
    }

    #[test]
    fn words_and_lines() {
        let text = "hello brave world";
        assert_eq!(word_range(text, 8), 6..11);
        assert_eq!(word_range(text, 6), 6..11);
        assert_eq!(word_range(text, 5), 5..6, "the gap between words");
        assert_eq!(
            word_range(text, 17),
            12..17,
            "past the end takes the last word"
        );
        assert_eq!(word_range("a.b", 1), 1..2);
        assert_eq!(word_range("one\n\ntwo", 4), 4..4, "an empty line");
        assert_eq!(word_range("", 0), 0..0);
        assert_eq!(line_range("one\ntwo\nthree", 5), 4..7);
        assert_eq!(line_range("one\ntwo", 0), 0..3);
        assert_eq!(line_range("one\ntwo", 7), 4..7);
    }

    #[test]
    fn messages_are_exact() {
        assert_eq!(
            input_message(6, None),
            b"\x1b[200~__xctx_input__:{\"cursor\":6,\"anchor\":null}\x1b[201~"
        );
        assert_eq!(
            input_message(11, Some(6)),
            b"\x1b[200~__xctx_input__:{\"cursor\":11,\"anchor\":6}\x1b[201~"
        );
        assert_eq!(input_message(3, Some(3)), input_message(3, None));
    }

    #[test]
    fn word_drags_grow_by_words() {
        let text = "hello brave world";
        let drag = ComposerDrag {
            anchor: 6,
            granularity: Granularity::Word(6..11),
            position: Point::default(),
            autoscroll: false,
            held_echo: false,
        };
        assert_eq!(drag.selection_to(text, 14), (17, 6));
        assert_eq!(drag.selection_to(text, 2), (0, 11));
        assert_eq!(drag.selection_to(text, 8), (11, 6));
    }
}
