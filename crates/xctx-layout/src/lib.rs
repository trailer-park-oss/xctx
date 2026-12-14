//! The pane tree: split, close, focus, resize and zoom panes, and compute their rectangles.
//!
//! The tree only knows pane ids. The app keeps what runs in each pane (a terminal, an agent) keyed by [`PaneId`],
//! and allocates those ids itself; the tree allocates [`SplitId`]s for its dividers.

#![warn(missing_docs)]

mod error;
mod geometry;
mod shape;
mod tree;

pub use error::LayoutError;
pub use geometry::{DividerRect, DropPreview, LayoutResult, PaneRect, Rect};
pub use shape::PaneKind;
pub use tree::{
    DropEdge, FocusDirection, MAX_SPLIT_RATIO, MIN_SPLIT_RATIO, PaneId, PaneNode, PaneTree,
    SplitAxis, SplitId,
};
