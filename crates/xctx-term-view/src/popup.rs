//! The completion popup's state, and the bytes sent to the shell when an item is accepted. Drawing it is in
//! `view.rs`, so this can be tested without a window.

use std::ops::Range;

use xctx_term::Completion;

/// The most rows shown at once; a longer list scrolls to keep the selected row in view.
pub(crate) const MAX_ROWS: usize = 8;

/// A completion list on screen.
pub(crate) struct CompletionPopup {
    /// What the shell offered.
    pub(crate) completion: Completion,
    /// The highlighted row.
    pub(crate) selected: usize,
    /// Different for each popup, so its entrance animates once and not on every redraw.
    pub(crate) generation: u64,
}

impl CompletionPopup {
    pub(crate) fn new(completion: Completion, generation: u64) -> Self {
        Self {
            completion,
            selected: 0,
            generation,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.completion.items.len()
    }

    /// Moves the highlight by `delta` rows, wrapping at either end.
    pub(crate) fn move_selection(&mut self, delta: isize) {
        let len = self.len() as isize;
        if len > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
        }
    }

    /// The rows to draw: at most [`MAX_ROWS`], and always including the selected one.
    pub(crate) fn visible(&self) -> Range<usize> {
        let start = (self.selected + 1).saturating_sub(MAX_ROWS);
        start..(start + MAX_ROWS).min(self.len())
    }

    /// What to send the shell to replace the typed word with item `index`: one DEL for each character of the
    /// word, then the text to insert, as if typed.
    pub(crate) fn bytes_for(&self, index: usize) -> Option<Vec<u8>> {
        let item = self.completion.items.get(index)?;
        let mut bytes = vec![0x7f; self.completion.word.chars().count()];
        bytes.extend_from_slice(item.insert.as_bytes());
        Some(bytes)
    }
}

#[cfg(test)]
mod tests {
    use xctx_term::CompletionItem;

    use super::*;

    fn popup(word: &str, names: &[&str]) -> CompletionPopup {
        let items = names
            .iter()
            .map(|name| CompletionItem {
                folder: name.ends_with('/'),
                label: (*name).into(),
                insert: (*name).into(),
            })
            .collect();
        CompletionPopup::new(
            Completion {
                word: word.into(),
                items,
            },
            1,
        )
    }

    #[test]
    fn the_selection_wraps_at_both_ends() {
        let mut popup = popup("", &["a/", "b/", "c/"]);
        assert_eq!(popup.selected, 0);
        popup.move_selection(-1);
        assert_eq!(popup.selected, 2);
        popup.move_selection(1);
        assert_eq!(popup.selected, 0);
        popup.move_selection(2);
        assert_eq!(popup.selected, 2);
    }

    #[test]
    fn a_long_list_scrolls_to_keep_the_selection_in_view() {
        let names: Vec<String> = (0..20).map(|n| format!("d{n}/")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut popup = popup("", &refs);
        assert_eq!(popup.visible(), 0..MAX_ROWS);
        popup.selected = MAX_ROWS - 1;
        assert_eq!(popup.visible(), 0..MAX_ROWS);
        popup.selected = MAX_ROWS;
        assert_eq!(popup.visible(), 1..MAX_ROWS + 1);
        popup.selected = 19;
        assert_eq!(popup.visible(), 12..20);
        assert!(popup.visible().contains(&popup.selected));
    }

    #[test]
    fn accepting_replaces_the_typed_word_with_the_item() {
        let popup = popup("Do", &["Documents/", "Downloads/"]);
        assert_eq!(popup.bytes_for(1), Some(b"\x7f\x7fDownloads/".to_vec()));
        assert_eq!(popup.bytes_for(2), None);
        // Characters, not bytes: `é` is one keystroke to delete.
        let accented = self::popup("é", &["école/"]);
        assert_eq!(
            accented.bytes_for(0),
            Some("\u{7f}école/".as_bytes().to_vec())
        );
        // Nothing typed yet: only the insert.
        assert_eq!(self::popup("", &["a/"]).bytes_for(0), Some(b"a/".to_vec()));
    }
}
