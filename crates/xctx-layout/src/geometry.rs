use crate::tree::{MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, PaneId, SplitAxis, SplitId};

/// An axis-aligned rectangle; `x` grows rightwards and `y` downwards, in whatever unit the bounds were given in.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width; never negative in a layout result.
    pub width: f32,
    /// Height; never negative in a layout result.
    pub height: f32,
}

impl Rect {
    /// A rectangle with its top-left corner at (`x`, `y`).
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Right edge (`x + width`).
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    /// Bottom edge (`y + height`).
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }
}

/// Where a pane is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneRect {
    /// The pane.
    pub id: PaneId,
    /// Its rectangle inside the layout bounds.
    pub rect: Rect,
    /// Whether it is the focused pane.
    pub focused: bool,
}

/// The gap between the two sides of a split, where a drag handle goes. Dragging it should call
/// [`crate::PaneTree::set_split_ratio`] with `split_id`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DividerRect {
    /// The split this divider belongs to.
    pub split_id: SplitId,
    /// The split's axis: a [`SplitAxis::Horizontal`] split has a vertical divider bar, and dragging it moves
    /// along x.
    pub axis: SplitAxis,
    /// The divider's rectangle; its thickness is the divider thickness given to the layout (or less, if the
    /// split is narrower than that).
    pub rect: Rect,
    /// The split's current ratio: the share of the first side.
    pub ratio: f32,
    /// The rectangle of the whole split (both sides and the divider), so a drag position can be turned into a
    /// ratio.
    pub split_rect: Rect,
}

impl DividerRect {
    /// The ratio this divider's split takes when the divider is dragged so that its centre is at (`x`, `y`), in
    /// the same coordinates as the layout. Only the coordinate along the split's axis counts (`x` for a
    /// [`SplitAxis::Horizontal`] split, `y` for a vertical one). The result is clamped to
    /// [`MIN_SPLIT_RATIO`]..=[`MAX_SPLIT_RATIO`]; when the split has no room to share, or a coordinate is not
    /// finite, the current [`DividerRect::ratio`] is returned. Pass it to [`crate::PaneTree::set_split_ratio`].
    pub fn ratio_at(&self, x: f32, y: f32) -> f32 {
        let split = self.split_rect;
        let (position, start, length, gap) = match self.axis {
            SplitAxis::Horizontal => (x, split.x, split.width, self.rect.width),
            SplitAxis::Vertical => (y, split.y, split.height, self.rect.height),
        };
        let available = length - gap;
        if !position.is_finite() || !available.is_finite() || available <= 0.0 {
            return self.ratio;
        }
        let ratio = (position - start - gap / 2.0) / available;
        ratio.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
    }
}

/// The rectangles of every visible pane and divider of a tree, from [`crate::PaneTree::layout`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LayoutResult {
    /// Visible panes in leaf order (left to right, top to bottom). When a pane is zoomed this holds only that
    /// pane, filling the bounds.
    pub panes: Vec<PaneRect>,
    /// Dividers, each split before the splits nested inside it. Empty when a pane is zoomed.
    pub dividers: Vec<DividerRect>,
}

/// What a drop held over a pane would do, from [`crate::PaneTree::drop_preview`].
#[derive(Debug, Clone, PartialEq)]
pub struct DropPreview {
    /// The layout the tree would have after the drop.
    pub layout: LayoutResult,
    /// Where the dropped pane (or, for something new such as a tab, the space it opens) lands in `layout`.
    pub landing: Rect,
}

