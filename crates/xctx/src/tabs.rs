//! The window-free rules for tabs: finding a tab or a pane, reordering tabs, merging one into another's layout and
//! moving one pane to another tab. They are generic over what a pane holds so they can be tested without terminals
//! or a window.

use std::fmt;
use std::path::Path;

use xctx_layout::{DropEdge, LayoutError, PaneId, PaneTree};

use crate::workspace::Tab;

/// A tab's id: stable for the tab's life and never reused in a run (tabs and panes draw ids from one counter).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TabId(pub(crate) u64);

impl fmt::Display for TabId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Where on a tab a drop lands: its left or right quarter puts the dropped tab before or after it, the middle joins
/// the dropped tab or pane to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabZone {
    /// Just before the tab.
    Before,
    /// Into the tab's layout.
    Join,
    /// Just after the tab.
    After,
}

impl TabZone {
    /// The zone at `fraction` of the way across a tab (0 is its left edge, 1 its right edge).
    pub(crate) fn at(fraction: f32) -> Self {
        if fraction < 0.25 {
            Self::Before
        } else if fraction > 0.75 {
            Self::After
        } else {
            Self::Join
        }
    }
}

/// What a drop on the tab strip does: join a tab's layout, or land in the gap before the tab at an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarTarget {
    /// Into the tab with this id.
    Join(TabId),
    /// Into the gap before the tab at this index (the tab count is the gap after the last tab).
    Slot(usize),
}

/// Where a pointer at `x` lands on tabs laid out as `spans` (each tab's id, left edge and width, in tab order):
/// the middle of a tab joins it, its left or right quarter is the gap beside it, and anywhere before the first
/// tab or after the last is the gap at that end. `None` between two tabs, such as in a gap a drag has already
/// opened, which keeps whatever that gap stands for, and when there are no tabs.
pub(crate) fn bar_target(spans: &[(TabId, f32, f32)], x: f32) -> Option<BarTarget> {
    let (first, last) = (spans.first()?, spans.last()?);
    if x < first.1 {
        return Some(BarTarget::Slot(0));
    }
    if x >= last.1 + last.2 {
        return Some(BarTarget::Slot(spans.len()));
    }
    let (index, (id, left, width)) = spans
        .iter()
        .enumerate()
        .find(|(_, (_, left, width))| x >= *left && x < left + width)?;
    let zone = TabZone::at((x - left) / width.max(f32::EPSILON));
    Some(match slot_at(index, zone) {
        Some(slot) => BarTarget::Slot(slot),
        None => BarTarget::Join(*id),
    })
}

/// A short label for directory `path`: `~` for the home directory, else its last component (the whole path for
/// `/`).
pub(crate) fn directory_label(path: &Path, home: Option<&Path>) -> String {
    if home.is_some_and(|home| home == path) {
        return "~".to_owned();
    }
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// What a terminal pane is called in its tab and header: `harness · <folder>` while the xctx harness runs in it
/// (the title a shell set before it started would be stale), else the title the program set (OSC 0/2), else its
/// working directory's name, else `shell`.
pub(crate) fn terminal_title(
    program_title: Option<&str>,
    harness: bool,
    cwd: Option<&Path>,
    home: Option<&Path>,
) -> String {
    let folder = cwd.map(|cwd| directory_label(cwd, home));
    if harness {
        return match folder {
            Some(folder) => format!("harness · {folder}"),
            None => "harness".to_owned(),
        };
    }
    if let Some(title) = program_title
        .map(str::trim)
        .filter(|title| !title.is_empty())
    {
        return title.to_owned();
    }
    folder.unwrap_or_else(|| "shell".to_owned())
}

/// Like [`terminal_title`], for a terminal whose foreground program is `program` (a full-screen program such as
/// `htop`, `None` at the shell): the program's own title when it set one naming it, else `<program> · <folder>`,
/// as a title the shell set before the program started would be stale.
pub(crate) fn program_title(
    program_title: Option<&str>,
    program: Option<&str>,
    harness: bool,
    cwd: Option<&Path>,
    home: Option<&Path>,
) -> String {
    let Some(program) = program.filter(|_| !harness) else {
        return terminal_title(program_title, harness, cwd, home);
    };
    if let Some(title) = program_title
        .map(str::trim)
        .filter(|title| title.to_lowercase().contains(&program.to_lowercase()))
    {
        return title.to_owned();
    }
    match cwd.map(|cwd| directory_label(cwd, home)) {
        Some(folder) => format!("{program} · {folder}"),
        None => program.to_owned(),
    }
}

/// Why a merge or a move did not happen. The tabs are unchanged in every case.
#[derive(Debug, PartialEq)]
pub(crate) enum MergeError {
    /// A tab to merge is not open (it may have been closed mid-drag).
    UnknownTab(TabId),
    /// A pane to move is in no tab.
    UnknownPane(PaneId),
    /// A tab or pane was dropped on the tab it is already in.
    SameTab,
    /// The layouts could not be joined, such as when the target pane is gone.
    Layout(LayoutError),
}

impl fmt::Display for MergeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTab(id) => write!(f, "tab {id} is not open"),
            Self::UnknownPane(pane) => write!(f, "pane {} is not in any tab", pane.0),
            Self::SameTab => write!(f, "it is already in that tab"),
            Self::Layout(error) => write!(f, "{error}"),
        }
    }
}

