use std::collections::HashSet;

use crate::error::LayoutError;
use crate::geometry::{DividerRect, DropPreview, LayoutResult, PaneRect, Rect};

/// The smallest share a split can give its first side; ratios below it are raised to it.
pub const MIN_SPLIT_RATIO: f32 = 0.1;
/// The largest share a split can give its first side; ratios above it are lowered to it.
pub const MAX_SPLIT_RATIO: f32 = 0.9;

/// Identifies a pane. The app allocates these and keeps each pane's content keyed by its id; a tree never holds
/// the same id twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PaneId(pub u64);

/// Identifies a split (and so its divider) within one tree. The tree allocates these; use them with
/// [`PaneTree::set_split_ratio`] when a divider is dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SplitId(pub u64);

/// How a split places its two sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SplitAxis {
    /// Side by side: the first side on the left, the second on the right, a vertical divider between them.
    Horizontal,
    /// Stacked: the first side on top, the second below, a horizontal divider between them.
    Vertical,
}

/// A direction to move focus in, by where panes sit on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FocusDirection {
    /// Towards smaller x.
    Left,
    /// Towards larger x.
    Right,
    /// Towards smaller y.
    Up,
    /// Towards larger y.
    Down,
}

/// Where a pane dragged over another pane lands: beside it on one side (the target is split there), or in its
/// place (the two panes swap).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DropEdge {
    /// To the left of the target, which keeps the right side.
    Left,
    /// To the right of the target.
    Right,
    /// Above the target, which keeps the bottom.
    Top,
    /// Below the target.
    Bottom,
    /// In the target's place; the target takes the dragged pane's old place.
    Center,
}

impl DropEdge {
    /// The share of a pane's width (and height) from each side that counts as that side's drop zone; the rest,
    /// the middle, is [`DropEdge::Center`].
    pub const EDGE_SHARE: f32 = 0.25;

    /// The drop edge for the point (`x`, `y`) over `rect`: [`DropEdge::Center`] in the middle, else the side
    /// the point is nearest to (relative to the rectangle's size, so a wide pane's left and right zones are as
    /// easy to hit as its top and bottom). A point outside `rect` gives the nearest side too; an empty `rect` or
    /// a non-finite coordinate gives [`DropEdge::Center`].
    pub fn at(rect: Rect, x: f32, y: f32) -> Self {
        if !(x.is_finite() && y.is_finite()) || rect.width <= 0.0 || rect.height <= 0.0 {
            return Self::Center;
        }
        let u = (x - rect.x) / rect.width;
        let v = (y - rect.y) / rect.height;
        let inner = Self::EDGE_SHARE..=(1.0 - Self::EDGE_SHARE);
        if inner.contains(&u) && inner.contains(&v) {
            return Self::Center;
        }
        let sides = [
            (u, Self::Left),
            (1.0 - u, Self::Right),
            (v, Self::Top),
            (1.0 - v, Self::Bottom),
        ];
        sides
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(Self::Center, |(_, edge)| edge)
    }

    /// The part of `rect` a pane dropped at this edge would take: its left, right, top or bottom half, or all
    /// of it for [`DropEdge::Center`]. For drawing the drop preview.
    pub fn preview(self, rect: Rect) -> Rect {
        let (half_w, half_h) = (rect.width / 2.0, rect.height / 2.0);
        match self {
            Self::Left => Rect::new(rect.x, rect.y, half_w, rect.height),
            Self::Right => Rect::new(rect.x + half_w, rect.y, half_w, rect.height),
            Self::Top => Rect::new(rect.x, rect.y, rect.width, half_h),
            Self::Bottom => Rect::new(rect.x, rect.y + half_h, rect.width, half_h),
            Self::Center => rect,
        }
    }

    /// What the drop preview over a pane says a drop at this edge does, such as `Split left` or `Swap`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "Split left",
            Self::Right => "Split right",
            Self::Top => "Split above",
            Self::Bottom => "Split below",
            Self::Center => "Swap",
        }
    }
}

/// The id [`PaneTree::drop_preview`] gives what a drop brings that is not a pane of the tree (a tab, or a pane of
/// another tab), so the space it opens can be found in the previewed layout. Never a real pane's id.
const INCOMING: PaneId = PaneId(u64::MAX);

/// A node of the binary split tree: a pane, or a split of two subtrees.
#[derive(Debug, Clone, PartialEq)]
pub enum PaneNode {
    /// A single pane.
    Leaf {
        /// The pane shown here.
        pane: PaneId,
    },
    /// Two subtrees sharing a rectangle.
    Split {
        /// This split's id, unique in the tree.
        id: SplitId,
        /// How the two sides are placed.
        axis: SplitAxis,
        /// The first side's share of the space left after the divider, between [`MIN_SPLIT_RATIO`] and
        /// [`MAX_SPLIT_RATIO`].
        ratio: f32,
        /// The left (horizontal) or top (vertical) side.
        first: Box<PaneNode>,
        /// The right (horizontal) or bottom (vertical) side.
        second: Box<PaneNode>,
    },
}

impl PaneNode {
    fn collect_panes(&self, out: &mut Vec<PaneId>) {
        match self {
            Self::Leaf { pane } => out.push(*pane),
            Self::Split { first, second, .. } => {
                first.collect_panes(out);
                second.collect_panes(out);
            }
        }
    }

    fn collect_splits(&self, out: &mut Vec<(SplitId, f32)>) {
        if let Self::Split {
            id,
            ratio,
            first,
            second,
            ..
        } = self
        {
            out.push((*id, *ratio));
            first.collect_splits(out);
            second.collect_splits(out);
        }
    }

    fn contains(&self, target: PaneId) -> bool {
        match self {
            Self::Leaf { pane } => *pane == target,
            Self::Split { first, second, .. } => first.contains(target) || second.contains(target),
        }
    }

    fn first_pane(&self) -> PaneId {
        match self {
            Self::Leaf { pane } => *pane,
            Self::Split { first, .. } => first.first_pane(),
        }
    }

    fn last_pane(&self) -> PaneId {
        match self {
            Self::Leaf { pane } => *pane,
            Self::Split { second, .. } => second.last_pane(),
        }
    }

    /// Exchange the leaves `a` and `b` wherever they are.
    fn swap_leaves(&mut self, a: PaneId, b: PaneId) {
        match self {
            Self::Leaf { pane } if *pane == a => *pane = b,
            Self::Leaf { pane } if *pane == b => *pane = a,
            Self::Leaf { .. } => {}
            Self::Split { first, second, .. } => {
                first.swap_leaves(a, b);
                second.swap_leaves(a, b);
            }
        }
    }

    /// A copy whose splits take ids counting up from `next` (the first one is `next + 1`).
    fn renumbered(&self, next: &mut u64) -> PaneNode {
        match self {
            Self::Leaf { pane } => Self::Leaf { pane: *pane },
            Self::Split {
                axis,
                ratio,
                first,
                second,
                ..
            } => {
                *next = next.saturating_add(1);
                let id = SplitId(*next);
                Self::Split {
                    id,
                    axis: *axis,
                    ratio: *ratio,
                    first: Box::new(first.renumbered(next)),
                    second: Box::new(second.renumbered(next)),
                }
            }
        }
    }