impl LayoutResult {
    /// The rectangle of `id`, if it is visible.
    pub fn pane(&self, id: PaneId) -> Option<Rect> {
        self.panes.iter().find(|p| p.id == id).map(|p| p.rect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::PaneTree;

    fn divider(axis: SplitAxis, ratio: f32) -> DividerRect {
        // A 100x50 split at (10, 20) with a 4px gap, as the layout would produce it.
        let split_rect = Rect::new(10.0, 20.0, 100.0, 50.0);
        let rect = match axis {
            SplitAxis::Horizontal => Rect::new(10.0 + 96.0 * ratio, 20.0, 4.0, 50.0),
            SplitAxis::Vertical => Rect::new(10.0, 20.0 + 46.0 * ratio, 100.0, 4.0),
        };
        DividerRect {
            split_id: SplitId(7),
            axis,
            rect,
            ratio,
            split_rect,
        }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn horizontal_drag_follows_x_and_ignores_y() {
        let d = divider(SplitAxis::Horizontal, 0.5);
        // Divider centre at x = 10 + 0.25 * 96 + 2.
        assert!(close(d.ratio_at(36.0, 0.0), 0.25));
        assert!(close(d.ratio_at(36.0, 1000.0), 0.25));
        assert!(close(d.ratio_at(10.0 + 48.0 + 2.0, 35.0), 0.5));
    }

    #[test]
    fn vertical_drag_follows_y_and_ignores_x() {
        let d = divider(SplitAxis::Vertical, 0.5);
        // Divider centre at y = 20 + 0.75 * 46 + 2.
        let y = 20.0 + 0.75 * 46.0 + 2.0;
        assert!(close(d.ratio_at(0.0, y), 0.75));
        assert!(close(d.ratio_at(-500.0, y), 0.75));
    }

    #[test]
    fn dragging_where_the_divider_is_keeps_the_ratio() {
        for axis in [SplitAxis::Horizontal, SplitAxis::Vertical] {
            for ratio in [0.2, 0.5, 0.68] {
                let d = divider(axis, ratio);
                let centre_x = d.rect.x + d.rect.width / 2.0;
                let centre_y = d.rect.y + d.rect.height / 2.0;
                assert!(close(d.ratio_at(centre_x, centre_y), ratio));
            }
        }
    }

    #[test]
    fn drag_is_clamped_to_the_allowed_ratios() {
        let d = divider(SplitAxis::Horizontal, 0.5);
        assert_eq!(d.ratio_at(-1000.0, 0.0), MIN_SPLIT_RATIO);
        assert_eq!(d.ratio_at(11.0, 0.0), MIN_SPLIT_RATIO);
        assert_eq!(d.ratio_at(1000.0, 0.0), MAX_SPLIT_RATIO);
        let d = divider(SplitAxis::Vertical, 0.5);
        assert_eq!(d.ratio_at(0.0, -5.0), MIN_SPLIT_RATIO);
        assert_eq!(d.ratio_at(0.0, 500.0), MAX_SPLIT_RATIO);
    }

    #[test]
    fn degenerate_splits_and_bad_positions_keep_the_ratio() {
        let mut d = divider(SplitAxis::Horizontal, 0.4);
        assert_eq!(d.ratio_at(f32::NAN, 0.0), 0.4);
        assert_eq!(d.ratio_at(f32::INFINITY, 0.0), 0.4);
        d.split_rect.width = 4.0;
        assert_eq!(d.ratio_at(12.0, 0.0), 0.4);
        d.split_rect.width = 0.0;
        d.rect.width = 0.0;
        assert_eq!(d.ratio_at(12.0, 0.0), 0.4);
    }

    #[test]
    fn drag_ratio_matches_the_tree_layout() {
        let mut tree = PaneTree::new(PaneId(1));
        assert!(
            tree.split(PaneId(1), SplitAxis::Horizontal, PaneId(2), 0.5)
                .is_ok()
        );
        let bounds = Rect::new(0.0, 0.0, 204.0, 100.0);
        let layout = tree.layout(bounds, 4.0);
        let Some(d) = layout.dividers.first().copied() else {
            panic!("a split tree has a divider");
        };
        let ratio = d.ratio_at(60.0 + 2.0, 50.0);
        assert!(tree.set_split_ratio(d.split_id, ratio).is_ok());
        let after = tree.layout(bounds, 4.0);
        let first = after.pane(PaneId(1)).unwrap_or_default();
        assert!(close(first.width, 60.0), "first pane is {}", first.width);
    }
}
