//! What can be dragged inside the window, and the card that follows the pointer while it is.
//!
//! A pane header drags a [`DraggedPane`] and a tab drags a [`DraggedTab`]; both are dropped on a pane of the
//! [`crate::SplitView`] at the [`DropEdge`] under the pointer. Files dragged in from Finder arrive as GPUI's
//! own `ExternalPaths`.

use gpui::{
    BoxShadow, Context, FontWeight, IntoElement, ParentElement, Render, SharedString, Styled,
    Window, div, point, px,
};
use xctx_layout::PaneId;

pub use xctx_layout::DropEdge;

use crate::icon::{Icon, IconName, IconSize};
use crate::motion::{AnimationExt, SPRING_BOUNCY, lerp_unclamped, opacity_for, spring_animation};
use crate::theme::Theme;

/// The drag card's size, and the height it lifts from when the drag picks it up.
const CARD_HEIGHT_PX: f32 = 42.0;
const CARD_MIN_WIDTH_PX: f32 = 140.0;
const CARD_MAX_WIDTH_PX: f32 = 260.0;
const LIFT_FROM_HEIGHT_PX: f32 = 32.0;
/// The icon tile at the start of the card.
const TILE_PX: f32 = 32.0;

/// A pane being dragged by its header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedPane {
    /// The pane being moved.
    pub pane: PaneId,
    /// Its header title, shown on the drag chip.
    pub title: SharedString,
    /// Its icon, shown on the drag chip.
    pub icon: IconName,
    /// What it is, shown under the title on the drag card (such as `Shell`).
    pub detail: SharedString,
}

/// A tab being dragged by its tab-bar button: along the bar to reorder, or onto a pane to join that tab's layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedTab {
    /// The tab's stable id.
    pub id: u64,
    /// Its title, shown on the drag chip.
    pub title: SharedString,
    /// Its icon, shown on the drag chip.
    pub icon: IconName,
    /// What it holds, shown under the title on the drag card (such as `3 panes`).
    pub detail: SharedString,
}

/// A subagent card being dragged from a tab's Deck to pin it into a split or tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraggedAgent {
    /// The tab whose Deck owns this agent.
    pub tab_id: u64,
    /// The subagent's validated canonical UUID.
    pub agent_id: String,
    /// Display title shown on the drag chip.
    pub title: SharedString,
    /// Detail line shown under the title on the drag card.
    pub detail: SharedString,
}

/// The card that follows the pointer during a drag: an icon tile, the title and a detail line on a raised surface
/// with an accent edge. Build one with `cx.new(|_| DragPreview::new(..))` in an `on_drag` constructor; it stays
/// under the pointer where the drag picked it up.
pub struct DragPreview {
    icon: IconName,
    label: SharedString,
    detail: Option<SharedString>,
}

impl DragPreview {
    /// A card showing `icon` and `label`.
    pub fn new(icon: IconName, label: impl Into<SharedString>) -> Self {
        Self {
            icon,
            label: label.into(),
            detail: None,
        }
    }

    /// Show `detail` in a smaller line under the label.
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

impl Render for DragPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let tile = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(TILE_PX))
            .rounded(Theme::RADIUS_MD)
            .bg(theme.accent_wash())
            .child(Icon::new(self.icon).size(IconSize::Sm).color(theme.accent));
        let text = div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(
                div()
                    .truncate()
                    .text_size(Theme::TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(self.label.clone()),
            )
            .children(self.detail.clone().map(|detail| {
                div()
                    .truncate()
                    .text_size(Theme::TEXT_XS)
                    .text_color(theme.text_muted)
                    .child(detail)
            }));
        let card = div()
            .flex()
            .items_center()
            .gap(Theme::SPACE_2)
            .h(px(CARD_HEIGHT_PX))
            .min_w(px(CARD_MIN_WIDTH_PX))
            .max_w(px(CARD_MAX_WIDTH_PX))
            .pl(Theme::SPACE_1)
            .pr(Theme::SPACE_3)
            .rounded(Theme::RADIUS_LG)
            .border_1()
            .border_color(theme.accent_edge())
            .bg(theme.overlay)
            .shadow(vec![
                Theme::glow(theme.accent_glow(), 1.4),
                BoxShadow {
                    color: gpui::black().opacity(0.35),
                    offset: point(px(0.0), px(10.0)),
                    blur_radius: px(24.0),
                    spread_radius: px(-4.0),
                    inset: false,
                },
            ])
            .child(tile)
            .child(text);
        // The card lifts off when the drag picks it up: it fades in and grows from a little smaller with a bounce
        // past full size, then settles. The animation is the card's own element, so only the card repaints. Under
        // reduced motion GPUI draws the settled card.
        card.with_animation(
            "drag-card-lift",
            spring_animation(SPRING_BOUNCY),
            |card, value| {
                card.opacity(opacity_for(value * 1.6)).h(px(lerp_unclamped(
                    LIFT_FROM_HEIGHT_PX,
                    CARD_HEIGHT_PX,
                    value,
                )))
            },
        )
    }
}