/// The position of tab `id` in `tabs`.
pub(crate) fn index_of<P>(tabs: &[Tab<P>], id: TabId) -> Option<usize> {
    tabs.iter().position(|tab| tab.id == id)
}

/// The position of the tab that holds `pane` now, wherever it moved since it started (pane ids are unique across
/// tabs and never reused, so at most one holds it).
pub(crate) fn locate<P>(tabs: &[Tab<P>], pane: PaneId) -> Option<usize> {
    tabs.iter().position(|tab| tab.tree.contains(pane))
}

/// Move tab `id` to position `to` (past the end means the end), keeping the same tab shown: `active` follows the
/// shown tab to its new position. An unknown tab changes nothing.
pub(crate) fn reorder<P>(tabs: &mut Vec<Tab<P>>, active: &mut usize, id: TabId, to: usize) {
    let Some(from) = index_of(tabs, id) else {
        return;
    };
    let to = to.min(tabs.len().saturating_sub(1));
    if from == to {
        return;
    }
    let shown = tabs.get(*active).map(|tab| tab.id);
    let tab = tabs.remove(from);
    tabs.insert(to, tab);
    if let Some(shown) = shown
        && let Some(index) = index_of(tabs, shown)
    {
        *active = index;
    }
}

/// The gap between tabs that a drop `zone` of the tab at `index` stands for: gap `i` is just before the tab at `i`
/// (gap `len` is after the last tab). `None` for the middle of a tab, which joins it instead.
pub(crate) fn slot_at(index: usize, zone: TabZone) -> Option<usize> {
    match zone {
        TabZone::Before => Some(index),
        TabZone::After => Some(index + 1),
        TabZone::Join => None,
    }
}

/// Whether dropping tab `id` into gap `slot` would leave it where it is (the gaps on either side of it).
pub(crate) fn slot_keeps_tab<P>(tabs: &[Tab<P>], id: TabId, slot: usize) -> bool {
    index_of(tabs, id).is_some_and(|from| slot == from || slot == from + 1)
}

/// Move tab `id` into gap `slot` (see [`slot_at`]; past the end means the end), keeping the same tab shown. An
/// unknown tab changes nothing.
pub(crate) fn move_tab_to_slot<P>(
    tabs: &mut Vec<Tab<P>>,
    active: &mut usize,
    id: TabId,
    slot: usize,
) {
    let Some(from) = index_of(tabs, id) else {
        return;
    };
    // Taking the tab out shifts every gap after it down by one.
    let to = if from < slot { slot - 1 } else { slot };
    reorder(tabs, active, id, to);
}

/// Put all of tab `source` beside pane `target` of tab `dest`, on `edge` of it (a middle drop takes the right
/// side). The source tab is removed and its panes join `dest`. Returns `dest`'s position afterwards, which the
/// caller shows. On an error nothing changes.
pub(crate) fn merge<P>(
    tabs: &mut Vec<Tab<P>>,
    source: TabId,
    dest: TabId,
    target: PaneId,
    edge: DropEdge,
) -> Result<usize, MergeError> {
    let from = index_of(tabs, source).ok_or(MergeError::UnknownTab(source))?;
    let into = index_of(tabs, dest).ok_or(MergeError::UnknownTab(dest))?;
    if from == into {
        return Err(MergeError::SameTab);
    }
    let joining = tabs[from].tree.clone();
    tabs[into]
        .tree
        .graft(target, edge, &joining)
        .map_err(MergeError::Layout)?;
    let source_tab = tabs.remove(from);
    let into = if from < into { into - 1 } else { into };
    tabs[into].panes.extend(source_tab.panes);
    Ok(into)
}

/// Move `pane` out of the tab it is in and beside pane `target` of tab `dest`, on `edge` of it (a middle drop takes
/// the right side). A pane that was its tab's only one takes that tab with it, as a merge. Returns `dest`'s
/// position afterwards. On an error nothing changes.
pub(crate) fn move_pane<P>(
    tabs: &mut Vec<Tab<P>>,
    pane: PaneId,
    dest: TabId,
    target: PaneId,
    edge: DropEdge,
) -> Result<usize, MergeError> {
    let into = index_of(tabs, dest).ok_or(MergeError::UnknownTab(dest))?;
    let from = locate(tabs, pane).ok_or(MergeError::UnknownPane(pane))?;
    if from == into {
        return Err(MergeError::SameTab);
    }
    if tabs[from].tree.panes().len() <= 1 {
        return merge(tabs, tabs[from].id, dest, target, edge);
    }
    let mut joined = tabs[into].tree.clone();
    joined
        .graft(target, edge, &PaneTree::new(pane))
        .map_err(MergeError::Layout)?;
    let mut left = tabs[from].tree.clone();
    left.close(pane).map_err(MergeError::Layout)?;
    let Some(payload) = tabs[from].panes.remove(&pane) else {
        return Err(MergeError::UnknownPane(pane));
    };
    tabs[from].tree = left;
    tabs[into].tree = joined;
    tabs[into].panes.insert(pane, payload);
    Ok(into)
}