    fn leaf_mut(&mut self, target: PaneId) -> Option<&mut PaneNode> {
        match self {
            Self::Leaf { pane } if *pane == target => Some(self),
            Self::Leaf { .. } => None,
            Self::Split { first, second, .. } => match first.leaf_mut(target) {
                Some(leaf) => Some(leaf),
                None => second.leaf_mut(target),
            },
        }
    }

    fn ratio_mut(&mut self, split: SplitId) -> Option<&mut f32> {
        match self {
            Self::Leaf { .. } => None,
            Self::Split {
                id,
                ratio,
                first,
                second,
                ..
            } => {
                if *id == split {
                    Some(ratio)
                } else {
                    match first.ratio_mut(split) {
                        Some(r) => Some(r),
                        None => second.ratio_mut(split),
                    }
                }
            }
        }
    }

    /// The deepest split along `axis` that contains `target`, and whether `target` is on its first side.
    fn nearest_split(&self, target: PaneId, axis: SplitAxis) -> Option<(SplitId, bool)> {
        let Self::Split {
            id,
            axis: split_axis,
            first,
            second,
            ..
        } = self
        else {
            return None;
        };
        let in_first = if first.contains(target) {
            true
        } else if second.contains(target) {
            false
        } else {
            return None;
        };
        let side = if in_first { first } else { second };
        side.nearest_split(target, axis)
            .or_else(|| (*split_axis == axis).then_some((*id, in_first)))
    }

    /// This node without the leaf `target`, and the pane next to it that took its place. `None` when this node
    /// is that leaf.
    fn without(self, target: PaneId) -> Option<(PaneNode, Option<PaneId>)> {
        match self {
            Self::Leaf { pane } if pane == target => None,
            Self::Leaf { .. } => Some((self, None)),
            Self::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                if first.contains(target) {
                    match first.without(target) {
                        None => {
                            let heir = second.first_pane();
                            Some((*second, Some(heir)))
                        }
                        Some((rest, heir)) => Some((
                            Self::Split {
                                id,
                                axis,
                                ratio,
                                first: Box::new(rest),
                                second,
                            },
                            heir,
                        )),
                    }
                } else {
                    match second.without(target) {
                        None => {
                            let heir = first.last_pane();
                            Some((*first, Some(heir)))
                        }
                        Some((rest, heir)) => Some((
                            Self::Split {
                                id,
                                axis,
                                ratio,
                                first,
                                second: Box::new(rest),
                            },
                            heir,
                        )),
                    }
                }
            }
        }
    }

    fn layout(&self, rect: Rect, divider: f32, focused: PaneId, out: &mut LayoutResult) {
        match self {
            Self::Leaf { pane } => out.panes.push(PaneRect {
                id: *pane,
                rect,
                focused: *pane == focused,
            }),
            Self::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                let (first_rect, divider_rect, second_rect) = match axis {
                    SplitAxis::Horizontal => {
                        let gap = divider.min(rect.width);
                        let avail = rect.width - gap;
                        let first_width = avail * ratio;
                        (
                            Rect::new(rect.x, rect.y, first_width, rect.height),
                            Rect::new(rect.x + first_width, rect.y, gap, rect.height),
                            Rect::new(
                                rect.x + first_width + gap,
                                rect.y,
                                avail - first_width,
                                rect.height,
                            ),
                        )
                    }
                    SplitAxis::Vertical => {
                        let gap = divider.min(rect.height);
                        let avail = rect.height - gap;
                        let first_height = avail * ratio;
                        (
                            Rect::new(rect.x, rect.y, rect.width, first_height),
                            Rect::new(rect.x, rect.y + first_height, rect.width, gap),
                            Rect::new(
                                rect.x,
                                rect.y + first_height + gap,
                                rect.width,
                                avail - first_height,
                            ),
                        )
                    }
                };
                out.dividers.push(DividerRect {
                    split_id: *id,
                    axis: *axis,
                    rect: divider_rect,
                    ratio: *ratio,
                    split_rect: rect,
                });
                first.layout(first_rect, divider, focused, out);
                second.layout(second_rect, divider, focused, out);
            }
        }
    }
}

/// A space's panes: a binary split tree with one focused pane and, optionally, one zoomed pane.
///
/// A tree always has at least one pane, the focused pane is always in it, and a zoomed pane is always the
/// focused one. Moving focus to another pane or splitting a pane ends the zoom. Every failing operation returns a
/// [`LayoutError`] and leaves the tree unchanged.
#[derive(Debug, Clone, PartialEq)]
pub struct PaneTree {
    root: PaneNode,
    focused: PaneId,
    zoomed: Option<PaneId>,
}

/// `ratio` clamped to the allowed range, or an error when it is not a number.
fn checked_ratio(ratio: f32) -> Result<f32, LayoutError> {
    if ratio.is_finite() {
        Ok(ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO))
    } else {
        Err(LayoutError::InvalidRatio(ratio))
    }
}

/// Length of the overlap of `[a0, a1]` and `[b0, b1]`; zero or negative when they do not overlap.
fn overlap(a0: f32, a1: f32, b0: f32, b1: f32) -> f32 {
    a1.min(b1) - a0.max(b0)
}

impl PaneTree {
    /// A tree of one pane, focused and not zoomed.
    pub fn new(root_pane: PaneId) -> Self {
        Self {
            root: PaneNode::Leaf { pane: root_pane },
            focused: root_pane,
            zoomed: None,
        }
    }

    /// The root of the split tree, for walking its structure.
    pub fn root(&self) -> &PaneNode {
        &self.root
    }

    /// Every pane, in leaf order: left to right and top to bottom, as [`PaneTree::focus_next`] visits them.
    pub fn panes(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        self.root.collect_panes(&mut out);
        out
    }

    /// The focused pane.
    pub fn focused(&self) -> PaneId {
        self.focused
    }

    /// The zoomed pane, if one is zoomed.
    pub fn zoomed(&self) -> Option<PaneId> {
        self.zoomed
    }

    /// Whether a pane is zoomed to fill the space.
    pub fn is_zoomed(&self) -> bool {
        self.zoomed.is_some()
    }

    /// Whether `pane` is in the tree.
    pub fn contains(&self, pane: PaneId) -> bool {
        self.root.contains(pane)
    }

    /// Split `target` in two along `axis`: `target` keeps the first side (left or top) with `ratio` of the
    /// space, and `new_pane` takes the second side and the focus. Ends any zoom. `ratio` is clamped to
    /// [`MIN_SPLIT_RATIO`]..=[`MAX_SPLIT_RATIO`]. Returns the new split's id.
    pub fn split(
        &mut self,
        target: PaneId,
        axis: SplitAxis,
        new_pane: PaneId,
        ratio: f32,
    ) -> Result<SplitId, LayoutError> {
        let ratio = checked_ratio(ratio)?;
        if self.contains(new_pane) {
            return Err(LayoutError::DuplicatePane(new_pane));
        }
        let id = self.fresh_split_id();
        let slot = self
            .root
            .leaf_mut(target)
            .ok_or(LayoutError::UnknownPane(target))?;
        *slot = PaneNode::Split {
            id,
            axis,
            ratio,
            first: Box::new(PaneNode::Leaf { pane: target }),
            second: Box::new(PaneNode::Leaf { pane: new_pane }),
        };
        self.focused = new_pane;
        self.zoomed = None;
        Ok(id)
    }

