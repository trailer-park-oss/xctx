//! The model's two big collections, shared between snapshots.
//!
//! A host shows the model by cloning it into an `Arc` after each batch of frames. [`Entries`] and [`ToolRuns`]
//! hold each item behind its own `Arc`, so that clone copies pointers, and the reducer copies an item only when
//! it changes one that a snapshot still holds (`Arc::make_mut`). An item that did not change keeps its pointer,
//! so a view can tell it apart from a changed one with [`Entries::same_at`] and [`ToolRuns::same`] without
//! comparing contents.

use std::collections::HashMap;
use std::ops::Index;
use std::sync::Arc;

use crate::model::{Entry, ToolRun};

/// The transcript's entries, oldest first. Reads give `&Entry`; writes copy an entry only when a snapshot shares it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Entries(Vec<Arc<Entry>>);

/// An iterator over `&Entry`.
pub type EntriesIter<'a> =
    std::iter::Map<std::slice::Iter<'a, Arc<Entry>>, fn(&'a Arc<Entry>) -> &'a Entry>;

impl Entries {
    /// How many entries there are.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Entry `i`, if there is one.
    pub fn get(&self, i: usize) -> Option<&Entry> {
        self.0.get(i).map(Arc::as_ref)
    }

    /// The entries, oldest first.
    pub fn iter(&self) -> EntriesIter<'_> {
        self.0.iter().map(Arc::as_ref)
    }

    /// Entry `i` as the shared pointer, for a caller that keeps it past this snapshot without copying it.
    pub fn shared(&self, i: usize) -> Option<&Arc<Entry>> {
        self.0.get(i)
    }

    /// Whether entry `i` is the same here and in `other`: both missing, the same pointer (nothing wrote to it
    /// between the two snapshots), or equal contents.
    pub fn same_at(&self, i: usize, other: &Entries) -> bool {
        match (self.0.get(i), other.0.get(i)) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
            _ => false,
        }
    }

    /// Whether entry `i` is the very same pointer here and in `other`, a cheap "unchanged" that never compares.
    pub fn ptr_eq_at(&self, i: usize, other: &Entries) -> bool {
        matches!((self.0.get(i), other.0.get(i)), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
    }

    /// Entry `i` for writing; copied first when a snapshot shares it.
    pub fn get_mut(&mut self, i: usize) -> Option<&mut Entry> {
        self.0.get_mut(i).map(Arc::make_mut)
    }

    /// Add `entry` at the end.
    pub fn push(&mut self, entry: Entry) {
        self.0.push(Arc::new(entry));
    }

    /// Put `entry` at `at` (clamped to the end), moving the rest down.
    pub fn insert(&mut self, at: usize, entry: Entry) {
        let at = at.min(self.0.len());
        self.0.insert(at, Arc::new(entry));
    }

    /// Remove every entry.
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl Index<usize> for Entries {
    type Output = Entry;

    fn index(&self, i: usize) -> &Entry {
        &self.0[i]
    }
}

impl<'a> IntoIterator for &'a Entries {
    type Item = &'a Entry;
    type IntoIter = EntriesIter<'a>;

    fn into_iter(self) -> EntriesIter<'a> {
        self.iter()
    }
}

impl FromIterator<Entry> for Entries {
    fn from_iter<I: IntoIterator<Item = Entry>>(iter: I) -> Self {
        Entries(iter.into_iter().map(Arc::new).collect())
    }
}

impl From<Vec<Entry>> for Entries {
    fn from(entries: Vec<Entry>) -> Self {
        entries.into_iter().collect()
    }
}

/// Every tool call by id. Reads give `&ToolRun`; writes copy a run only when a snapshot shares it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolRuns(HashMap<Arc<str>, Arc<ToolRun>>);

impl ToolRuns {
    /// How many calls there are.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The call `id`, if known.
    pub fn get(&self, id: &str) -> Option<&ToolRun> {
        self.0.get(id).map(Arc::as_ref)
    }

    /// The call `id` as the shared pointer, for a caller that keeps it past this snapshot without copying it.
    pub fn shared(&self, id: &str) -> Option<&Arc<ToolRun>> {
        self.0.get(id)
    }

    /// Whether call `id` is known.
    pub fn contains_key(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    /// Whether call `id` is the same here and in `other`: both missing, the same pointer, or equal contents.
    pub fn same(&self, id: &str, other: &ToolRuns) -> bool {
        match (self.0.get(id), other.0.get(id)) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
            _ => false,
        }
    }

    /// The call ids, in no particular order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(AsRef::as_ref)
    }

    /// The calls, in no particular order.
    pub fn values(&self) -> impl Iterator<Item = &ToolRun> {
        self.0.values().map(Arc::as_ref)
    }

    /// The call `id` for writing; copied first when a snapshot shares it.
    pub fn get_mut(&mut self, id: &str) -> Option<&mut ToolRun> {
        self.0.get_mut(id).map(Arc::make_mut)
    }

    /// Record `run` under `id`, replacing what was there.
    pub fn insert(&mut self, id: String, run: ToolRun) {
        self.0.insert(Arc::from(id), Arc::new(run));
    }

    /// Remove every call.
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl Index<&str> for ToolRuns {
    type Output = ToolRun;

    fn index(&self, id: &str) -> &ToolRun {
        &self.0[id]
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::model::{Level, ToolState};

    fn notice(text: &str) -> Entry {
        Entry::Notice {
            level: Level::Info,
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_clone_shares_items_and_a_write_copies_only_the_one_written() {
        let mut entries: Entries = vec![notice("a"), notice("b")].into();
        let snapshot = entries.clone();
        if let Some(Entry::Notice { text, .. }) = entries.get_mut(1) {
            text.push('!');
        }
        assert!(entries.ptr_eq_at(0, &snapshot));
        assert!(!entries.ptr_eq_at(1, &snapshot));
        assert!(entries.same_at(0, &snapshot) && !entries.same_at(1, &snapshot));
        assert!(matches!(&snapshot[1], Entry::Notice { text, .. } if text == "b"));
        assert!(entries.same_at(2, &snapshot), "both missing is the same");

        let mut tools = ToolRuns::default();
        let run = ToolRun {
            id: "t".into(),
            name: "bash".into(),
            args: Value::Null,
            state: ToolState::Running,
            output: String::new(),
            details: Value::Null,
        };
        tools.insert("t".into(), run);
        let before = tools.clone();
        assert!(tools.same("t", &before));
        if let Some(run) = tools.get_mut("t") {
            run.state = ToolState::Done;
        }
        assert!(!tools.same("t", &before));
        assert_eq!(before["t"].state, ToolState::Running);
    }
}