/// Pull `pane` out of its tab into a new tab with id `new_id`, placed in gap `slot` between tabs (see
/// [`slot_at`]; past the end means the end). A pane alone in its tab has nothing to leave, so its whole tab moves
/// there instead. Returns the position of the tab now holding the pane. On an error nothing changes.
pub(crate) fn detach_pane<P>(
    tabs: &mut Vec<Tab<P>>,
    active: &mut usize,
    pane: PaneId,
    new_id: TabId,
    slot: usize,
) -> Result<usize, MergeError> {
    let from = locate(tabs, pane).ok_or(MergeError::UnknownPane(pane))?;
    if tabs[from].tree.panes().len() <= 1 {
        let id = tabs[from].id;
        move_tab_to_slot(tabs, active, id, slot);
        return index_of(tabs, id).ok_or(MergeError::UnknownTab(id));
    }
    let mut left = tabs[from].tree.clone();
    left.close(pane).map_err(MergeError::Layout)?;
    let Some(payload) = tabs[from].panes.remove(&pane) else {
        return Err(MergeError::UnknownPane(pane));
    };
    tabs[from].tree = left;
    let at = slot.min(tabs.len());
    let shown = tabs.get(*active).map(|tab| tab.id);
    tabs.insert(
        at,
        Tab {
            id: new_id,
            tree: PaneTree::new(pane),
            panes: std::collections::HashMap::from([(pane, payload)]),
        },
    );
    if let Some(shown) = shown
        && let Some(index) = index_of(tabs, shown)
    {
        *active = index;
    }
    Ok(at)
}

#[cfg(test)]
mod tests {
    use xctx_layout::{Rect, SplitAxis};

    use super::*;