    /// Remove `target`; its sibling takes its space. If `target` was focused, focus moves to the pane that was
    /// next to it (the sibling's nearest pane), and if it was zoomed the zoom ends. Returns the focused pane
    /// afterwards. Fails with [`LayoutError::LastPane`] when `target` is the only pane.
    pub fn close(&mut self, target: PaneId) -> Result<PaneId, LayoutError> {
        if !self.contains(target) {
            return Err(LayoutError::UnknownPane(target));
        }
        let root = std::mem::replace(&mut self.root, PaneNode::Leaf { pane: target });
        let Some((root, heir)) = root.without(target) else {
            // The root was the leaf `target` itself, which the placeholder already restores.
            return Err(LayoutError::LastPane(target));
        };
        self.root = root;
        if self.focused == target {
            self.focused = heir.unwrap_or_else(|| self.root.first_pane());
        }
        if self.zoomed == Some(target) {
            self.zoomed = None;
        }
        Ok(self.focused)
    }

    /// Focus `pane`. Ends the zoom if another pane was zoomed.
    pub fn focus(&mut self, pane: PaneId) -> Result<(), LayoutError> {
        if !self.contains(pane) {
            return Err(LayoutError::UnknownPane(pane));
        }
        if self.zoomed.is_some_and(|z| z != pane) {
            self.zoomed = None;
        }
        self.focused = pane;
        Ok(())
    }

    /// Focus the pane next to the focused one in `direction`, by their rectangles in the unzoomed layout. Among
    /// several neighbours on that side it picks the nearest, then the one sharing the longest edge, then the
    /// first in leaf order. Returns the newly focused pane, or `None` (and changes nothing) when there is no
    /// pane that way. Moving ends any zoom.
    pub fn move_focus(&mut self, direction: FocusDirection) -> Option<PaneId> {
        let next = self.neighbor(self.focused, direction)?;
        self.zoomed = None;
        self.focused = next;
        Some(next)
    }

    /// Focus the next pane in leaf order, wrapping around. Ends the zoom if focus moves. Returns the focused pane.
    pub fn focus_next(&mut self) -> PaneId {
        self.cycle_focus(true)
    }

    /// Focus the previous pane in leaf order, wrapping around. Ends the zoom if focus moves. Returns the focused
    /// pane.
    pub fn focus_prev(&mut self) -> PaneId {
        self.cycle_focus(false)
    }

    /// Grow `pane` by `delta` (a fraction of the split, negative to shrink) along `axis`, by moving the divider
    /// of the nearest split along that axis that contains it. The ratio is clamped to
    /// [`MIN_SPLIT_RATIO`]..=[`MAX_SPLIT_RATIO`]. Returns the split that moved.
    pub fn resize(
        &mut self,
        pane: PaneId,
        axis: SplitAxis,
        delta: f32,
    ) -> Result<SplitId, LayoutError> {
        if !delta.is_finite() {
            return Err(LayoutError::InvalidDelta(delta));
        }
        if !self.contains(pane) {
            return Err(LayoutError::UnknownPane(pane));
        }
        let (split, in_first) = self
            .root
            .nearest_split(pane, axis)
            .ok_or(LayoutError::NoSplitOnAxis { pane, axis })?;
        let ratio = self
            .root
            .ratio_mut(split)
            .ok_or(LayoutError::UnknownSplit(split))?;
        let signed = if in_first { delta } else { -delta };
        *ratio = (*ratio + signed).clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
        Ok(split)
    }

    /// Set the first side's share of `split_id`, clamped to [`MIN_SPLIT_RATIO`]..=[`MAX_SPLIT_RATIO`]. This is
    /// what dragging a [`DividerRect`] does.
    pub fn set_split_ratio(&mut self, split_id: SplitId, ratio: f32) -> Result<(), LayoutError> {
        let ratio = checked_ratio(ratio)?;
        let slot = self
            .root
            .ratio_mut(split_id)
            .ok_or(LayoutError::UnknownSplit(split_id))?;
        *slot = ratio;
        Ok(())
    }

    /// Zoom the focused pane, or end the zoom if one is zoomed. Returns whether a pane is zoomed afterwards.
    pub fn toggle_zoom(&mut self) -> bool {
        self.zoomed = match self.zoomed {
            Some(_) => None,
            None => Some(self.focused),
        };
        self.zoomed.is_some()
    }

    /// Zoom `pane` (which also focuses it), or end the zoom with `None`.
    pub fn set_zoom(&mut self, pane: Option<PaneId>) -> Result<(), LayoutError> {
        if let Some(p) = pane {
            if !self.contains(p) {
                return Err(LayoutError::UnknownPane(p));
            }
            self.focused = p;
        }
        self.zoomed = pane;
        Ok(())
    }

    /// Move `pane` to `edge` of `target`, as dropping a dragged pane header does: for a side, `pane` leaves its
    /// place (its sibling takes the space) and `target` is split in half with `pane` on that side; for
    /// [`DropEdge::Center`] the two panes swap places. `pane` is focused afterwards and any zoom ends. Dropping a
    /// pane on itself changes nothing.
    pub fn drop_pane(
        &mut self,
        pane: PaneId,
        target: PaneId,
        edge: DropEdge,
    ) -> Result<(), LayoutError> {
        for id in [pane, target] {
            if !self.contains(id) {
                return Err(LayoutError::UnknownPane(id));
            }
        }
        if pane == target {
            return Ok(());
        }
        let (axis, pane_first) = match edge {
            DropEdge::Center => {
                self.root.swap_leaves(pane, target);
                self.focused = pane;
                self.zoomed = None;
                return Ok(());
            }
            DropEdge::Left => (SplitAxis::Horizontal, true),
            DropEdge::Right => (SplitAxis::Horizontal, false),
            DropEdge::Top => (SplitAxis::Vertical, true),
            DropEdge::Bottom => (SplitAxis::Vertical, false),
        };
        // Both panes are in the tree and differ, so the root is a split, and what is left without `pane` still
        // holds `target`; the original is kept only to leave the tree unchanged if that ever did not hold.
        let original = self.root.clone();
        let Some((rest, _)) =
            std::mem::replace(&mut self.root, PaneNode::Leaf { pane }).without(pane)
        else {
            self.root = original;
            return Err(LayoutError::LastPane(pane));
        };
        self.root = rest;
        let id = self.fresh_split_id();
        let Some(slot) = self.root.leaf_mut(target) else {
            self.root = original;
            return Err(LayoutError::UnknownPane(target));
        };
        let (first, second) = if pane_first {
            (pane, target)
        } else {
            (target, pane)
        };
        *slot = PaneNode::Split {
            id,
            axis,
            ratio: 0.5,
            first: Box::new(PaneNode::Leaf { pane: first }),
            second: Box::new(PaneNode::Leaf { pane: second }),
        };
        self.focused = pane;
        self.zoomed = None;
        Ok(())
    }

    /// Put all of `other` beside `target`, as dropping a whole tab on a pane does: `target` is split in half and
    /// `other` takes the `edge` side (a [`DropEdge::Center`] drop takes the right side). `other`'s own dividers
    /// keep their ratios and are given ids unused here. `other`'s focused pane takes the focus and any zoom ends.
    /// Fails, leaving the tree unchanged, when `target` is not here or `other` shares a pane with it.
    pub fn graft(
        &mut self,
        target: PaneId,
        edge: DropEdge,
        other: &PaneTree,
    ) -> Result<(), LayoutError> {
        if !self.contains(target) {
            return Err(LayoutError::UnknownPane(target));
        }
        if let Some(shared) = other.panes().into_iter().find(|pane| self.contains(*pane)) {
            return Err(LayoutError::DuplicatePane(shared));
        }
        let (axis, other_first) = match edge {
            DropEdge::Left => (SplitAxis::Horizontal, true),
            DropEdge::Right | DropEdge::Center => (SplitAxis::Horizontal, false),
            DropEdge::Top => (SplitAxis::Vertical, true),
            DropEdge::Bottom => (SplitAxis::Vertical, false),
        };
        let join = self.fresh_split_id();
        let mut next = join.0;
        let grafted = other.root.renumbered(&mut next);
        let Some(slot) = self.root.leaf_mut(target) else {
            return Err(LayoutError::UnknownPane(target));
        };
        let target_leaf = PaneNode::Leaf { pane: target };
        let (first, second) = if other_first {
            (grafted, target_leaf)
        } else {
            (target_leaf, grafted)
        };
        *slot = PaneNode::Split {
            id: join,
            axis,
            ratio: 0.5,
            first: Box::new(first),
            second: Box::new(second),
        };
        self.focused = other.focused;
        self.zoomed = None;
        Ok(())
    }

    /// The edge a drop at `edge` of one of this tree's panes really takes. `dragged_pane` is the pane being
    /// dropped, or `None` for something that is not a pane (such as a tab). Only a pane already in this tree can
    /// swap places with another ([`DropEdge::Center`]); anything else joins beside the target, so its middle
    /// counts as [`DropEdge::Right`], as [`PaneTree::graft`] places it.
    pub fn effective_drop_edge(&self, dragged_pane: Option<PaneId>, edge: DropEdge) -> DropEdge {
        let swaps = dragged_pane.is_some_and(|pane| self.contains(pane));
        if edge == DropEdge::Center && !swaps {
            DropEdge::Right
        } else {
            edge
        }
    }

    /// The layout inside `bounds` this tree would have if `dragged_pane` (or, for `None`, something new such as a
    /// tab) were dropped at `edge` of `target`, and where it would land. A pane of this tree moves as
    /// [`PaneTree::drop_pane`] moves it; anything else opens a space as [`PaneTree::graft`] does. `None` when the
    /// drop would fail (`target` is not here, or the pane is dropped on itself). The tree is not changed.
    pub fn drop_preview(
        &self,
        dragged_pane: Option<PaneId>,
        target: PaneId,
        edge: DropEdge,
        bounds: Rect,
        divider_thickness: f32,
    ) -> Option<DropPreview> {
        let mut preview = self.clone();
        let incoming = match dragged_pane {
            Some(pane) if self.contains(pane) => {
                if pane == target {
                    return None;
                }
                preview.drop_pane(pane, target, edge).ok()?;
                pane
            }
            _ => {
                preview.graft(target, edge, &PaneTree::new(INCOMING)).ok()?;
                INCOMING
            }
        };
        let layout = preview.layout(bounds, divider_thickness);
        let landing = layout.pane(incoming)?;
        Some(DropPreview { layout, landing })
    }

    /// The rectangles of the visible panes and dividers inside `bounds`. Each split puts a divider
    /// `divider_thickness` wide (negative or non-finite counts as zero) between its sides and shares the rest by
    /// its ratio. When a pane is zoomed it alone fills `bounds` and there are no dividers.
    pub fn layout(&self, bounds: Rect, divider_thickness: f32) -> LayoutResult {
        match self.zoomed {
            Some(pane) => LayoutResult {
                panes: vec![PaneRect {
                    id: pane,
                    rect: Self::sanitized(bounds),
                    focused: pane == self.focused,
                }],
                dividers: Vec::new(),
            },
            None => self.unzoomed_layout(bounds, divider_thickness),
        }
    }

    fn sanitized(bounds: Rect) -> Rect {
        Rect::new(
            bounds.x,
            bounds.y,
            bounds.width.max(0.0),
            bounds.height.max(0.0),
        )
    }

    fn unzoomed_layout(&self, bounds: Rect, divider_thickness: f32) -> LayoutResult {
        let divider = if divider_thickness.is_finite() {
            divider_thickness.max(0.0)
        } else {
            0.0
        };
        let mut out = LayoutResult::default();
        self.root
            .layout(Self::sanitized(bounds), divider, self.focused, &mut out);
        out
    }

    fn neighbor(&self, from: PaneId, direction: FocusDirection) -> Option<PaneId> {
        const EPSILON: f32 = 1e-4;
        let layout = self.unzoomed_layout(Rect::new(0.0, 0.0, 1.0, 1.0), 0.0);
        let origin = layout.pane(from)?;
        let mut best: Option<(f32, f32, PaneId)> = None;
        for candidate in layout.panes.iter().filter(|p| p.id != from) {
            let r = candidate.rect;
            let (distance, shared) = match direction {
                FocusDirection::Left => (
                    origin.x - r.right(),
                    overlap(origin.y, origin.bottom(), r.y, r.bottom()),
                ),
                FocusDirection::Right => (
                    r.x - origin.right(),
                    overlap(origin.y, origin.bottom(), r.y, r.bottom()),
                ),
                FocusDirection::Up => (
                    origin.y - r.bottom(),
                    overlap(origin.x, origin.right(), r.x, r.right()),
                ),
                FocusDirection::Down => (
                    r.y - origin.bottom(),
                    overlap(origin.x, origin.right(), r.x, r.right()),
                ),
            };
            if distance < -EPSILON || shared <= EPSILON {
                continue;
            }
            let better = match best {
                None => true,
                Some((best_distance, best_shared, _)) => {
                    distance < best_distance - EPSILON
                        || ((distance - best_distance).abs() <= EPSILON
                            && shared > best_shared + EPSILON)
                }
            };
            if better {
                best = Some((distance, shared, candidate.id));
            }
        }
        best.map(|(_, _, id)| id)
    }