    const WINDOW: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };

    /// A tab with one pane per id in `panes`, side by side, each holding its own id as a label.
    fn tab(id: u64, panes: &[u64]) -> Tab<u64> {
        let mut tree = PaneTree::new(PaneId(panes[0]));
        for pair in panes.windows(2) {
            assert!(
                tree.split(PaneId(pair[0]), SplitAxis::Horizontal, PaneId(pair[1]), 0.5)
                    .is_ok()
            );
        }
        Tab {
            id: TabId(id),
            tree,
            panes: panes.iter().map(|p| (PaneId(*p), *p)).collect(),
        }
    }

    fn ids(tabs: &[Tab<u64>]) -> Vec<u64> {
        tabs.iter().map(|tab| tab.id.0).collect()
    }

    fn pane_ids(tab: &Tab<u64>) -> Vec<u64> {
        tab.tree.panes().into_iter().map(|p| p.0).collect()
    }

    /// Three single-pane tabs, 1 (pane 11), 2 (pane 12) and 3 (pane 13).
    fn three() -> Vec<Tab<u64>> {
        vec![tab(1, &[11]), tab(2, &[12]), tab(3, &[13])]
    }

    fn rect_of(tab: &Tab<u64>, pane: u64) -> Rect {
        let layout = tab.tree.layout(WINDOW, 0.0);
        let found = layout.pane(PaneId(pane));
        assert!(found.is_some(), "pane {pane} is laid out");
        found.unwrap_or(WINDOW)
    }

    fn assert_rect(rect: Rect, x: f32, y: f32, width: f32, height: f32) {
        let close = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(
            close(rect.x, x)
                && close(rect.y, y)
                && close(rect.width, width)
                && close(rect.height, height),
            "{rect:?} is not ({x}, {y}, {width}, {height})"
        );
    }

    /// Whether every pane of the tab has its payload and the tree holds no other.
    fn consistent(tab: &Tab<u64>) -> bool {
        let mut in_tree = pane_ids(tab);
        let mut held: Vec<u64> = tab.panes.keys().map(|p| p.0).collect();
        in_tree.sort_unstable();
        held.sort_unstable();
        in_tree == held && tab.panes.iter().all(|(id, label)| id.0 == *label)
    }

    #[test]
    fn zones_split_a_tab_into_quarters_and_a_middle_half() {
        assert_eq!(TabZone::at(0.0), TabZone::Before);
        assert_eq!(TabZone::at(0.24), TabZone::Before);
        assert_eq!(TabZone::at(0.25), TabZone::Join);
        assert_eq!(TabZone::at(0.5), TabZone::Join);
        assert_eq!(TabZone::at(0.75), TabZone::Join);
        assert_eq!(TabZone::at(0.76), TabZone::After);
        assert_eq!(TabZone::at(1.0), TabZone::After);
    }

    #[test]
    fn index_of_finds_open_tabs_and_not_closed_ones() {
        let tabs = three();
        assert_eq!(index_of(&tabs, TabId(1)), Some(0));
        assert_eq!(index_of(&tabs, TabId(3)), Some(2));
        assert_eq!(index_of(&tabs, TabId(9)), None);
    }

    #[test]
    fn a_pane_is_found_in_its_own_tab_and_after_it_moved_to_another() {
        let mut tabs = vec![tab(1, &[11, 12]), tab(2, &[21])];
        assert_eq!(locate(&tabs, PaneId(12)), Some(0));
        assert!(move_pane(&mut tabs, PaneId(12), TabId(2), PaneId(21), DropEdge::Right).is_ok());
        // Started in tab 1, it is found in tab 2.
        assert_eq!(locate(&tabs, PaneId(12)), Some(1));
        assert_eq!(locate(&tabs, PaneId(11)), Some(0));
        assert_eq!(locate(&tabs, PaneId(99)), None);
    }

    #[test]
    fn a_pane_of_a_merged_away_tab_is_found_in_the_tab_it_joined() {
        let mut tabs = three();
        assert!(merge(&mut tabs, TabId(1), TabId(2), PaneId(12), DropEdge::Right).is_ok());
        assert_eq!(locate(&tabs, PaneId(11)), Some(0));
        assert_eq!(tabs[0].id, TabId(2));
    }

    #[test]
    fn reordering_moves_a_tab_forward_and_back() {
        let mut tabs = three();
        let mut active = 0;
        reorder(&mut tabs, &mut active, TabId(1), 2);
        assert_eq!(ids(&tabs), [2, 3, 1]);
        reorder(&mut tabs, &mut active, TabId(1), 0);
        assert_eq!(ids(&tabs), [1, 2, 3]);
    }

    #[test]
    fn reordering_past_the_end_goes_to_the_end_and_to_itself_changes_nothing() {
        let mut tabs = three();
        let mut active = 1;
        reorder(&mut tabs, &mut active, TabId(1), 99);
        assert_eq!(ids(&tabs), [2, 3, 1]);
        let before = ids(&tabs);
        reorder(&mut tabs, &mut active, TabId(3), 1);
        assert_eq!(ids(&tabs), before);
    }

    #[test]
    fn reordering_an_unknown_tab_or_a_single_tab_changes_nothing() {
        let mut tabs = three();
        let mut active = 0;
        reorder(&mut tabs, &mut active, TabId(9), 0);
        assert_eq!(ids(&tabs), [1, 2, 3]);
        let mut one = vec![tab(1, &[11])];
        reorder(&mut one, &mut active, TabId(1), 5);
        assert_eq!(ids(&one), [1]);
    }

    #[test]
    fn the_shown_tab_stays_shown_whichever_tab_moves() {
        let mut tabs = three();
        let mut active = 0;
        reorder(&mut tabs, &mut active, TabId(1), 2);
        assert_eq!(tabs[active].id, TabId(1));
        let mut tabs = three();
        let mut active = 1;
        reorder(&mut tabs, &mut active, TabId(1), 2);
        assert_eq!(tabs[active].id, TabId(2));
        let mut tabs = three();
        let mut active = 1;
        reorder(&mut tabs, &mut active, TabId(3), 0);
        assert_eq!(tabs[active].id, TabId(2));
        let mut tabs = three();
        let mut active = 0;
        reorder(&mut tabs, &mut active, TabId(3), 1);
        assert_eq!(tabs[active].id, TabId(1));
    }

    #[test]
    fn the_edges_of_a_tab_stand_for_the_gaps_beside_it_and_its_middle_for_none() {
        assert_eq!(slot_at(0, TabZone::Before), Some(0));
        assert_eq!(slot_at(0, TabZone::After), Some(1));
        assert_eq!(slot_at(2, TabZone::Before), Some(2));
        assert_eq!(slot_at(2, TabZone::After), Some(3));
        assert_eq!(slot_at(1, TabZone::Join), None);
    }

    #[test]
    fn the_pointer_joins_a_tabs_middle_and_picks_the_gap_at_its_edges() {
        let spans = [(TabId(1), 0.0, 100.0), (TabId(2), 104.0, 100.0)];
        assert_eq!(bar_target(&spans, 10.0), Some(BarTarget::Slot(0)));
        assert_eq!(bar_target(&spans, 50.0), Some(BarTarget::Join(TabId(1))));
        assert_eq!(bar_target(&spans, 90.0), Some(BarTarget::Slot(1)));
        assert_eq!(bar_target(&spans, 110.0), Some(BarTarget::Slot(1)));
        assert_eq!(bar_target(&spans, 150.0), Some(BarTarget::Join(TabId(2))));
        assert_eq!(bar_target(&spans, 200.0), Some(BarTarget::Slot(2)));
    }

    #[test]
    fn the_pointer_between_two_tabs_or_with_no_tabs_hits_nothing() {
        let spans = [(TabId(1), 20.0, 100.0), (TabId(2), 124.0, 100.0)];
        assert_eq!(bar_target(&spans, 122.0), None);
        assert_eq!(bar_target(&[], 5.0), None);
    }

    #[test]
    fn the_pointer_before_the_first_tab_or_after_the_last_is_the_gap_at_that_end() {
        let spans = [(TabId(1), 20.0, 100.0), (TabId(2), 124.0, 100.0)];
        // Left of the first tab, such as beside the window buttons.
        assert_eq!(bar_target(&spans, 0.0), Some(BarTarget::Slot(0)));
        assert_eq!(bar_target(&spans, 19.0), Some(BarTarget::Slot(0)));
        // Right of the last tab, such as over the + button or the empty bar.
        assert_eq!(bar_target(&spans, 224.0), Some(BarTarget::Slot(2)));
        assert_eq!(bar_target(&spans, 900.0), Some(BarTarget::Slot(2)));
        // A single tab has both ends.
        let one = [(TabId(1), 20.0, 100.0)];
        assert_eq!(bar_target(&one, 5.0), Some(BarTarget::Slot(0)));
        assert_eq!(bar_target(&one, 500.0), Some(BarTarget::Slot(1)));
    }

    #[test]
    fn only_the_gaps_on_either_side_of_a_tab_keep_it_in_place() {
        let tabs = three();
        assert!(slot_keeps_tab(&tabs, TabId(2), 1));
        assert!(slot_keeps_tab(&tabs, TabId(2), 2));
        assert!(!slot_keeps_tab(&tabs, TabId(2), 0));
        assert!(!slot_keeps_tab(&tabs, TabId(2), 3));
        assert!(!slot_keeps_tab(&tabs, TabId(9), 0));
    }

    #[test]
    fn a_tab_moves_into_every_gap_from_either_side() {
        let cases = [
            // (moved, gap, expected order)
            (1, 0, [1, 2, 3]),
            (1, 1, [1, 2, 3]),
            (1, 2, [2, 1, 3]),
            (1, 3, [2, 3, 1]),
            (3, 0, [3, 1, 2]),
            (3, 1, [1, 3, 2]),
            (3, 2, [1, 2, 3]),
            (3, 3, [1, 2, 3]),
            (2, 0, [2, 1, 3]),
            (2, 3, [1, 3, 2]),
            // Past the end means the end.
            (1, 9, [2, 3, 1]),
        ];
        for (moved, gap, expected) in cases {
            let mut tabs = three();
            let mut active = 0;
            move_tab_to_slot(&mut tabs, &mut active, TabId(moved), gap);
            assert_eq!(ids(&tabs), expected, "tab {moved} into gap {gap}");
        }
    }

    #[test]
    fn moving_an_unknown_tab_into_a_gap_changes_nothing() {
        let mut tabs = three();
        let mut active = 1;
        move_tab_to_slot(&mut tabs, &mut active, TabId(9), 0);
        assert_eq!(ids(&tabs), [1, 2, 3]);
        assert_eq!(active, 1);
    }

    #[test]
    fn the_shown_tab_stays_shown_when_a_tab_moves_into_a_gap() {
        for (moved, gap) in [(1, 3), (3, 0), (2, 0), (2, 3)] {
            let mut tabs = three();
            let mut active = 1;
            move_tab_to_slot(&mut tabs, &mut active, TabId(moved), gap);
            assert_eq!(tabs[active].id, TabId(2), "tab {moved} into gap {gap}");
        }
    }

    #[test]
    fn each_edge_puts_the_joining_tab_on_that_side_of_the_target() {
        let cases = [
            (
                DropEdge::Left,
                (0.0, 0.0, 50.0, 100.0),
                (50.0, 0.0, 50.0, 100.0),
            ),
            (
                DropEdge::Right,
                (50.0, 0.0, 50.0, 100.0),
                (0.0, 0.0, 50.0, 100.0),
            ),
            (
                DropEdge::Top,
                (0.0, 0.0, 100.0, 50.0),
                (0.0, 50.0, 100.0, 50.0),
            ),
            (
                DropEdge::Bottom,
                (0.0, 50.0, 100.0, 50.0),
                (0.0, 0.0, 100.0, 50.0),
            ),
            // A middle drop joins on the right, as a tab never swaps with a pane.
            (
                DropEdge::Center,
                (50.0, 0.0, 50.0, 100.0),
                (0.0, 0.0, 50.0, 100.0),
            ),
        ];
        for (edge, joining, target) in cases {
            let mut tabs = three();
            assert_eq!(
                merge(&mut tabs, TabId(1), TabId(2), PaneId(12), edge),
                Ok(0)
            );
            let dest = &tabs[0];
            assert_eq!(dest.id, TabId(2), "{edge:?}");
            assert_rect(
                rect_of(dest, 11),
                joining.0,
                joining.1,
                joining.2,
                joining.3,
            );
            assert_rect(rect_of(dest, 12), target.0, target.1, target.2, target.3);
        }
    }

    #[test]
    fn a_merge_removes_the_source_keeps_the_others_in_order_and_combines_the_panes() {
        let mut tabs = three();
        assert_eq!(
            merge(&mut tabs, TabId(1), TabId(3), PaneId(13), DropEdge::Right),
            Ok(1)
        );
        assert_eq!(ids(&tabs), [2, 3]);
        let dest = &tabs[1];
        assert_eq!(pane_ids(dest), [13, 11]);
        assert!(consistent(dest));
    }

    #[test]
    fn the_destination_index_is_right_whether_the_source_was_before_or_after_it() {
        let mut tabs = three();
        assert_eq!(
            merge(&mut tabs, TabId(1), TabId(3), PaneId(13), DropEdge::Left),
            Ok(1)
        );
        assert_eq!(tabs[1].id, TabId(3));
        let mut tabs = three();
        assert_eq!(
            merge(&mut tabs, TabId(3), TabId(1), PaneId(11), DropEdge::Left),
            Ok(0)
        );
        assert_eq!(tabs[0].id, TabId(1));
        assert_eq!(ids(&tabs), [1, 2]);
    }

    #[test]
    fn merging_one_tab_into_another_and_that_into_a_third_keeps_every_pane() {
        let mut tabs = three();
        assert!(merge(&mut tabs, TabId(1), TabId(2), PaneId(12), DropEdge::Left).is_ok());
        assert!(merge(&mut tabs, TabId(2), TabId(3), PaneId(13), DropEdge::Bottom).is_ok());
        assert_eq!(ids(&tabs), [3]);
        assert_eq!(pane_ids(&tabs[0]).len(), 3);
        assert!(consistent(&tabs[0]));
    }

    #[test]
    fn a_multi_pane_tab_joins_whole_with_its_layout_and_focus() {
        let mut tabs = vec![tab(1, &[11]), tab(2, &[21, 22])];
        let focused = tabs[1].tree.focused();
        assert_eq!(
            merge(&mut tabs, TabId(2), TabId(1), PaneId(11), DropEdge::Bottom),
            Ok(0)
        );
        let dest = &tabs[0];
        assert_eq!(pane_ids(dest).len(), 3);
        assert_eq!(dest.tree.focused(), focused);
        // The source's two side-by-side panes fill the bottom half, below the target.
        assert_rect(rect_of(dest, 21), 0.0, 50.0, 50.0, 50.0);
        assert_rect(rect_of(dest, 22), 50.0, 50.0, 50.0, 50.0);
        assert_rect(rect_of(dest, 11), 0.0, 0.0, 100.0, 50.0);
        assert!(consistent(dest));
    }

    #[test]
    fn a_zoomed_destination_unzooms_so_the_new_panes_show() {
        let mut tabs = three();
        assert!(tabs[1].tree.set_zoom(Some(PaneId(12))).is_ok());
        assert!(merge(&mut tabs, TabId(1), TabId(2), PaneId(12), DropEdge::Left).is_ok());
        assert!(!tabs[0].tree.is_zoomed());
    }

    #[test]
    fn a_tab_cannot_join_itself_and_nothing_changes() {
        let mut tabs = three();
        assert_eq!(
            merge(&mut tabs, TabId(2), TabId(2), PaneId(12), DropEdge::Left),
            Err(MergeError::SameTab)
        );
        assert_eq!(ids(&tabs), [1, 2, 3]);
    }

    #[test]
    fn an_unknown_source_or_destination_changes_nothing() {
        let mut tabs = three();
        assert_eq!(
            merge(&mut tabs, TabId(9), TabId(2), PaneId(12), DropEdge::Left),
            Err(MergeError::UnknownTab(TabId(9)))
        );
        assert_eq!(
            merge(&mut tabs, TabId(1), TabId(9), PaneId(12), DropEdge::Left),
            Err(MergeError::UnknownTab(TabId(9)))
        );
        assert_eq!(ids(&tabs), [1, 2, 3]);
    }

    #[test]
    fn a_missing_target_pane_changes_nothing_and_keeps_the_source_open() {
        let mut tabs = three();
        let result = merge(&mut tabs, TabId(1), TabId(2), PaneId(99), DropEdge::Left);
        assert!(matches!(result, Err(MergeError::Layout(_))), "{result:?}");
        assert_eq!(ids(&tabs), [1, 2, 3]);
        assert_eq!(pane_ids(&tabs[1]), [12]);
        assert_eq!(tabs[0].panes.len(), 1);
    }

    #[test]
    fn tabs_sharing_a_pane_id_are_refused_unchanged() {
        let mut tabs = vec![tab(1, &[11]), tab(2, &[11])];
        let result = merge(&mut tabs, TabId(1), TabId(2), PaneId(11), DropEdge::Left);
        assert!(matches!(result, Err(MergeError::Layout(_))), "{result:?}");
        assert_eq!(ids(&tabs), [1, 2]);
    }

    #[test]
    fn a_pane_moves_to_another_tab_beside_its_focused_pane() {
        let mut tabs = vec![tab(1, &[11, 12, 13]), tab(2, &[21, 22])];
        let focused = PaneId(22);
        assert_eq!(tabs[1].tree.focused(), focused);
        assert_eq!(
            move_pane(&mut tabs, PaneId(12), TabId(2), focused, DropEdge::Right),
            Ok(1)
        );
        assert_eq!(ids(&tabs), [1, 2]);
        assert_eq!(pane_ids(&tabs[0]), [11, 13]);
        assert!(!tabs[0].panes.contains_key(&PaneId(12)));
        let dest = &tabs[1];
        assert_eq!(pane_ids(dest).len(), 3);
        assert_eq!(dest.tree.focused(), PaneId(12));
        assert!(dest.panes.contains_key(&PaneId(12)));
        assert!(consistent(&tabs[0]) && consistent(dest));
    }

    #[test]
    fn a_pane_moved_to_a_tab_lands_on_the_dropped_side_of_the_focused_pane() {
        for (edge, expected) in [
            (DropEdge::Left, (0.0, 0.0, 50.0, 100.0)),
            (DropEdge::Right, (50.0, 0.0, 50.0, 100.0)),
            (DropEdge::Top, (0.0, 0.0, 100.0, 50.0)),
            (DropEdge::Bottom, (0.0, 50.0, 100.0, 50.0)),
        ] {
            let mut tabs = vec![tab(1, &[11, 12]), tab(2, &[21])];
            assert!(move_pane(&mut tabs, PaneId(12), TabId(2), PaneId(21), edge).is_ok());
            let rect = rect_of(&tabs[1], 12);
            assert_rect(rect, expected.0, expected.1, expected.2, expected.3);
        }
    }

    #[test]
    fn the_last_pane_of_a_tab_takes_its_tab_with_it() {
        let mut tabs = three();
        assert_eq!(
            move_pane(&mut tabs, PaneId(11), TabId(3), PaneId(13), DropEdge::Right),
            Ok(1)
        );
        assert_eq!(ids(&tabs), [2, 3]);
        assert_eq!(pane_ids(&tabs[1]).len(), 2);
        assert!(consistent(&tabs[1]));
    }

    #[test]
    fn moving_a_pane_to_its_own_tab_an_unknown_tab_or_an_unknown_pane_changes_nothing() {
        let mut tabs = vec![tab(1, &[11, 12]), tab(2, &[21])];
        assert_eq!(
            move_pane(&mut tabs, PaneId(11), TabId(1), PaneId(12), DropEdge::Right),
            Err(MergeError::SameTab)
        );
        assert_eq!(
            move_pane(&mut tabs, PaneId(11), TabId(9), PaneId(21), DropEdge::Right),
            Err(MergeError::UnknownTab(TabId(9)))
        );
        assert_eq!(
            move_pane(&mut tabs, PaneId(99), TabId(2), PaneId(21), DropEdge::Right),
            Err(MergeError::UnknownPane(PaneId(99)))
        );
        assert_eq!(pane_ids(&tabs[0]), [11, 12]);
        assert_eq!(pane_ids(&tabs[1]), [21]);
    }

    #[test]
    fn a_zoomed_pane_moved_out_ends_the_zoom_and_a_zoomed_destination_unzooms() {
        let mut tabs = vec![tab(1, &[11, 12]), tab(2, &[21])];
        assert!(tabs[0].tree.set_zoom(Some(PaneId(12))).is_ok());
        assert!(tabs[1].tree.set_zoom(Some(PaneId(21))).is_ok());
        assert!(move_pane(&mut tabs, PaneId(12), TabId(2), PaneId(21), DropEdge::Right).is_ok());
        assert!(!tabs[0].tree.is_zoomed());
        assert!(!tabs[1].tree.is_zoomed());
    }

    #[test]
    fn a_pane_can_be_dropped_beside_any_pane_of_another_tab_not_only_the_focused_one() {
        let mut tabs = vec![tab(1, &[11, 12]), tab(2, &[21, 22])];
        assert_eq!(
            move_pane(&mut tabs, PaneId(12), TabId(2), PaneId(21), DropEdge::Left),
            Ok(1)
        );
        assert_eq!(pane_ids(&tabs[1]), [12, 21, 22]);
        assert!(consistent(&tabs[0]) && consistent(&tabs[1]));
    }

    #[test]
    fn a_missing_target_pane_leaves_a_pane_move_unchanged() {
        let mut tabs = vec![tab(1, &[11, 12]), tab(2, &[21])];
        let result = move_pane(&mut tabs, PaneId(12), TabId(2), PaneId(99), DropEdge::Right);
        assert!(matches!(result, Err(MergeError::Layout(_))), "{result:?}");
        assert_eq!(pane_ids(&tabs[0]), [11, 12]);
        assert_eq!(pane_ids(&tabs[1]), [21]);
        assert!(consistent(&tabs[0]) && consistent(&tabs[1]));
    }

    #[test]
    fn a_detached_pane_becomes_a_new_tab_of_its_own() {
        let mut tabs = vec![tab(1, &[11, 12, 13]), tab(2, &[21])];
        assert_eq!(
            detach_pane(&mut tabs, &mut 0, PaneId(12), TabId(7), 1),
            Ok(1)
        );
        assert_eq!(ids(&tabs), [1, 7, 2]);
        assert_eq!(pane_ids(&tabs[0]), [11, 13]);
        assert_eq!(pane_ids(&tabs[1]), [12]);
        assert_eq!(tabs[1].tree.focused(), PaneId(12));
        assert!(tabs.iter().all(consistent));
        assert_rect(rect_of(&tabs[1], 12), 0.0, 0.0, 100.0, 100.0);
    }

    #[test]
    fn detaching_works_from_any_tab_and_keeps_the_others_in_order() {
        let mut tabs = vec![tab(1, &[11]), tab(2, &[21, 22])];
        assert_eq!(
            detach_pane(&mut tabs, &mut 0, PaneId(21), TabId(9), 2),
            Ok(2)
        );
        assert_eq!(ids(&tabs), [1, 2, 9]);
        assert_eq!(pane_ids(&tabs[1]), [22]);
        assert_eq!(pane_ids(&tabs[2]), [21]);
    }

    #[test]
    fn a_pane_dropped_into_a_gap_becomes_a_tab_right_there() {
        for (gap, expected) in [
            (0, vec![7, 1, 2, 3]),
            (1, vec![1, 7, 2, 3]),
            (2, vec![1, 2, 7, 3]),
            (3, vec![1, 2, 3, 7]),
            (9, vec![1, 2, 3, 7]),
        ] {
            let mut tabs = vec![tab(1, &[11, 12]), tab(2, &[21]), tab(3, &[31])];
            let mut active = 0;
            let at = detach_pane(&mut tabs, &mut active, PaneId(12), TabId(7), gap);
            assert_eq!(ids(&tabs), expected, "gap {gap}");
            let at = at.unwrap_or(usize::MAX);
            assert_eq!(tabs.get(at).map(|tab| tab.id), Some(TabId(7)), "gap {gap}");
            assert_eq!(pane_ids(&tabs[at]), [12]);
            assert!(tabs.iter().all(consistent));
        }
    }

    #[test]
    fn the_shown_tab_stays_shown_when_a_pane_becomes_a_tab_before_it() {
        let mut tabs = vec![tab(1, &[11]), tab(2, &[21, 22])];
        let mut active = 1;
        assert!(detach_pane(&mut tabs, &mut active, PaneId(22), TabId(7), 0).is_ok());
        assert_eq!(ids(&tabs), [7, 1, 2]);
        assert_eq!(tabs[active].id, TabId(2));
    }

    #[test]
    fn a_lone_pane_dropped_into_a_gap_moves_its_whole_tab_there() {
        let mut tabs = three();
        let mut active = 0;
        assert_eq!(
            detach_pane(&mut tabs, &mut active, PaneId(11), TabId(7), 3),
            Ok(2)
        );
        assert_eq!(ids(&tabs), [2, 3, 1]);
        assert_eq!(pane_ids(&tabs[2]), [11]);
        assert_eq!(tabs[active].id, TabId(1));
    }

    #[test]
    fn a_pane_in_no_tab_cannot_be_detached() {
        let mut tabs = three();
        assert_eq!(
            detach_pane(&mut tabs, &mut 0, PaneId(99), TabId(7), 0),
            Err(MergeError::UnknownPane(PaneId(99)))
        );
        assert_eq!(ids(&tabs), [1, 2, 3]);
    }

    #[test]
    fn detaching_a_zoomed_pane_ends_the_zoom_of_the_tab_it_left() {
        let mut tabs = vec![tab(1, &[11, 12])];
        assert!(tabs[0].tree.set_zoom(Some(PaneId(12))).is_ok());
        assert!(detach_pane(&mut tabs, &mut 0, PaneId(12), TabId(5), 1).is_ok());
        assert!(!tabs[0].tree.is_zoomed());
        assert!(!tabs[1].tree.is_zoomed());
    }

    #[test]
    fn a_detached_pane_is_found_in_its_new_tab() {
        let mut tabs = vec![tab(1, &[11, 12])];
        assert!(detach_pane(&mut tabs, &mut 0, PaneId(12), TabId(5), 1).is_ok());
        assert_eq!(locate(&tabs, PaneId(12)), Some(1));
        assert_eq!(locate(&tabs, PaneId(11)), Some(0));
    }

    #[test]
    fn a_terminal_is_named_for_the_harness_then_the_program_then_its_folder() {
        let home = Path::new("/Users/me");
        let repo = Path::new("/Users/me/src/xctx");
        let title = |osc, harness, cwd| terminal_title(osc, harness, cwd, Some(home));
        // The harness wins over a title the shell set before it started.
        assert_eq!(title(Some("zsh"), true, Some(repo)), "harness · xctx");
        assert_eq!(title(None, true, Some(home)), "harness · ~");
        assert_eq!(title(None, true, None), "harness");
        // Then the program's own title, trimmed; a blank one does not count.
        assert_eq!(
            title(Some("  vim main.rs "), false, Some(repo)),
            "vim main.rs"
        );
        assert_eq!(title(Some("   "), false, Some(repo)), "xctx");
        // Then the folder: its name, `~` only for home itself.
        assert_eq!(title(None, false, Some(repo)), "xctx");
        assert_eq!(title(None, false, Some(home)), "~");
        assert_eq!(title(None, false, Some(Path::new("/"))), "/");
        assert_eq!(title(None, false, None), "shell");
        // With no home known, a folder is never `~`.
        assert_eq!(terminal_title(None, false, Some(home), None), "me");
    }

    #[test]
    fn a_full_screen_program_names_its_tab_unless_the_harness_runs() {
        let home = Path::new("/Users/me");
        let repo = Path::new("/Users/me/src/xctx");
        let title =
            |osc, program, harness| program_title(osc, program, harness, Some(repo), Some(home));
        // The shell's stale title gives way to the program.
        assert_eq!(
            title(Some("~/src/xctx"), Some("htop"), false),
            "htop · xctx"
        );
        // A title the program set itself, naming it, is kept.
        assert_eq!(
            title(Some("main.rs (~/src/xctx) - NVIM"), Some("nvim"), false),
            "main.rs (~/src/xctx) - NVIM"
        );
        // At the shell, or under the harness, the usual rules apply.
        assert_eq!(title(Some("zsh"), None, false), "zsh");
        assert_eq!(title(None, Some("node"), true), "harness · xctx");
        assert_eq!(program_title(None, Some("k9s"), false, None, None), "k9s");
    }

    #[test]
    fn errors_read_as_sentences() {
        assert_eq!(
            MergeError::UnknownTab(TabId(4)).to_string(),
            "tab 4 is not open"
        );
        assert_eq!(
            MergeError::UnknownPane(PaneId(7)).to_string(),
            "pane 7 is not in any tab"
        );
        assert_eq!(MergeError::SameTab.to_string(), "it is already in that tab");
    }
}