    fn cycle_focus(&mut self, forward: bool) -> PaneId {
        let panes = self.panes();
        let count = panes.len();
        if count < 2 {
            return self.focused;
        }
        let index = panes.iter().position(|p| *p == self.focused).unwrap_or(0);
        let next_index = if forward {
            (index + 1) % count
        } else {
            (index + count - 1) % count
        };
        if let Some(next) = panes.get(next_index).copied()
            && next != self.focused
        {
            self.zoomed = None;
            self.focused = next;
        }
        self.focused
    }

    /// A split id not used in the tree.
    fn fresh_split_id(&self) -> SplitId {
        let mut splits = Vec::new();
        self.root.collect_splits(&mut splits);
        let used: HashSet<SplitId> = splits.iter().map(|(id, _)| *id).collect();
        let max = used.iter().map(|id| id.0).max();
        match max.map_or(Some(0), |m| m.checked_add(1)) {
            Some(next) => SplitId(next),
            None => SplitId(
                (0..=u64::MAX)
                    .find(|n| !used.contains(&SplitId(*n)))
                    .unwrap_or(0),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P1: PaneId = PaneId(1);
    const P2: PaneId = PaneId(2);
    const P3: PaneId = PaneId(3);
    const P4: PaneId = PaneId(4);

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    fn assert_rect(actual: Rect, x: f32, y: f32, width: f32, height: f32) {
        assert!(
            approx(actual.x, x)
                && approx(actual.y, y)
                && approx(actual.width, width)
                && approx(actual.height, height),
            "{actual:?} != ({x}, {y}, {width}, {height})"
        );
    }

    fn split_ratio(tree: &PaneTree, split: SplitId) -> f32 {
        let mut splits = Vec::new();
        tree.root().collect_splits(&mut splits);
        splits
            .into_iter()
            .find(|(id, _)| *id == split)
            .map(|(_, r)| r)
            .unwrap_or(f32::NAN)
    }

    /// 1 | 2, then 1 / 3 and 2 / 4: a 2x2 grid with 1 top-left, 2 top-right, 3 bottom-left, 4 bottom-right.
    fn grid() -> PaneTree {
        let mut tree = PaneTree::new(P1);
        tree.split(P1, SplitAxis::Horizontal, P2, 0.5).unwrap();
        tree.split(P1, SplitAxis::Vertical, P3, 0.5).unwrap();
        tree.split(P2, SplitAxis::Vertical, P4, 0.5).unwrap();
        tree
    }

    /// 1 | (2 / 3).
    fn one_beside_two() -> (PaneTree, SplitId, SplitId) {
        let mut tree = PaneTree::new(P1);
        let outer = tree.split(P1, SplitAxis::Horizontal, P2, 0.5).unwrap();
        let inner = tree.split(P2, SplitAxis::Vertical, P3, 0.5).unwrap();
        (tree, outer, inner)
    }

    #[test]
    fn new_tree_has_one_focused_pane() {
        let tree = PaneTree::new(P1);
        assert_eq!(tree.panes(), vec![P1]);
        assert_eq!(tree.focused(), P1);
        assert!(tree.contains(P1));
        assert!(!tree.contains(P2));
        assert!(!tree.is_zoomed());
    }

    #[test]
    fn split_puts_new_pane_second_and_focuses_it() {
        let mut tree = PaneTree::new(P1);
        let split = tree.split(P1, SplitAxis::Horizontal, P2, 0.3).unwrap();
        assert_eq!(tree.panes(), vec![P1, P2]);
        assert_eq!(tree.focused(), P2);
        assert_eq!(
            tree.root(),
            &PaneNode::Split {
                id: split,
                axis: SplitAxis::Horizontal,
                ratio: 0.3,
                first: Box::new(PaneNode::Leaf { pane: P1 }),
                second: Box::new(PaneNode::Leaf { pane: P2 }),
            }
        );
        let other = tree.split(P1, SplitAxis::Vertical, P3, 0.5).unwrap();
        assert_ne!(split, other);
        assert_eq!(tree.panes(), vec![P1, P3, P2]);
    }

    #[test]
    fn split_clamps_ratio_and_rejects_bad_input() {
        let mut tree = PaneTree::new(P1);
        let split = tree.split(P1, SplitAxis::Horizontal, P2, 0.0).unwrap();
        assert_eq!(split_ratio(&tree, split), MIN_SPLIT_RATIO);
        let before = tree.clone();
        assert_eq!(
            tree.split(P4, SplitAxis::Horizontal, P3, 0.5),
            Err(LayoutError::UnknownPane(P4))
        );
        assert_eq!(
            tree.split(P1, SplitAxis::Horizontal, P2, 0.5),
            Err(LayoutError::DuplicatePane(P2))
        );
        assert!(matches!(
            tree.split(P1, SplitAxis::Horizontal, P3, f32::NAN),
            Err(LayoutError::InvalidRatio(_))
        ));
        assert_eq!(tree, before);
    }

    #[test]
    fn close_last_pane_is_refused() {
        let mut tree = PaneTree::new(P1);
        assert_eq!(tree.close(P1), Err(LayoutError::LastPane(P1)));
        assert_eq!(tree, PaneTree::new(P1));
        assert_eq!(tree.close(P2), Err(LayoutError::UnknownPane(P2)));
    }

    #[test]
    fn close_child_of_root_collapses_to_sibling() {
        let mut tree = PaneTree::new(P1);
        tree.split(P1, SplitAxis::Horizontal, P2, 0.5).unwrap();
        assert_eq!(tree.close(P2), Ok(P1));
        assert_eq!(tree, PaneTree::new(P1));
    }

    #[test]
    fn close_in_nested_split_keeps_outer_split() {
        let (mut tree, outer, _) = one_beside_two();
        tree.set_split_ratio(outer, 0.3).unwrap();
        tree.focus(P1).unwrap();
        assert_eq!(tree.close(P2), Ok(P1));
        assert_eq!(
            tree.root(),
            &PaneNode::Split {
                id: outer,
                axis: SplitAxis::Horizontal,
                ratio: 0.3,
                first: Box::new(PaneNode::Leaf { pane: P1 }),
                second: Box::new(PaneNode::Leaf { pane: P3 }),
            }
        );
    }

    #[test]
    fn closing_focused_pane_focuses_its_neighbour() {
        // Closing the second side focuses the last pane of the first side.
        let (mut tree, _, _) = one_beside_two();
        assert_eq!(tree.focused(), P3);
        assert_eq!(tree.close(P3), Ok(P2));
        // Closing the first side focuses the first pane of the second side.
        let (mut tree, _, _) = one_beside_two();
        tree.focus(P1).unwrap();
        assert_eq!(tree.close(P1), Ok(P2));
        assert_eq!(tree.panes(), vec![P2, P3]);
    }

    #[test]
    fn close_of_zoomed_pane_ends_zoom_but_other_close_keeps_it() {
        let (mut tree, _, _) = one_beside_two();
        tree.set_zoom(Some(P3)).unwrap();
        tree.close(P1).unwrap();
        assert_eq!(tree.zoomed(), Some(P3));
        tree.close(P3).unwrap();
        assert_eq!(tree.zoomed(), None);
        assert_eq!(tree.focused(), P2);
    }

    #[test]
    fn move_focus_in_all_four_directions() {
        let mut tree = grid();
        tree.focus(P1).unwrap();
        assert_eq!(tree.move_focus(FocusDirection::Left), None);
        assert_eq!(tree.move_focus(FocusDirection::Up), None);
        assert_eq!(tree.focused(), P1);
        assert_eq!(tree.move_focus(FocusDirection::Right), Some(P2));
        assert_eq!(tree.move_focus(FocusDirection::Down), Some(P4));
        assert_eq!(tree.move_focus(FocusDirection::Left), Some(P3));
        assert_eq!(tree.move_focus(FocusDirection::Up), Some(P1));
        assert_eq!(tree.move_focus(FocusDirection::Down), Some(P3));
        assert_eq!(tree.move_focus(FocusDirection::Down), None);
        assert_eq!(tree.move_focus(FocusDirection::Right), Some(P4));
        assert_eq!(tree.move_focus(FocusDirection::Right), None);
    }

    #[test]
    fn move_focus_prefers_longest_shared_edge() {
        // 1 | (2 / 3) with 2 taking most of the height: from 1, right goes to 2.
        let (mut tree, _, inner) = one_beside_two();
        tree.set_split_ratio(inner, 0.7).unwrap();
        tree.focus(P1).unwrap();
        assert_eq!(tree.move_focus(FocusDirection::Right), Some(P2));
        tree.set_split_ratio(inner, 0.3).unwrap();
        tree.focus(P1).unwrap();
        assert_eq!(tree.move_focus(FocusDirection::Right), Some(P3));
        // Equal edges fall back to leaf order.
        tree.set_split_ratio(inner, 0.5).unwrap();
        tree.focus(P1).unwrap();
        assert_eq!(tree.move_focus(FocusDirection::Right), Some(P2));
        // From the bottom-right pane, left goes to the full-height pane.
        tree.focus(P3).unwrap();
        assert_eq!(tree.move_focus(FocusDirection::Left), Some(P1));
    }

    #[test]
    fn move_focus_ends_zoom_only_when_it_moves() {
        let mut tree = grid();
        tree.focus(P1).unwrap();
        tree.toggle_zoom();
        assert_eq!(tree.move_focus(FocusDirection::Left), None);
        assert!(tree.is_zoomed());
        assert_eq!(tree.move_focus(FocusDirection::Right), Some(P2));
        assert!(!tree.is_zoomed());
    }

    #[test]
    fn focus_next_and_prev_wrap_in_leaf_order() {
        let mut tree = grid();
        assert_eq!(tree.panes(), vec![P1, P3, P2, P4]);
        tree.focus(P1).unwrap();
        assert_eq!(tree.focus_next(), P3);
        assert_eq!(tree.focus_next(), P2);
        assert_eq!(tree.focus_next(), P4);
        assert_eq!(tree.focus_next(), P1);
        assert_eq!(tree.focus_prev(), P4);
        assert_eq!(tree.focus_prev(), P2);
        let mut single = PaneTree::new(P1);
        assert_eq!(single.focus_next(), P1);
        assert_eq!(single.focus_prev(), P1);
    }

    #[test]
    fn focus_rejects_unknown_pane_and_ends_zoom_of_other_pane() {
        let mut tree = grid();
        assert_eq!(
            tree.focus(PaneId(9)),
            Err(LayoutError::UnknownPane(PaneId(9)))
        );
        tree.set_zoom(Some(P2)).unwrap();
        tree.focus(P2).unwrap();
        assert!(tree.is_zoomed());
        tree.focus(P1).unwrap();
        assert!(!tree.is_zoomed());
        assert_eq!(tree.focused(), P1);
    }

    #[test]
    fn resize_moves_nearest_split_on_axis_and_clamps() {
        let mut tree = PaneTree::new(P1);
        let split = tree.split(P1, SplitAxis::Horizontal, P2, 0.5).unwrap();
        assert_eq!(tree.resize(P1, SplitAxis::Horizontal, 0.2), Ok(split));
        assert!(approx(split_ratio(&tree, split), 0.7));
        // Growing the second side shrinks the first.
        tree.resize(P2, SplitAxis::Horizontal, 0.2).unwrap();
        assert!(approx(split_ratio(&tree, split), 0.5));
        tree.resize(P1, SplitAxis::Horizontal, 5.0).unwrap();
        assert_eq!(split_ratio(&tree, split), MAX_SPLIT_RATIO);
        tree.resize(P1, SplitAxis::Horizontal, -5.0).unwrap();
        assert_eq!(split_ratio(&tree, split), MIN_SPLIT_RATIO);
        assert_eq!(
            tree.resize(P1, SplitAxis::Vertical, 0.1),
            Err(LayoutError::NoSplitOnAxis {
                pane: P1,
                axis: SplitAxis::Vertical
            })
        );
        assert!(matches!(
            tree.resize(P1, SplitAxis::Horizontal, f32::INFINITY),
            Err(LayoutError::InvalidDelta(_))
        ));
        assert_eq!(
            tree.resize(P3, SplitAxis::Horizontal, 0.1),
            Err(LayoutError::UnknownPane(P3))
        );
    }

    #[test]
    fn resize_in_nested_split_finds_matching_ancestor() {
        let (mut tree, outer, inner) = one_beside_two();
        assert_eq!(tree.resize(P3, SplitAxis::Vertical, 0.1), Ok(inner));
        assert!(approx(split_ratio(&tree, inner), 0.4));
        assert_eq!(tree.resize(P3, SplitAxis::Horizontal, 0.1), Ok(outer));
        assert!(approx(split_ratio(&tree, outer), 0.4));
    }

    #[test]
    fn set_split_ratio_clamps_and_rejects_unknown_split() {
        let (mut tree, outer, _) = one_beside_two();
        tree.set_split_ratio(outer, 0.95).unwrap();
        assert_eq!(split_ratio(&tree, outer), MAX_SPLIT_RATIO);
        tree.set_split_ratio(outer, -1.0).unwrap();
        assert_eq!(split_ratio(&tree, outer), MIN_SPLIT_RATIO);
        assert_eq!(
            tree.set_split_ratio(SplitId(99), 0.5),
            Err(LayoutError::UnknownSplit(SplitId(99)))
        );
        assert!(matches!(
            tree.set_split_ratio(outer, f32::NAN),
            Err(LayoutError::InvalidRatio(_))
        ));
    }

    #[test]
    fn layout_places_panes_and_dividers_with_gap() {
        let (mut tree, outer, inner) = one_beside_two();
        tree.set_split_ratio(outer, 0.25).unwrap();
        let bounds = Rect::new(10.0, 20.0, 102.0, 52.0);
        let layout = tree.layout(bounds, 2.0);

        assert_eq!(
            layout.panes.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![P1, P2, P3]
        );
        assert_rect(layout.panes[0].rect, 10.0, 20.0, 25.0, 52.0);
        assert_rect(layout.panes[1].rect, 37.0, 20.0, 75.0, 25.0);
        assert_rect(layout.panes[2].rect, 37.0, 47.0, 75.0, 25.0);
        assert_eq!(
            layout.panes.iter().map(|p| p.focused).collect::<Vec<_>>(),
            vec![false, false, true]
        );

        assert_eq!(layout.dividers.len(), 2);
        let d0 = layout.dividers[0];
        assert_eq!(d0.split_id, outer);
        assert_eq!(d0.axis, SplitAxis::Horizontal);
        assert_eq!(d0.ratio, 0.25);
        assert_rect(d0.rect, 35.0, 20.0, 2.0, 52.0);
        assert_eq!(d0.split_rect, bounds);
        let d1 = layout.dividers[1];
        assert_eq!(d1.split_id, inner);
        assert_eq!(d1.axis, SplitAxis::Vertical);
        assert_rect(d1.rect, 37.0, 45.0, 75.0, 2.0);
        assert_rect(d1.split_rect, 37.0, 20.0, 75.0, 52.0);
    }

    #[test]
    fn layout_handles_degenerate_divider_and_bounds() {
        let mut tree = PaneTree::new(P1);
        tree.split(P1, SplitAxis::Horizontal, P2, 0.5).unwrap();
        let no_gap = tree.layout(Rect::new(0.0, 0.0, 100.0, 10.0), -3.0);
        assert_rect(no_gap.panes[0].rect, 0.0, 0.0, 50.0, 10.0);
        assert_rect(no_gap.dividers[0].rect, 50.0, 0.0, 0.0, 10.0);
        let nan_gap = tree.layout(Rect::new(0.0, 0.0, 100.0, 10.0), f32::NAN);
        assert_eq!(nan_gap, no_gap);
        let narrow = tree.layout(Rect::new(0.0, 0.0, 1.0, 10.0), 4.0);
        assert_rect(narrow.dividers[0].rect, 0.0, 0.0, 1.0, 10.0);
        assert_rect(narrow.panes[0].rect, 0.0, 0.0, 0.0, 10.0);
        assert_rect(narrow.panes[1].rect, 1.0, 0.0, 0.0, 10.0);
        let negative = tree.layout(Rect::new(0.0, 0.0, -5.0, 10.0), 0.0);
        assert!(negative.panes.iter().all(|p| p.rect.width >= 0.0));
    }

    #[test]
    fn zoom_lays_out_only_the_zoomed_pane() {
        let mut tree = grid();
        tree.focus(P4).unwrap();
        let bounds = Rect::new(0.0, 0.0, 200.0, 100.0);
        assert!(tree.toggle_zoom());
        assert_eq!(tree.zoomed(), Some(P4));
        let zoomed = tree.layout(bounds, 1.0);
        assert_eq!(
            zoomed.panes,
            vec![PaneRect {
                id: P4,
                rect: bounds,
                focused: true
            }]
        );
        assert!(zoomed.dividers.is_empty());

        assert!(!tree.toggle_zoom());
        let unzoomed = tree.layout(bounds, 1.0);
        assert_eq!(unzoomed.panes.len(), 4);
        assert_eq!(unzoomed.dividers.len(), 3);
    }

    #[test]
    fn set_zoom_focuses_pane_and_split_ends_zoom() {
        let mut tree = grid();
        tree.set_zoom(Some(P2)).unwrap();
        assert_eq!(tree.focused(), P2);
        assert_eq!(
            tree.set_zoom(Some(PaneId(9))),
            Err(LayoutError::UnknownPane(PaneId(9)))
        );
        assert_eq!(tree.zoomed(), Some(P2));
        tree.split(P2, SplitAxis::Horizontal, PaneId(5), 0.5)
            .unwrap();
        assert!(!tree.is_zoomed());
        tree.set_zoom(Some(P1)).unwrap();
        tree.set_zoom(None).unwrap();
        assert!(!tree.is_zoomed());
        assert_eq!(tree.focused(), P1);
    }

    #[test]
    fn split_ids_stay_unique_after_close() {
        let mut tree = grid();
        tree.close(P4).unwrap();
        let new = tree.split(P3, SplitAxis::Horizontal, P4, 0.5).unwrap();
        let mut splits = Vec::new();
        tree.root().collect_splits(&mut splits);
        let ids: HashSet<SplitId> = splits.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), splits.len());
        assert!(ids.contains(&new));
    }

    #[test]
    fn drop_edge_is_the_middle_or_the_nearest_side() {
        let rect = Rect::new(100.0, 0.0, 400.0, 200.0);
        assert_eq!(DropEdge::at(rect, 300.0, 100.0), DropEdge::Center);
        assert_eq!(DropEdge::at(rect, 110.0, 100.0), DropEdge::Left);
        assert_eq!(DropEdge::at(rect, 490.0, 100.0), DropEdge::Right);
        assert_eq!(DropEdge::at(rect, 300.0, 10.0), DropEdge::Top);
        assert_eq!(DropEdge::at(rect, 300.0, 190.0), DropEdge::Bottom);
        // Relative distances: 5% from the left beats 10% from the top.
        assert_eq!(DropEdge::at(rect, 120.0, 20.0), DropEdge::Left);
        assert_eq!(DropEdge::at(rect, f32::NAN, 20.0), DropEdge::Center);
        assert_eq!(
            DropEdge::at(Rect::new(0.0, 0.0, 0.0, 10.0), 0.0, 0.0),
            DropEdge::Center
        );
    }

    #[test]
    fn drop_labels() {
        assert_eq!(DropEdge::Center.label(), "Swap");
        assert_eq!(DropEdge::Left.label(), "Split left");
        assert_eq!(DropEdge::Right.label(), "Split right");
        assert_eq!(DropEdge::Top.label(), "Split above");
        assert_eq!(DropEdge::Bottom.label(), "Split below");
    }

    fn two_side_by_side() -> PaneTree {
        let mut tree = PaneTree::new(P1);
        tree.split(P1, SplitAxis::Horizontal, P2, 0.5).unwrap();
        tree
    }

    const VIEW: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
    };

    #[test]
    fn something_new_held_over_an_edge_previews_the_split_it_would_make() {
        let tree = two_side_by_side();
        let preview = tree
            .drop_preview(None, P2, DropEdge::Bottom, VIEW, 0.0)
            .expect("something new is taken at the bottom of a pane");
        assert_eq!(preview.landing, Rect::new(100.0, 50.0, 100.0, 50.0));
        // The pane it is over makes room above; the other pane does not move.
        assert_eq!(
            preview.layout.pane(P2),
            Some(Rect::new(100.0, 0.0, 100.0, 50.0))
        );
        assert_eq!(
            preview.layout.pane(P1),
            Some(Rect::new(0.0, 0.0, 100.0, 100.0))
        );
    }

    #[test]
    fn a_pane_of_this_tree_previews_its_move_and_its_own_landing_place() {
        let tree = two_side_by_side();
        let preview = tree
            .drop_preview(Some(P1), P2, DropEdge::Top, VIEW, 0.0)
            .expect("a pane is taken at the top of another");
        assert_eq!(preview.landing, Rect::new(0.0, 0.0, 200.0, 50.0));
        assert_eq!(preview.layout.pane(P1), Some(preview.landing));
        assert_eq!(
            preview.layout.pane(P2),
            Some(Rect::new(0.0, 50.0, 200.0, 50.0))
        );
        assert_eq!(preview.layout.pane(INCOMING), None);
    }

    #[test]
    fn a_pane_of_another_tree_previews_like_something_new() {
        let tree = two_side_by_side();
        let foreign = tree.drop_preview(Some(PaneId(7)), P2, DropEdge::Left, VIEW, 0.0);
        let new = tree.drop_preview(None, P2, DropEdge::Left, VIEW, 0.0);
        assert!(foreign.is_some());
        assert_eq!(foreign, new);
    }

    #[test]
    fn a_drop_on_a_missing_pane_or_on_itself_previews_nothing() {
        let tree = two_side_by_side();
        assert!(
            tree.drop_preview(None, PaneId(5), DropEdge::Left, VIEW, 0.0)
                .is_none()
        );
        assert!(
            tree.drop_preview(Some(P1), P1, DropEdge::Left, VIEW, 0.0)
                .is_none()
        );
        assert_eq!(tree, two_side_by_side());
    }

    #[test]
    fn only_a_pane_of_this_tree_swaps_in_the_middle_others_join_on_the_right() {
        let tree = two_side_by_side();
        assert_eq!(
            tree.effective_drop_edge(Some(P1), DropEdge::Center),
            DropEdge::Center
        );
        assert_eq!(
            tree.effective_drop_edge(Some(PaneId(7)), DropEdge::Center),
            DropEdge::Right
        );
        assert_eq!(
            tree.effective_drop_edge(None, DropEdge::Center),
            DropEdge::Right
        );
        assert_eq!(tree.effective_drop_edge(None, DropEdge::Top), DropEdge::Top);
    }

    #[test]
    fn dropping_a_pane_on_a_side_moves_it_beside_the_target() {
        let mut tree = grid();
        tree.set_zoom(Some(P4)).unwrap();
        tree.drop_pane(P4, P1, DropEdge::Left).unwrap();
        let layout = tree.layout(Rect::new(0.0, 0.0, 100.0, 100.0), 0.0);
        // 2 took 4's place on the right; 4 sits left of 1 in the top-left quarter.
        assert_rect(layout.pane(P2).unwrap(), 50.0, 0.0, 50.0, 100.0);
        assert_rect(layout.pane(P4).unwrap(), 0.0, 0.0, 25.0, 50.0);
        assert_rect(layout.pane(P1).unwrap(), 25.0, 0.0, 25.0, 50.0);
        assert_rect(layout.pane(P3).unwrap(), 0.0, 50.0, 50.0, 50.0);
        assert_eq!(tree.focused(), P4);
        assert!(!tree.is_zoomed());

        tree.drop_pane(P3, P2, DropEdge::Bottom).unwrap();
        let layout = tree.layout(Rect::new(0.0, 0.0, 100.0, 100.0), 0.0);
        assert_rect(layout.pane(P2).unwrap(), 50.0, 0.0, 50.0, 50.0);
        assert_rect(layout.pane(P3).unwrap(), 50.0, 50.0, 50.0, 50.0);
        assert_rect(layout.pane(P4).unwrap(), 0.0, 0.0, 25.0, 100.0);
    }

    #[test]
    fn dropping_a_pane_in_the_centre_swaps_the_two() {
        let mut tree = grid();
        tree.drop_pane(P1, P4, DropEdge::Center).unwrap();
        let layout = tree.layout(Rect::new(0.0, 0.0, 100.0, 100.0), 0.0);
        assert_rect(layout.pane(P4).unwrap(), 0.0, 0.0, 50.0, 50.0);
        assert_rect(layout.pane(P1).unwrap(), 50.0, 50.0, 50.0, 50.0);
        assert_eq!(tree.focused(), P1);
    }

    #[test]
    fn dropping_a_pane_on_itself_or_an_unknown_pane_changes_nothing() {
        let mut tree = grid();
        let before = tree.clone();
        tree.drop_pane(P2, P2, DropEdge::Left).unwrap();
        assert_eq!(tree, before);
        assert_eq!(
            tree.drop_pane(PaneId(9), P2, DropEdge::Left),
            Err(LayoutError::UnknownPane(PaneId(9)))
        );
        assert_eq!(
            tree.drop_pane(P2, PaneId(9), DropEdge::Center),
            Err(LayoutError::UnknownPane(PaneId(9)))
        );
        assert_eq!(tree, before);
    }

    #[test]
    fn a_two_pane_tree_survives_a_drop_onto_the_other_pane() {
        let mut tree = PaneTree::new(P1);
        tree.split(P1, SplitAxis::Horizontal, P2, 0.3).unwrap();
        tree.drop_pane(P2, P1, DropEdge::Top).unwrap();
        let layout = tree.layout(Rect::new(0.0, 0.0, 100.0, 100.0), 0.0);
        assert_rect(layout.pane(P2).unwrap(), 0.0, 0.0, 100.0, 50.0);
        assert_rect(layout.pane(P1).unwrap(), 0.0, 50.0, 100.0, 50.0);
        assert_eq!(layout.dividers.len(), 1);
    }

    #[test]
    fn grafting_a_tree_puts_it_on_the_dropped_side_with_fresh_split_ids() {
        let mut tree = PaneTree::new(P1);
        tree.split(P1, SplitAxis::Horizontal, P2, 0.5).unwrap();
        let mut other = PaneTree::new(PaneId(10));
        other
            .split(PaneId(10), SplitAxis::Vertical, PaneId(11), 0.25)
            .unwrap();
        tree.graft(P2, DropEdge::Bottom, &other).unwrap();
        let mut ids = Vec::new();
        tree.root().collect_splits(&mut ids);
        let unique: HashSet<SplitId> = ids.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(unique.len(), 3);
        assert_eq!(tree.focused(), PaneId(11));
        let layout = tree.layout(Rect::new(0.0, 0.0, 100.0, 100.0), 0.0);
        assert_rect(layout.pane(P1).unwrap(), 0.0, 0.0, 50.0, 100.0);
        assert_rect(layout.pane(P2).unwrap(), 50.0, 0.0, 50.0, 50.0);
        assert_rect(layout.pane(PaneId(10)).unwrap(), 50.0, 50.0, 50.0, 12.5);
    }

    #[test]
    fn grafting_a_tree_that_shares_a_pane_or_onto_a_missing_pane_fails_unchanged() {
        let mut tree = PaneTree::new(P1);
        let before = tree.clone();
        assert!(matches!(
            tree.graft(P1, DropEdge::Left, &PaneTree::new(P1)),
            Err(LayoutError::DuplicatePane(_))
        ));
        assert!(matches!(
            tree.graft(PaneId(9), DropEdge::Left, &PaneTree::new(P2)),
            Err(LayoutError::UnknownPane(_))
        ));
        assert_eq!(tree, before);
    }
}
