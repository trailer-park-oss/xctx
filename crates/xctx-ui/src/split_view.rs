//! Draws an `xctx-layout` [`PaneTree`]: each visible pane in a frame (with a slim header once the tree is split, see
//! [`pane_header_shown`]), draggable dividers between split panes, and drag and drop of panes (by their headers) and
//! of tool dock items onto panes.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnimationExt, AnyElement, App, AvailableSpace, BorderStyle, Bounds, CursorStyle, DispatchPhase,
    Div, Edges, Element, ElementId, FontWeight, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, SharedString, Style, StyleRefinement, Window, div, fill, point, prelude::*, px, quad,
    size,
};
use xctx_layout::{DividerRect, PaneId, PaneKind, PaneRect, PaneTree, Rect, SplitAxis, SplitId};

use crate::components::{Button, ButtonSize, ButtonVariant};
use crate::drag::{DragPreview, DraggedAgent, DraggedPane, DraggedTab, DropEdge};
use crate::icon::{Icon, IconName, IconSize};
use crate::motion::{
    MICRO, MotionSettings, SPRING_BOUNCY, SPRING_SMOOTH, SPRING_SNAPPY, SpringConfig, SpringState,
    at_rest, enter_animation, lerp_unclamped, opacity_for, settle_toward, spring_animation,
};
use crate::theme::Theme;

/// The spring panes and dividers glide to a new layout rectangle with: critically damped, so panes never overlap.
const LAYOUT_SPRING: SpringConfig = SPRING_SMOOTH;

/// The spring the travelling focus ring and the drop preview follow their targets with.
const TRAVEL_SPRING: SpringConfig = SPRING_SNAPPY;

/// The spring the divider highlight grows and fades with.
const HIGHLIGHT_SPRING: SpringConfig = SPRING_SNAPPY;

/// The width of the frame's border on each side, which the content does not get.
const FRAME_BORDER_PX: f32 = 2.0;

/// A glide is settled when every edge is within this many pixels of its target and nearly still.
const GLIDE_EPSILON_PX: f32 = 0.4;

/// The focus ring's travel is settled within this much of its whole journey.
const TRAVEL_EPSILON: f32 = 0.002;

/// A divider highlight is settled within this much of shown (1) or hidden (0).
const HIGHLIGHT_EPSILON: f32 = 0.01;

/// The longest time step a spring is advanced by, so a stalled frame does not make panes jump.
const MAX_STEP_SECS: f32 = 0.05;

/// The time step assumed for the first frame of an animation after the view sat idle.
const FIRST_STEP_SECS: f32 = 1.0 / 60.0;

/// A rectangle that springs toward a target, one spring per edge, keeping velocity when the target moves.
#[derive(Debug, Clone, Copy)]
struct Glide {
    x: SpringState,
    y: SpringState,
    width: SpringState,
    height: SpringState,
}

impl Glide {
    /// A glide at rest on `rect`.
    fn at(rect: Rect) -> Self {
        Self {
            x: at_rest(rect.x),
            y: at_rest(rect.y),
            width: at_rest(rect.width),
            height: at_rest(rect.height),
        }
    }

    /// Where the glide is now. The size is never negative, as a spring may overshoot.
    fn rect(&self) -> Rect {
        Rect::new(
            self.x.position,
            self.y.position,
            self.width.position.max(0.0),
            self.height.position.max(0.0),
        )
    }

    /// Advance by `dt` seconds toward `target`, or with `snap` jump onto it; true while it is still moving (a
    /// frame must be requested).
    fn step(&mut self, config: &SpringConfig, target: Rect, dt: f32, snap: bool) -> bool {
        let mut moving = false;
        for (state, goal) in [
            (&mut self.x, target.x),
            (&mut self.y, target.y),
            (&mut self.width, target.width),
            (&mut self.height, target.height),
        ] {
            moving |= settle_toward(config, state, goal, dt, GLIDE_EPSILON_PX, snap);
        }
        moving
    }
}

/// The rectangle of the focus ring `t` of the way from the previously focused pane's rectangle to the newly
/// focused one's. `t` is a spring value and may pass 1.0 briefly, which is the settle of the travel.
fn ring_rect(from: Rect, to: Rect, t: f32) -> Rect {
    Rect::new(
        lerp_unclamped(from.x, to.x, t),
        lerp_unclamped(from.y, to.y, t),
        lerp_unclamped(from.width, to.width, t).max(0.0),
        lerp_unclamped(from.height, to.height, t).max(0.0),
    )
}

/// How strongly the focus ring glows at travel progress `t`: a resting glow, swelling mid-flight.
fn ring_glow(t: f32) -> f32 {
    const REST: f32 = 0.12;
    const PEAK: f32 = 0.5;
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    REST + (PEAK - REST) * (t * std::f32::consts::PI).sin()
}

/// The thickness of a divider's highlight line at `strength` (0 hidden, 1 fully shown).
fn highlight_thickness(strength: f32) -> f32 {
    2.0 + 2.0 * strength.clamp(0.0, 1.2)
}

/// The time step for this frame given when the last one ran: bounded, and a fresh step after idling.
fn frame_step(last: Option<Instant>, now: Instant) -> f32 {
    match last {
        Some(last) => {
            let secs = now.saturating_duration_since(last).as_secs_f32();
            if secs > 0.1 {
                FIRST_STEP_SECS
            } else {
                secs.min(MAX_STEP_SECS)
            }
        }
        None => FIRST_STEP_SECS,
    }
}

/// The height of the slim header a pane of a split shows (one with a [`PaneView::header`], such as a browser's
/// address bar, keeps [`Theme::PANE_HEADER_HEIGHT`]).
pub const PANE_HEADER_SLIM_HEIGHT: Pixels = px(24.0);

/// Whether a pane shows a header row: only when its tab is split (`pane_count` panes in the tree, counting a
/// zoomed-away one, so the zoom can be undone from it), or when it brings its own header content. A lone pane needs
/// none, as its tab already names it.
pub fn pane_header_shown(pane_count: usize, custom_header: bool) -> bool {
    pane_count > 1 || custom_header
}

/// How tall the header of a pane is, from [`pane_header_shown`]'s inputs; zero when it shows none.
pub fn pane_header_height(pane_count: usize, custom_header: bool) -> Pixels {
    if custom_header {
        Theme::PANE_HEADER_HEIGHT
    } else if pane_header_shown(pane_count, custom_header) {
        PANE_HEADER_SLIM_HEIGHT
    } else {
        px(0.0)
    }
}

/// How strongly an unfocused pane of a split is veiled with the chrome colour, so the focused one stands out.
const UNFOCUSED_VEIL_ALPHA: f32 = 0.22;

/// The icon a pane header shows for `kind` when its [`PaneView::icon`] is not set.
pub fn pane_kind_icon(kind: PaneKind) -> IconName {
    match kind {
        PaneKind::Shell => IconName::Terminal,
        PaneKind::Browser => IconName::Globe,
    }
}

/// What one pane of a [`SplitView`] shows: a header with an icon, a title and optional accessories, and the
/// content below.
pub struct PaneView {
    /// The pane in the tree this content belongs to.
    pub id: PaneId,
    /// The header text, such as `pi · api` or the shell's working directory.
    pub title: SharedString,
    /// The pane's role; it picks the header icon ([`pane_kind_icon`]) when [`PaneView::icon`] is not set.
    pub kind: Option<PaneKind>,
    /// The header icon, overriding the one for [`PaneView::kind`].
    pub icon: Option<IconName>,
    accessories: Option<AnyElement>,
    header: Option<AnyElement>,
    content: AnyElement,
}

impl PaneView {
    /// Content for pane `id`, with no role and no icon.
    pub fn new(id: PaneId, title: impl Into<SharedString>, content: impl IntoElement) -> Self {
        Self {
            id,
            title: title.into(),
            kind: None,
            icon: None,
            accessories: None,
            header: None,
            content: content.into_any_element(),
        }
    }

    /// Set the pane's role, which picks its header icon unless [`PaneView::icon`] is set.
    pub fn kind(mut self, kind: PaneKind) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Show `icon` before the title, instead of the icon for the pane's [`PaneView::kind`]. It is also the icon
    /// on the chip that follows the pointer while the pane is dragged.
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Draw `accessories` in the header between the title and the zoom and close buttons, such as the pane's
    /// branch and links to its repo. They are not part of the header's drag handle.
    pub fn accessories(mut self, accessories: impl IntoElement) -> Self {
        self.accessories = Some(accessories.into_any_element());
        self
    }

    /// Draw `header` in the header row in place of the title (the icon stays as the drag handle), such as a
    /// browser's navigation buttons and address field, so the pane needs no toolbar row of its own. The title is
    /// still what a dragged pane shows.
    pub fn header(mut self, header: impl IntoElement) -> Self {
        self.header = Some(header.into_any_element());
        self
    }
}

type PaneHandler = Rc<dyn Fn(PaneId, &mut Window, &mut App)>;
type ResizeHandler = Rc<dyn Fn(SplitId, f32, &mut Window, &mut App)>;
type DropPaneHandler = Rc<dyn Fn(PaneId, PaneId, DropEdge, &mut Window, &mut App)>;
type DropTabHandler = Rc<dyn Fn(&DraggedTab, PaneId, DropEdge, &mut Window, &mut App)>;
type DropAgentHandler = Rc<dyn Fn(&DraggedAgent, PaneId, DropEdge, &mut Window, &mut App)>;

/// Which drops a [`SplitView`] takes and at which edge they land. It is the one owner of those rules: prepaint asks
/// it for the drop target, the previewed layout and the panes that show they can take the drag, and the release
/// listener asks it again and delivers through it, so what the preview shows and what the drop does cannot differ.
#[derive(Clone)]
struct DropRules {
    tree: Rc<PaneTree>,
    /// The tab the view shows, which cannot be dropped on itself.
    own_tab: Option<u64>,
    on_drop_pane: Option<DropPaneHandler>,
    on_drop_tab: Option<DropTabHandler>,
    on_drop_agent: Option<DropAgentHandler>,
}

impl DropRules {
    /// Whether pane headers drag and panes take a dropped [`DraggedPane`].
    fn takes_panes(&self) -> bool {
        self.on_drop_pane.is_some()
    }

    /// Whether panes take a dropped [`DraggedTab`].
    fn takes_tabs(&self) -> bool {
        self.on_drop_tab.is_some()
    }

    /// Whether panes take a dropped [`DraggedAgent`].
    fn takes_agents(&self) -> bool {
        self.on_drop_agent.is_some()
    }

    /// Whether a drop of `dragged` on pane `target` would be taken: never a pane on itself or the view's own tab.
    fn accepts(&self, dragged: &Dragged, target: PaneId) -> bool {
        match dragged {
            Dragged::Pane(pane) => self.takes_panes() && pane.pane != target,
            Dragged::Tab(tab) => self.takes_tabs() && Some(tab.id) != self.own_tab,
            Dragged::Agent(_) => self.takes_agents(),
        }
    }

    /// The edge a drop of `dragged` with the pointer at (`x`, `y`) over pane `target`, laid out at `rect`, lands at,
    /// or `None` when `target` would not take it.
    fn resolve(
        &self,
        dragged: &Dragged,
        target: PaneId,
        rect: Rect,
        x: f32,
        y: f32,
    ) -> Option<DropEdge> {
        self.accepts(dragged, target).then(|| {
            self.tree
                .effective_drop_edge(dragged.pane(), DropEdge::at(rect, x, y))
        })
    }

    /// Hand a drop of `dragged` at `edge` of `target` to its handler; true when one took it.
    fn deliver(
        &self,
        dragged: &Dragged,
        target: PaneId,
        edge: DropEdge,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if !self.accepts(dragged, target) {
            return false;
        }
        match dragged {
            Dragged::Pane(pane) => match &self.on_drop_pane {
                Some(handler) => handler(pane.pane, target, edge, window, cx),
                None => return false,
            },
            Dragged::Tab(tab) => match &self.on_drop_tab {
                Some(handler) => handler(tab, target, edge, window, cx),
                None => return false,
            },
            Dragged::Agent(agent) => match &self.on_drop_agent {
                Some(handler) => handler(agent, target, edge, window, cx),
                None => return false,
            },
        }
        true
    }
}

/// What [`SplitView::pane_frame`] draws for one pane.
struct PaneFrame {
    /// Where the frame is drawn now (it glides).
    pane: PaneRect,
    /// The layout's rectangle, which the content is sized to so it lays out once instead of on every glide frame
    /// (a terminal would otherwise resize its PTY each frame).
    target: Rect,
    /// Whether the pane plays its enter animation.
    enter: bool,
    view: Option<PaneView>,
    /// Whether the tree has a zoomed pane, for the zoom button's state.
    zoomed: bool,
    /// Whether this pane is the one being dragged.
    dimmed: bool,
    /// Whether what is being dragged would be taken by this pane.
    droppable: bool,
}

/// Draws a [`PaneTree`] filling its own bounds (by default the whole parent).
///
/// The view keeps no layout state: it takes a copy of the tree each frame, reports what the user does through
/// the callbacks, and the app applies that to its tree (for example [`PaneTree::set_split_ratio`] in
/// [`SplitView::on_resize`]) and re-renders. Panes of the tree with no [`PaneView`] are drawn empty, and
/// [`PaneView`]s of panes that are not visible (another pane is zoomed) are dropped. The `id` must be stable
/// across frames, as an in-progress divider drag is kept under it.
///
/// The view paints no background of its own: the panes float on whatever is behind it (the window's chrome).
///
/// With [`SplitView::on_drop_pane`], a pane's header (its icon and title; not its accessories or buttons) drags a
/// [`DraggedPane`]. While one is over a pane that takes it, the half (or, in the middle, the whole) of the pane
/// the drop would take is outlined, with what the drop does ([`DropEdge::label`]); the dragged pane is dimmed. The edge is
/// [`DropEdge::at`] the pane's rectangle (header included, in window coordinates) and the pointer's position when
/// the button is released. Drops are taken before the pane's content sees the release, so content such as a
/// terminal cannot swallow them; a pane is never a drop target for itself.
pub struct SplitView {
    id: ElementId,
    tree: Rc<PaneTree>,
    panes: Vec<PaneView>,
    divider_thickness: Pixels,
    style: StyleRefinement,
    on_focus: Option<PaneHandler>,
    on_zoom: Option<PaneHandler>,
    on_close: Option<PaneHandler>,
    on_resize: Option<ResizeHandler>,
    drops: DropRules,
}

impl SplitView {
    /// A view of `tree` showing `panes`, with [`Theme::DIVIDER_THICKNESS`] dividers.
    pub fn new(id: impl Into<ElementId>, tree: &PaneTree, panes: Vec<PaneView>) -> Self {
        let tree = Rc::new(tree.clone());
        Self {
            id: id.into(),
            tree: tree.clone(),
            panes,
            divider_thickness: Theme::DIVIDER_THICKNESS,
            style: StyleRefinement::default(),
            on_focus: None,
            on_zoom: None,
            on_close: None,
            on_resize: None,
            drops: DropRules {
                tree,
                own_tab: None,
                on_drop_pane: None,
                on_drop_tab: None,
                on_drop_agent: None,
            },
        }
        .size_full()
    }

    /// Set the gap between split panes, where the divider is drawn and grabbed.
    pub fn divider_thickness(mut self, thickness: Pixels) -> Self {
        self.divider_thickness = thickness;
        self
    }

    /// Called with a pane when the mouse is pressed anywhere in it, before the pane's content sees the press.
    pub fn on_focus(mut self, handler: impl Fn(PaneId, &mut Window, &mut App) + 'static) -> Self {
        self.on_focus = Some(Rc::new(handler));
        self
    }

    /// Show a zoom toggle in each header, calling `handler` with its pane when clicked.
    pub fn on_zoom(mut self, handler: impl Fn(PaneId, &mut Window, &mut App) + 'static) -> Self {
        self.on_zoom = Some(Rc::new(handler));
        self
    }

    /// Show a close button in each header, calling `handler` with its pane when clicked.
    pub fn on_close(mut self, handler: impl Fn(PaneId, &mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(handler));
        self
    }

    /// Called while a divider is dragged with its split and the ratio from [`DividerRect::ratio_at`]; pass them to
    /// [`PaneTree::set_split_ratio`]. Without it, dividers do not move.
    pub fn on_resize(
        mut self,
        handler: impl Fn(SplitId, f32, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_resize = Some(Rc::new(handler));
        self
    }

    /// Make pane headers draggable, and call `handler` with the dragged pane, the pane it was dropped on (never
    /// the same) and the [`DropEdge`] under the pointer; pass them to [`PaneTree::drop_pane`]. Without it,
    /// headers do not drag and panes take no [`DraggedPane`].
    pub fn on_drop_pane(
        mut self,
        handler: impl Fn(PaneId, PaneId, DropEdge, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.drops.on_drop_pane = Some(Rc::new(handler));
        self
    }

    /// Let panes take a [`DraggedTab`], calling `handler` with it, the pane it was dropped on and the
    /// [`DropEdge`] under the pointer (a middle drop counts as the right side, as a tab joins beside a pane and
    /// never swaps with one). The tab with id `own_tab`, the one this view shows, is not accepted. Without it,
    /// panes take no tabs.
    pub fn on_drop_tab(
        mut self,
        own_tab: u64,
        handler: impl Fn(&DraggedTab, PaneId, DropEdge, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.drops.own_tab = Some(own_tab);
        self.drops.on_drop_tab = Some(Rc::new(handler));
        self
    }

    /// Let panes take a [`DraggedAgent`] dragged from a tab's Deck, calling `handler` with it,
    /// the pane it was dropped on and the [`DropEdge`] under the pointer (a middle drop counts as
    /// the right side so the agent pins into a split beside the target pane).
    pub fn on_drop_agent(
        mut self,
        handler: impl Fn(&DraggedAgent, PaneId, DropEdge, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.drops.on_drop_agent = Some(Rc::new(handler));
        self
    }

    /// The frame of one pane: header strip over its content, outlined in the focus colour when focused, dimmed
    /// while it is being dragged, outlined in the accent while it would take what is dragged.
    fn pane_frame(&self, frame: PaneFrame, state: &SharedState, theme: &Theme) -> AnyElement {
        let PaneFrame {
            pane,
            target,
            enter,
            view,
            zoomed,
            dimmed,
            droppable,
        } = frame;
        let id = pane.id;
        let focused = pane.focused;
        let kind_label = view
            .as_ref()
            .and_then(|view| view.kind)
            .map(PaneKind::label);
        let (title, icon, accessories, header_content, content) = match view {
            Some(view) => (
                view.title,
                view.icon.or(view.kind.map(pane_kind_icon)),
                view.accessories,
                view.header,
                view.content,
            ),
            None => (
                SharedString::default(),
                None,
                None,
                None,
                div().into_any_element(),
            ),
        };
        let custom_header = header_content.is_some();
        let icon = icon.unwrap_or(IconName::Layers);
        let zoom = self.on_zoom.clone().map(|on_zoom| {
            Button::new(("pane-zoom", id.0), "")
                .icon(if zoomed {
                    IconName::Minimize
                } else {
                    IconName::Maximize
                })
                .tooltip_with_keys(
                    if zoomed { "Restore split" } else { "Zoom pane" },
                    Some("⌘⇧Z"),
                )
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Compact)
                .selected(zoomed)
                .on_click(move |_, window, cx| on_zoom(id, window, cx))
        });
        let close = self.on_close.clone().map(|on_close| {
            Button::new(("pane-close", id.0), "")
                .icon(IconName::Close)
                .tooltip_with_keys("Close pane", Some("⌘W"))
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Compact)
                .on_click(move |_, window, cx| on_close(id, window, cx))
        });
        let pane_count = self.tree.panes().len();
        let show_header = pane_header_shown(pane_count, custom_header);
        let header_height = pane_header_height(pane_count, custom_header);
        let split = pane_count > 1;
        let group = SharedString::from(format!("pane-frame-{}", id.0));
        let mut handle = div()
            .id(("pane-handle", id.0))
            .flex()
            .when(custom_header, |handle| {
                handle.flex_none().pr(Theme::SPACE_1)
            })
            .when(!custom_header, |handle| handle.flex_1().min_w_0())
            .h_full()
            .items_center()
            .gap(Theme::SPACE_1 + px(2.0))
            .pl(Theme::SPACE_2)
            .child(
                Icon::new(icon)
                    .size(if custom_header {
                        IconSize::Sm
                    } else {
                        IconSize::Xs
                    })
                    .color(if focused && split {
                        theme.accent
                    } else {
                        theme.text_subtle
                    }),
            )
            .when(!custom_header, |handle| {
                handle.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(Theme::TEXT_SM)
                        .font_weight(if focused {
                            FontWeight::MEDIUM
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if focused {
                            theme.text
                        } else {
                            theme.text_muted
                        })
                        .child(title.clone()),
                )
            });
        if self.drops.takes_panes() {
            let dragged = DraggedPane {
                pane: id,
                title: if title.is_empty() {
                    SharedString::from("Pane")
                } else {
                    title
                },
                icon,
                detail: match kind_label {
                    Some(kind) => format!("Pane · {kind}").into(),
                    None => SharedString::from("Pane"),
                },
            };
            handle = handle.on_drag(dragged, |pane, _, _, cx| {
                cx.new(|_| {
                    DragPreview::new(pane.icon, pane.title.clone()).detail(pane.detail.clone())
                })
            });
        }
        // The pane's own buttons stay out of the way until the pointer is over the pane (or the pane is zoomed,
        // so the way back is always in sight).
        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(Theme::SPACE_0_5)
            .pl(Theme::SPACE_1)
            .pr(Theme::SPACE_1)
            .children(accessories)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(Theme::SPACE_0_5)
                    .when(!zoomed && !custom_header, |buttons| {
                        buttons
                            .opacity(0.0)
                            .group_hover(group.clone(), |style| style.opacity(1.0))
                    })
                    .children(zoom)
                    .children(close),
            );
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .h(header_height)
            .when(custom_header, |header| {
                header.border_b_1().border_color(theme.border_subtle)
            })
            .child(handle)
            .children(header_content.map(|content| {
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .occlude()
                    .child(content)
            }))
            .child(actions);
        let header_height: f32 = header_height.into();
        let veiled = split && !focused && !zoomed;
        let frame = div()
            .group(group)
            .flex()
            .flex_col()
            .w(px(pane.rect.width))
            .h(px(pane.rect.height))
            .rounded(Theme::RADIUS_LG)
            .border_1()
            // While something that a drop here would take is dragged, every such pane shows it can take it.
            .border_color(if droppable {
                theme.accent_edge()
            } else {
                theme.border_subtle
            })
            .bg(theme.surface)
            .overflow_hidden()
            .when(show_header, |frame| frame.child(header))
            .child(
                div().relative().flex_1().min_h_0().overflow_hidden().child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(px((target.width - FRAME_BORDER_PX).max(0.0)))
                        .h(px(
                            (target.height - header_height - FRAME_BORDER_PX).max(0.0)
                        ))
                        .child(content),
                ),
            );
        let frame = self.track_drags(frame, state);
        let base_opacity = if dimmed { 0.5 } else { 1.0 };
        let outer = div()
            .relative()
            .w(px(pane.rect.width))
            .h(px(pane.rect.height))
            .child(frame)
            // An unfocused pane of a split is veiled, header and all, so the focused one stands out. The veil takes
            // no mouse events, so a click or a hover still reaches the pane under it.
            .when(veiled, |outer| {
                outer.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .rounded(Theme::RADIUS_LG)
                        .bg(theme.chrome.alpha(UNFOCUSED_VEIL_ALPHA)),
                )
            });
        if !enter {
            return outer.opacity(base_opacity).into_any_element();
        }
        // A pane that is new to the view fades up once (a split). Only opacity changes, so the hitboxes always
        // match what is drawn and the content takes input from the first frame. The caller keeps `enter` set
        // until the pane leaves the layout, so the animation state is not dropped mid-flight. Under reduced motion
        // GPUI draws the end state at once.
        outer
            .with_animation(
                ("pane-enter", id.0),
                spring_animation(SPRING_BOUNCY),
                move |outer, value| outer.opacity(base_opacity * opacity_for(value)),
            )
            .into_any_element()
    }

    /// Record in `state` what is being dragged, for the drop preview, the dimmed pane and the drop itself. GPUI
    /// gives the dragged value only to element listeners, so each pane frame listens; the first to see a move
    /// records it.
    fn track_drags(&self, mut frame: Div, state: &SharedState) -> Div {
        if self.drops.takes_panes() {
            let state = state.clone();
            frame = frame.on_drag_move::<DraggedPane>(move |event, window, cx| {
                if let Some(pane) = event.dragged_item().downcast_ref::<DraggedPane>() {
                    state.note_drag(|| Dragged::Pane(pane.clone()), window, cx);
                }
            });
        }
        if self.drops.takes_tabs() {
            let state = state.clone();
            frame = frame.on_drag_move::<DraggedTab>(move |event, window, cx| {
                if let Some(tab) = event.dragged_item().downcast_ref::<DraggedTab>() {
                    state.note_drag(|| Dragged::Tab(tab.clone()), window, cx);
                }
            });
        }
        if self.drops.takes_agents() {
            let state = state.clone();
            frame = frame.on_drag_move::<DraggedAgent>(move |event, window, cx| {
                if let Some(agent) = event.dragged_item().downcast_ref::<DraggedAgent>() {
                    state.note_drag(|| Dragged::Agent(agent.clone()), window, cx);
                }
            });
        }
        frame
    }
}

/// The card filling the space a drop would take: what is coming (its icon, title and what it is) and what the drop
/// does there. Small spaces show just the icon. It fades in; `rect` is where its glide currently is.
fn drop_preview(rect: Rect, edge: DropEdge, dragged: &Dragged, theme: &Theme) -> AnyElement {
    let (icon, title, detail) = match dragged {
        Dragged::Pane(pane) => (pane.icon, pane.title.clone(), pane.detail.clone()),
        Dragged::Tab(tab) => (tab.icon, tab.title.clone(), tab.detail.clone()),
        Dragged::Agent(agent) => (
            IconName::Sparkles,
            agent.title.clone(),
            agent.detail.clone(),
        ),
    };
    let roomy = rect.width >= CARD_TEXT_MIN_WIDTH && rect.height >= CARD_TEXT_MIN_HEIGHT;
    let tile = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(44.0))
        .rounded(Theme::RADIUS_LG)
        .bg(theme.accent_wash())
        .border_1()
        .border_color(theme.accent_edge())
        .child(Icon::new(icon).size(IconSize::Md).color(theme.accent));
    let text = roomy.then(|| {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(2.0))
            .max_w(px((rect.width - 32.0).max(0.0)))
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_size(Theme::TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(title),
            )
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_size(Theme::TEXT_XS)
                    .text_color(theme.text_muted)
                    .child(format!("{} · {detail}", edge.label())),
            )
    });
    let preview = div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(Theme::SPACE_2)
        .w(px(rect.width))
        .h(px(rect.height))
        .overflow_hidden()
        .rounded(Theme::RADIUS_LG)
        .border_2()
        .border_color(theme.accent)
        .bg(theme.overlay.opacity(0.92))
        .shadow(vec![
            Theme::inset_glow(theme.accent_glow(), 2.8),
            Theme::glow(theme.accent_glow(), 1.8),
        ])
        .child(tile)
        .children(text);
    preview
        .with_animation("drop-preview", enter_animation(MICRO), |preview, delta| {
            preview.opacity(opacity_for(delta))
        })
        .into_any_element()
}

/// The smallest landing space that has room for the card's title and detail lines, not only its icon.
const CARD_TEXT_MIN_WIDTH: f32 = 150.0;
const CARD_TEXT_MIN_HEIGHT: f32 = 110.0;

impl Styled for SplitView {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

fn to_bounds(rect: Rect) -> Bounds<Pixels> {
    Bounds::new(
        point(px(rect.x), px(rect.y)),
        size(px(rect.width), px(rect.height)),
    )
}

/// What is being dragged over the view.
#[derive(Debug, Clone)]
enum Dragged {
    Pane(DraggedPane),
    Tab(DraggedTab),
    Agent(DraggedAgent),
}

impl Dragged {
    /// The pane being dragged (of this view's tree or another's), or `None` for a tab or agent.
    fn pane(&self) -> Option<PaneId> {
        match self {
            Self::Pane(pane) => Some(pane.pane),
            Self::Tab(_) | Self::Agent(_) => None,
        }
    }
}

/// What the view keeps across frames under its id.
#[derive(Default)]
struct ViewState {
    /// The divider being dragged; set and cleared by the divider's mouse listeners.
    divider: Cell<Option<SplitId>>,
    /// Where on the dragged divider it was grabbed (the pointer less the divider's centre), so the divider keeps
    /// that offset under the pointer instead of jumping to centre on it.
    grab: Cell<(f32, f32)>,
    /// What is being dragged over the view, once a move has been seen during the drag; recorded by the panes'
    /// drag-move listeners and taken by the drop.
    dragged: RefCell<Option<Dragged>>,
    /// The animation state, advanced once a frame in prepaint and paint. No listener touches it.
    motion: RefCell<Motion>,
}

/// Where everything the view animates is this frame.
#[derive(Default)]
struct Motion {
    /// Where each pane is drawn now; it glides to the layout's rectangle.
    panes: HashMap<PaneId, Glide>,
    /// Where each divider is drawn now, gliding along with the panes beside it.
    dividers: HashMap<SplitId, Glide>,
    /// The bounds the view had last frame; a change (the window resizing) snaps instead of gliding.
    bounds: Option<Rect>,
    /// When the last frame was prepared, for the spring time step.
    clock: Option<Instant>,
    /// The travelling focus ring.
    focus: FocusTravel,
    /// The dividers whose highlight is shown or fading out, each with its strength (a spring from 0 to 1).
    highlights: HashMap<SplitId, SpringState>,
    /// Which panes are new to the view and play their enter animation.
    enter: EnterTracker,
    /// The drop preview's rectangle, gliding between edges and panes while a drag is over a pane.
    preview: Option<Glide>,
}

/// The focus ring's journey: from the pane that had focus to the pane that has it, `t` going 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FocusTravel {
    from: Option<PaneId>,
    to: Option<PaneId>,
    t: SpringState,
}

impl Default for FocusTravel {
    fn default() -> Self {
        Self {
            from: None,
            to: None,
            t: at_rest(1.0),
        }
    }
}

impl FocusTravel {
    /// Follow the focus to `focused`. Focus moving from one pane to another starts the ring travelling between them
    /// (unless motion is `reduced`); gaining or losing focus shows the ring in place at once.
    fn retarget(&mut self, focused: Option<PaneId>, reduced: bool) {
        if self.to == focused {
            return;
        }
        self.from = self.to;
        self.to = focused;
        let travels = self.from.is_some() && focused.is_some() && !reduced;
        self.t = at_rest(if travels { 0.0 } else { 1.0 });
    }

    /// Advance the travel by `dt` seconds (to its end at once when `reduced`); true while it is still moving.
    fn advance(&mut self, dt: f32, reduced: bool) -> bool {
        settle_toward(
            &TRAVEL_SPRING,
            &mut self.t,
            1.0,
            dt,
            TRAVEL_EPSILON,
            reduced,
        )
    }

    /// How far along the journey the ring is: 0 at the old pane, 1 at the new one, a little past 1 in the settle.
    fn progress(&self) -> f32 {
        self.t.position
    }
}

/// Which panes play their enter animation: those that appear after the view's first frame. Panes present then (app
/// start, a switch back to a tab) and panes hidden then shown again by zoom do not.
#[derive(Debug, Default)]
struct EnterTracker {
    /// Whether a first frame has been seen.
    primed: bool,
    /// Every pane the view has seen in the tree, including ones hidden by zoom.
    seen: HashSet<PaneId>,
    /// Panes that appeared after the first frame and are still visible.
    entering: HashSet<PaneId>,
}

impl EnterTracker {
    /// Note this frame's panes: `all` in the tree (including ones hidden by zoom) and the `visible` ones. A pane
    /// stays entering while it is visible, so its animation state is not dropped mid-flight.
    fn update(&mut self, all: &[PaneId], visible: &[PaneId]) {
        let primed = std::mem::replace(&mut self.primed, true);
        for pane in all {
            if self.seen.insert(*pane) && primed {
                self.entering.insert(*pane);
            }
        }
        self.seen.retain(|pane| all.contains(pane));
        self.entering.retain(|pane| visible.contains(pane));
    }

    /// Whether `pane` plays (or has played) its enter animation.
    fn is_entering(&self, pane: PaneId) -> bool {
        self.entering.contains(&pane)
    }
}

impl ViewState {
    /// Record the drag in progress (built by `dragged`) unless one is recorded already, and show the grabbing
    /// cursor for it.
    fn note_drag(&self, dragged: impl FnOnce() -> Dragged, window: &mut Window, cx: &mut App) {
        {
            let mut slot = self.dragged.borrow_mut();
            if slot.is_none() {
                *slot = Some(dragged());
            }
        }
        if cx.active_drag_cursor_style() != Some(CursorStyle::ClosedHand) {
            cx.set_active_drag_cursor_style(CursorStyle::ClosedHand, window);
        }
    }
}

type SharedState = Rc<ViewState>;

/// A laid-out pane, ready to paint.
struct PreparedPane {
    /// Under the content: the press that focuses the pane.
    hitbox: Hitbox,
    /// Over the content: whether a drop would land on this pane rather than on something above it.
    drop_hitbox: Hitbox,
    element: AnyElement,
    id: PaneId,
    rect: Rect,
}

/// A laid-out divider, ready to paint.
struct PreparedDivider {
    divider: DividerRect,
    bounds: Bounds<Pixels>,
    hitbox: Hitbox,
}

/// The drop preview over the pane under the pointer.
struct PreparedPreview {
    pane: PaneId,
    element: AnyElement,
}

/// What [`SplitView`] computes in prepaint for paint; only GPUI uses it.
#[doc(hidden)]
pub struct SplitViewPrepaint {
    panes: Vec<PreparedPane>,
    dividers: Vec<PreparedDivider>,
    preview: Option<PreparedPreview>,
    /// The focus ring's rectangle and glow, while a pane has focus.
    ring: Option<(Rect, f32)>,
    /// Seconds since the last frame, for springs advanced in paint.
    dt: f32,
    state: SharedState,
    theme: Theme,
    reduced_motion: bool,
}

impl Element for SplitView {
    type RequestLayoutState = ();
    type PrepaintState = SplitViewPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let theme = Theme::of(cx);
        let reduced_motion = MotionSettings::is_reduced(cx);
        let state = window.with_optional_element_state::<SharedState, _>(id, |state, _| {
            let state = state.flatten().unwrap_or_default();
            (state.clone(), Some(state))
        });
        if !cx.has_active_drag() {
            // The drag ended somewhere the view did not see (another window, a cancelled drag).
            state.dragged.borrow_mut().take();
        }
        let dragged = state.dragged.borrow().clone();
        let dimmed_pane = dragged.as_ref().and_then(Dragged::pane);

        let view_rect = Rect::new(
            bounds.origin.x.into(),
            bounds.origin.y.into(),
            bounds.size.width.into(),
            bounds.size.height.into(),
        );
        let divider_thickness: f32 = self.divider_thickness.into();
        let layout = self.tree.layout(view_rect, divider_thickness);

        // What a drop under the pointer would do. It is judged on the real layout, never on the preview, so the
        // panes making room cannot move the target out from under the pointer.
        let mouse = window.mouse_position();
        let drop_at = dragged.as_ref().and_then(|dragged| {
            layout.panes.iter().find_map(|pane| {
                if !to_bounds(pane.rect).contains(&mouse) {
                    return None;
                }
                let edge = self.drops.resolve(
                    dragged,
                    pane.id,
                    pane.rect,
                    mouse.x.into(),
                    mouse.y.into(),
                )?;
                Some((pane.id, pane.rect, edge))
            })
        });
        // While it is held there, the panes glide to the layout the drop would make, and the space it opens shows
        // what is coming.
        let landing = dragged
            .as_ref()
            .zip(drop_at)
            .and_then(|(dragged, (target, _, edge))| {
                self.tree
                    .drop_preview(dragged.pane(), target, edge, view_rect, divider_thickness)
            });
        let goal = landing.as_ref().map_or(&layout, |preview| &preview.layout);

        let mut guard = state.motion.borrow_mut();
        let motion = &mut *guard;

        // Springs advance by the real time between frames. Layout snaps instead of gliding when motion is
        // reduced, while a divider is dragged (the panes must follow the pointer) and when the view itself
        // changed size (a window resize is not a layout change).
        let now = cx.background_executor().now();
        let dt = frame_step(motion.clock.replace(now), now);
        let resized = motion.bounds.replace(view_rect) != Some(view_rect);
        let snap = reduced_motion || resized || state.divider.get().is_some();
        let mut moving = false;

        motion
            .panes
            .retain(|id, _| layout.panes.iter().any(|pane| pane.id == *id));
        let animated_panes: Vec<PaneRect> = layout
            .panes
            .iter()
            .map(|pane| {
                let glide = motion
                    .panes
                    .entry(pane.id)
                    .or_insert_with(|| Glide::at(pane.rect));
                let to = goal.pane(pane.id).unwrap_or(pane.rect);
                moving |= glide.step(&LAYOUT_SPRING, to, dt, snap);
                PaneRect {
                    rect: glide.rect(),
                    ..*pane
                }
            })
            .collect();
        motion
            .dividers
            .retain(|id, _| goal.dividers.iter().any(|divider| divider.split_id == *id));
        let animated_dividers: Vec<DividerRect> = goal
            .dividers
            .iter()
            .map(|divider| {
                let glide = motion
                    .dividers
                    .entry(divider.split_id)
                    .or_insert_with(|| Glide::at(divider.rect));
                moving |= glide.step(&LAYOUT_SPRING, divider.rect, dt, snap);
                DividerRect {
                    rect: glide.rect(),
                    ..*divider
                }
            })
            .collect();

        // The focus ring travels from the previously focused pane to the newly focused one, following both
        // panes' live rectangles.
        let focused = animated_panes.iter().find(|pane| pane.focused);
        motion
            .focus
            .retarget(focused.map(|pane| pane.id), reduced_motion);
        moving |= motion.focus.advance(dt, reduced_motion);
        // A lone pane needs no ring to say it has the focus.
        let ring = focused.filter(|_| animated_panes.len() > 1).map(|pane| {
            let from = motion
                .focus
                .from
                .and_then(|from| animated_panes.iter().find(|pane| pane.id == from))
                .map_or(pane.rect, |from| from.rect);
            let t = motion.focus.progress();
            (ring_rect(from, pane.rect, t), ring_glow(t))
        });

        let visible: Vec<PaneId> = animated_panes.iter().map(|pane| pane.id).collect();
        motion.enter.update(&self.tree.panes(), &visible);
        let entering: Vec<bool> = visible
            .iter()
            .map(|pane| motion.enter.is_entering(*pane))
            .collect();
        // Released before the panes' content is prepared, so nothing it runs can find the state borrowed.
        drop(guard);

        let zoomed = self.tree.is_zoomed();
        let mut views: HashMap<PaneId, PaneView> =
            self.panes.drain(..).map(|view| (view.id, view)).collect();

        let mut panes = Vec::with_capacity(animated_panes.len());
        for (pane, enter) in animated_panes.iter().zip(entering) {
            let pane_bounds = to_bounds(pane.rect);
            // Inserted before the pane's content, so content hitboxes stay on top of it.
            let hitbox = window.insert_hitbox(pane_bounds, HitboxBehavior::Normal);
            let target = layout.pane(pane.id).unwrap_or(pane.rect);
            let mut element = self.pane_frame(
                PaneFrame {
                    pane: *pane,
                    target,
                    enter,
                    view: views.remove(&pane.id),
                    zoomed,
                    dimmed: dimmed_pane == Some(pane.id),
                    droppable: dragged
                        .as_ref()
                        .is_some_and(|dragged| self.drops.accepts(dragged, pane.id)),
                },
                &state,
                &theme,
            );
            element.prepaint_as_root(
                pane_bounds.origin,
                pane_bounds.size.map(AvailableSpace::Definite),
                window,
                cx,
            );
            // Inserted after the content, so nothing the content draws (even an occluding element) hides a drop on
            // the pane, while overlays drawn later over the pane still do. It is `Normal`, so it takes nothing from
            // the content's own hover and clicks.
            // At the pane's real place rather than where it glides to, so a drop lands on what the preview
            // was judged on.
            let drop_hitbox = window.insert_hitbox(to_bounds(target), HitboxBehavior::Normal);
            panes.push(PreparedPane {
                hitbox,
                drop_hitbox,
                element,
                id: pane.id,
                rect: target,
            });
        }

        let preview = dragged
            .as_ref()
            .zip(drop_at)
            .map(|(dragged, (pane, rect, edge))| {
                // Where the dragged thing lands in the previewed layout, or (if that could not be worked out) the
                // half of the pane it would take.
                let to = landing
                    .as_ref()
                    .map_or_else(|| edge.preview(rect), |preview| preview.landing);
                let rect = {
                    let mut motion = state.motion.borrow_mut();
                    // A new preview grows out of the pane it is over.
                    let glide = motion.preview.get_or_insert_with(|| Glide::at(rect));
                    moving |= glide.step(&TRAVEL_SPRING, to, dt, reduced_motion);
                    glide.rect()
                };
                let area = to_bounds(rect);
                let mut element = drop_preview(rect, edge, dragged, &theme);
                element.prepaint_as_root(
                    area.origin,
                    area.size.map(AvailableSpace::Definite),
                    window,
                    cx,
                );
                PreparedPreview { pane, element }
            });
        if preview.is_none() {
            state.motion.borrow_mut().preview.take();
        }

        let dividers = animated_dividers
            .iter()
            .map(|divider| {
                let bounds = to_bounds(divider.rect);
                let slop = Theme::DIVIDER_GRAB_SLOP;
                let grab = match divider.axis {
                    SplitAxis::Horizontal => Edges {
                        left: slop,
                        right: slop,
                        ..Edges::default()
                    },
                    SplitAxis::Vertical => Edges {
                        top: slop,
                        bottom: slop,
                        ..Edges::default()
                    },
                };
                let hitbox = window.insert_hitbox(bounds.extend(grab), HitboxBehavior::Normal);
                PreparedDivider {
                    divider: *divider,
                    bounds,
                    hitbox,
                }
            })
            .collect();

        if moving {
            window.request_animation_frame();
        }

        SplitViewPrepaint {
            panes,
            dividers,
            preview,
            ring,
            dt,
            state,
            theme,
            reduced_motion,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let theme = prepaint.theme;

        if self.drops.takes_panes() || self.drops.takes_tabs() || self.drops.takes_agents() {
            // Registered before the panes' content and run in the capture phase, so a drop is taken before
            // anything inside a pane (a terminal ending a selection) can stop the release from propagating.
            let targets: Vec<(PaneId, Rect, Hitbox)> = prepaint
                .panes
                .iter()
                .map(|pane| (pane.id, pane.rect, pane.drop_hitbox.clone()))
                .collect();
            let state = prepaint.state.clone();
            let drops = self.drops.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let Some(dragged) = state.dragged.borrow_mut().take() else {
                    return;
                };
                if !cx.has_active_drag() {
                    return;
                }
                let Some((target, rect, _)) = targets
                    .iter()
                    .find(|(_, _, hitbox)| hitbox.is_hovered(window))
                else {
                    return;
                };
                let (x, y) = (event.position.x.into(), event.position.y.into());
                let Some(edge) = drops.resolve(&dragged, *target, *rect, x, y) else {
                    return;
                };
                if drops.deliver(&dragged, *target, edge, window, cx) {
                    window.refresh();
                    cx.stop_propagation();
                }
            });
        }

        for pane in &mut prepaint.panes {
            pane.element.paint(window, cx);
        }
        if let Some(preview) = &mut prepaint.preview
            && prepaint
                .panes
                .iter()
                .any(|pane| pane.id == preview.pane && pane.drop_hitbox.is_hovered(window))
        {
            preview.element.paint(window, cx);
        }
        if let Some((rect, glow)) = prepaint.ring {
            paint_focus_ring(window, to_bounds(rect), glow, &theme);
        }

        if let Some(on_focus) = self.on_focus.clone() {
            let panes: Vec<(PaneId, Hitbox)> = prepaint
                .panes
                .iter()
                .map(|pane| (pane.id, pane.hitbox.clone()))
                .collect();
            window.on_mouse_event(move |_: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                if let Some((id, _)) = panes.iter().find(|(_, hitbox)| hitbox.is_hovered(window)) {
                    on_focus(*id, window, cx);
                }
            });
        }

        // Without a resize handler the dividers are plain gaps.
        let Some(on_resize) = self.on_resize.clone() else {
            return;
        };

        let dragging = prepaint.state.divider.get();
        let mut active = None;
        let mut hovered_at_paint = Vec::with_capacity(prepaint.dividers.len());
        for divider in &prepaint.dividers {
            let hovered = divider.hitbox.is_hovered(window);
            hovered_at_paint.push(hovered);
            let cursor = match divider.divider.axis {
                SplitAxis::Horizontal => CursorStyle::ResizeLeftRight,
                SplitAxis::Vertical => CursorStyle::ResizeUpDown,
            };
            window.set_cursor_style(cursor, &divider.hitbox);
            if dragging == Some(divider.divider.split_id) {
                // A fast drag leaves the divider's hitbox behind; keep the resize cursor for the whole window.
                window.set_window_cursor_style(cursor);
            }
            if (hovered || dragging == Some(divider.divider.split_id)) && active.is_none() {
                active = Some(divider.divider.split_id);
            }
        }

        // Each divider's highlight is its own spring: it grows and brightens while the pointer is on the divider
        // and eases out from wherever it got to when the pointer leaves, so a quick pass never flickers and
        // moving between dividers cross-fades.
        let mut motion = prepaint.state.motion.borrow_mut();
        let highlights = &mut motion.highlights;
        let mut animating = false;
        for divider in &prepaint.dividers {
            let split = divider.divider.split_id;
            let goal = if active == Some(split) { 1.0 } else { 0.0 };
            if goal == 0.0 && !highlights.contains_key(&split) {
                continue;
            }
            let strength = highlights.entry(split).or_default();
            animating |= settle_toward(
                &HIGHLIGHT_SPRING,
                strength,
                goal,
                prepaint.dt,
                HIGHLIGHT_EPSILON,
                prepaint.reduced_motion,
            );
            let strength = *strength;
            if strength.position > 0.0 {
                let amount = strength.position.clamp(0.0, 1.0);
                // A soft halo around the line while it is grabbed, then the line itself.
                if dragging == Some(split) {
                    window.paint_quad(
                        fill(
                            divider_line(divider, highlight_thickness(strength.position) + 6.0),
                            theme.accent_wash().opacity(amount),
                        )
                        .corner_radii(px(4.0)),
                    );
                }
                window.paint_quad(
                    fill(
                        divider_line(divider, highlight_thickness(strength.position)),
                        theme.accent.opacity(amount),
                    )
                    .corner_radii(px(2.0)),
                );
            }
        }
        highlights.retain(|split, strength| {
            strength.position > 0.0
                && prepaint
                    .dividers
                    .iter()
                    .any(|divider| divider.divider.split_id == *split)
        });
        drop(motion);
        if animating {
            window.request_animation_frame();
        }

        let dividers: Rc<Vec<(DividerRect, Hitbox)>> = Rc::new(
            prepaint
                .dividers
                .iter()
                .map(|divider| (divider.divider, divider.hitbox.clone()))
                .collect(),
        );

        let state = prepaint.state.clone();
        let down_dividers = dividers.clone();
        let down_resize = on_resize.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                return;
            }
            if let Some((divider, hitbox)) = down_dividers
                .iter()
                .find(|(_, hitbox)| hitbox.is_hovered(window))
            {
                if event.click_count >= 2 {
                    // A double click evens the split out, as in Finder's column and Xcode's split views.
                    state.divider.set(None);
                    if (divider.ratio - 0.5).abs() > f32::EPSILON {
                        down_resize(divider.split_id, 0.5, window, cx);
                    }
                    window.refresh();
                    cx.stop_propagation();
                    return;
                }
                let rect = divider.rect;
                let (x, y): (f32, f32) = (event.position.x.into(), event.position.y.into());
                state.grab.set((
                    x - (rect.x + rect.width / 2.0),
                    y - (rect.y + rect.height / 2.0),
                ));
                state.divider.set(Some(divider.split_id));
                window.capture_pointer(hitbox.id);
                window.refresh();
                cx.stop_propagation();
            }
        });

        let state = prepaint.state.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let hover_changed = dividers
                .iter()
                .zip(&hovered_at_paint)
                .any(|((_, hitbox), was)| hitbox.is_hovered(window) != *was);
            if hover_changed {
                window.refresh();
            }
            let Some(split_id) = state.divider.get() else {
                return;
            };
            if event.pressed_button != Some(MouseButton::Left) {
                // The button went up outside the window; end the drag.
                state.divider.set(None);
                window.release_pointer();
                window.refresh();
                return;
            }
            let Some((divider, _)) = dividers
                .iter()
                .find(|(divider, _)| divider.split_id == split_id)
            else {
                return;
            };
            let (grab_x, grab_y) = state.grab.get();
            let ratio = divider.ratio_at(
                f32::from(event.position.x) - grab_x,
                f32::from(event.position.y) - grab_y,
            );
            if (ratio - divider.ratio).abs() > f32::EPSILON {
                on_resize(split_id, ratio, window, cx);
            }
            cx.stop_propagation();
        });

        let state = prepaint.state.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                return;
            }
            if state.divider.take().is_some() {
                window.release_pointer();
                window.refresh();
                cx.stop_propagation();
            }
        });
    }
}

/// The line of `thickness` pixels drawn down the middle of a hovered or dragged divider's gap.
fn divider_line(divider: &PreparedDivider, thickness: f32) -> Bounds<Pixels> {
    let bounds = divider.bounds;
    let line = px(thickness);
    match divider.divider.axis {
        SplitAxis::Horizontal => Bounds::new(
            point(
                bounds.origin.x + (bounds.size.width - line) / 2.0,
                bounds.origin.y,
            ),
            size(line, bounds.size.height),
        ),
        SplitAxis::Vertical => Bounds::new(
            point(
                bounds.origin.x,
                bounds.origin.y + (bounds.size.height - line) / 2.0,
            ),
            size(bounds.size.width, line),
        ),
    }
}

/// Paint the focus ring over `bounds`: a crisp accent border with a glow of `glow` strength fading inward in
/// three steps. It paints only borders and takes no mouse events, so the pane under it is unaffected.
fn paint_focus_ring(window: &mut Window, bounds: Bounds<Pixels>, glow: f32, theme: &Theme) {
    const GLOW_STEPS: u8 = 3;
    let radius = Theme::RADIUS_LG;
    window.paint_quad(quad(
        bounds,
        radius,
        gpui::transparent_black(),
        px(1.0),
        theme.glass(theme.accent, 0.72),
        BorderStyle::Solid,
    ));
    for step in 1..=GLOW_STEPS {
        let inset = px(f32::from(step));
        let inner = Bounds::new(
            bounds.origin + point(inset, inset),
            size(
                (bounds.size.width - inset * 2.0).max(px(0.0)),
                (bounds.size.height - inset * 2.0).max(px(0.0)),
            ),
        );
        let falloff = 1.0 - f32::from(step - 1) / f32::from(GLOW_STEPS);
        window.paint_quad(quad(
            inner,
            (radius - inset).max(px(0.0)),
            gpui::transparent_black(),
            px(1.0),
            theme.accent.opacity(glow * falloff * 0.6),
            BorderStyle::Solid,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dragged_tab() -> Dragged {
        Dragged::Tab(DraggedTab {
            id: 9,
            title: "tab".into(),
            icon: IconName::Layers,
            detail: "Tab · 1 pane".into(),
        })
    }

    fn dragged_pane(pane: u64) -> Dragged {
        Dragged::Pane(DraggedPane {
            pane: PaneId(pane),
            title: "pane".into(),
            icon: IconName::Layers,
            detail: "Pane · shell".into(),
        })
    }

    fn two_side_by_side() -> PaneTree {
        let mut tree = PaneTree::new(PaneId(1));
        assert!(
            tree.split(PaneId(1), SplitAxis::Horizontal, PaneId(2), 0.5)
                .is_ok()
        );
        tree
    }

    fn rules(tree: &PaneTree, panes: bool, own_tab: Option<u64>) -> DropRules {
        let on_drop_pane: Option<DropPaneHandler> = panes.then(|| {
            let handler: DropPaneHandler = Rc::new(|_, _, _, _, _| {});
            handler
        });
        let on_drop_tab: Option<DropTabHandler> = own_tab.map(|_| {
            let handler: DropTabHandler = Rc::new(|_, _, _, _, _| {});
            handler
        });
        DropRules {
            tree: Rc::new(tree.clone()),
            own_tab,
            on_drop_pane,
            on_drop_tab,
            on_drop_agent: None,
        }
    }

    #[test]
    fn drop_rules_accept_dragged_agent_and_split_center_to_right() {
        let tree = two_side_by_side();
        let agent = Dragged::Agent(DraggedAgent {
            tab_id: 1,
            agent_id: "11111111-2222-3333-4444-555555555555".into(),
            title: "auth".into(),
            detail: "Running · $0.01".into(),
        });
        let without = rules(&tree, true, Some(1));
        assert!(!without.accepts(&agent, PaneId(1)));

        let mut with_agent = rules(&tree, true, Some(1));
        with_agent.on_drop_agent = Some(Rc::new(|_, _, _, _, _| {}));
        assert!(with_agent.accepts(&agent, PaneId(1)));
        assert_eq!(
            with_agent.resolve(&agent, PaneId(1), PANE, 50.0, 50.0),
            Some(DropEdge::Right)
        );
        assert_eq!(
            with_agent.resolve(&agent, PaneId(1), PANE, 50.0, 95.0),
            Some(DropEdge::Bottom)
        );
    }

    const PANE: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };

    #[test]
    fn drop_rules_take_only_what_has_a_handler_and_never_a_pane_on_itself() {
        let tree = two_side_by_side();
        let none = rules(&tree, false, None);
        assert!(!none.accepts(&dragged_pane(1), PaneId(2)));
        assert!(!none.accepts(&dragged_tab(), PaneId(2)));
        let panes = rules(&tree, true, None);
        assert!(panes.accepts(&dragged_pane(1), PaneId(2)));
        assert!(!panes.accepts(&dragged_pane(2), PaneId(2)));
        assert!(!panes.accepts(&dragged_tab(), PaneId(2)));
        // The dragged tab has id 9: its own view does not take it, another does.
        assert!(!rules(&tree, false, Some(9)).accepts(&dragged_tab(), PaneId(1)));
        assert!(rules(&tree, false, Some(3)).accepts(&dragged_tab(), PaneId(1)));
    }

    #[test]
    fn drop_rules_resolve_the_edge_the_drop_lands_at() {
        let tree = two_side_by_side();
        let drops = rules(&tree, true, Some(3));
        // The middle swaps a pane of this tree, and puts a tab or another tree's pane on the right.
        assert_eq!(
            drops.resolve(&dragged_pane(1), PaneId(2), PANE, 50.0, 50.0),
            Some(DropEdge::Center)
        );
        assert_eq!(
            drops.resolve(&dragged_pane(7), PaneId(2), PANE, 50.0, 50.0),
            Some(DropEdge::Right)
        );
        assert_eq!(
            drops.resolve(&dragged_tab(), PaneId(2), PANE, 50.0, 50.0),
            Some(DropEdge::Right)
        );
        assert_eq!(
            drops.resolve(&dragged_tab(), PaneId(2), PANE, 50.0, 5.0),
            Some(DropEdge::Top)
        );
        assert_eq!(
            drops.resolve(&dragged_pane(2), PaneId(2), PANE, 50.0, 5.0),
            None
        );
    }

    #[test]
    fn focus_travel_runs_between_panes_and_appears_in_place_otherwise() {
        let mut travel = FocusTravel::default();
        travel.retarget(Some(PaneId(1)), false);
        assert_eq!(
            travel.progress(),
            1.0,
            "gaining focus shows the ring in place"
        );
        assert!(!travel.advance(1.0 / 60.0, false));

        travel.retarget(Some(PaneId(2)), false);
        assert_eq!((travel.from, travel.to), (Some(PaneId(1)), Some(PaneId(2))));
        assert_eq!(travel.progress(), 0.0);
        let mut frames = 0;
        while travel.advance(1.0 / 60.0, false) {
            frames += 1;
            assert!(frames < 120, "the ring arrives within two seconds");
        }
        assert!(frames > 0);
        assert_eq!(travel.t, at_rest(1.0));

        // The same focus again changes nothing.
        let before = travel;
        travel.retarget(Some(PaneId(2)), false);
        assert_eq!(travel, before);

        travel.retarget(None, false);
        assert_eq!(travel.progress(), 1.0, "losing focus does not travel");
    }

    #[test]
    fn reduced_motion_puts_the_ring_on_the_new_pane_at_once() {
        let mut travel = FocusTravel::default();
        travel.retarget(Some(PaneId(1)), true);
        travel.retarget(Some(PaneId(2)), true);
        assert_eq!(travel.progress(), 1.0);
        assert!(!travel.advance(1.0 / 60.0, true));

        // Reduced motion turned on mid-flight ends the travel.
        let mut travel = FocusTravel::default();
        travel.retarget(Some(PaneId(1)), false);
        travel.retarget(Some(PaneId(2)), false);
        assert!(travel.advance(1.0 / 60.0, false));
        assert!(!travel.advance(1.0 / 60.0, true));
        assert_eq!(travel.t, at_rest(1.0));
    }

    #[test]
    fn only_panes_new_after_the_first_frame_enter() {
        let (p1, p2, p3) = (PaneId(1), PaneId(2), PaneId(3));
        let mut enter = EnterTracker::default();
        enter.update(&[p1, p2], &[p1, p2]);
        assert!(!enter.is_entering(p1) && !enter.is_entering(p2));

        enter.update(&[p1, p2, p3], &[p1, p2, p3]);
        assert!(enter.is_entering(p3));
        assert!(!enter.is_entering(p1));

        // Still entering on later frames, so its animation is not cut short.
        enter.update(&[p1, p2, p3], &[p1, p2, p3]);
        assert!(enter.is_entering(p3));

        // Hidden by zoom: no longer entering, and shown again it does not enter a second time.
        enter.update(&[p1, p2, p3], &[p1]);
        assert!(!enter.is_entering(p3));
        enter.update(&[p1, p2, p3], &[p1, p2, p3]);
        assert!(!enter.is_entering(p3));

        // Closed, then a pane with its id comes back: that is new.
        enter.update(&[p1, p2], &[p1, p2]);
        enter.update(&[p1, p2, p3], &[p1, p2, p3]);
        assert!(enter.is_entering(p3));
    }

    #[test]
    fn glide_settles_on_its_target_and_stops_moving() {
        let mut glide = Glide::at(Rect::new(0.0, 0.0, 800.0, 600.0));
        let target = Rect::new(0.0, 0.0, 400.0, 600.0);
        let mut frames = 0;
        while glide.step(&LAYOUT_SPRING, target, 1.0 / 60.0, false) {
            frames += 1;
            assert!(frames < 120, "a layout glide must end within two seconds");
        }
        assert_eq!(glide.rect(), target);
    }

    #[test]
    fn glide_moves_part_of_the_way_on_the_first_frame_and_never_goes_negative() {
        let mut glide = Glide::at(Rect::new(0.0, 0.0, 10.0, 10.0));
        assert!(glide.step(
            &LAYOUT_SPRING,
            Rect::new(0.0, 0.0, 0.0, 0.0),
            1.0 / 60.0,
            false
        ));
        let rect = glide.rect();
        assert!(rect.width < 10.0 && rect.width >= 0.0);
        let mut bouncy = Glide::at(Rect::new(0.0, 0.0, 10.0, 10.0));
        for _ in 0..30 {
            bouncy.step(
                &SPRING_BOUNCY,
                Rect::new(0.0, 0.0, 0.0, 0.0),
                1.0 / 60.0,
                false,
            );
            assert!(bouncy.rect().width >= 0.0);
        }
    }

    #[test]
    fn glide_at_rest_on_its_target_does_not_ask_for_frames() {
        let rect = Rect::new(5.0, 6.0, 70.0, 80.0);
        let mut glide = Glide::at(rect);
        assert!(!glide.step(&LAYOUT_SPRING, rect, 1.0 / 60.0, false));
        let mut snapped = Glide::at(Rect::new(0.0, 0.0, 1.0, 1.0));
        assert!(!snapped.step(&LAYOUT_SPRING, rect, 1.0 / 60.0, true));
        assert_eq!(snapped.rect(), rect);
    }

    #[test]
    fn ring_rect_runs_from_one_pane_to_the_other() {
        let from = Rect::new(0.0, 0.0, 100.0, 100.0);
        let to = Rect::new(200.0, 0.0, 100.0, 50.0);
        assert_eq!(ring_rect(from, to, 0.0), from);
        assert_eq!(ring_rect(from, to, 1.0), to);
        assert_eq!(ring_rect(from, to, 0.5), Rect::new(100.0, 0.0, 100.0, 75.0));
        assert!(
            ring_rect(from, to, 1.1).x > 200.0,
            "an overshoot passes the target"
        );
    }

    #[test]
    fn ring_glow_swells_mid_flight_and_rests_at_both_ends() {
        assert!((ring_glow(0.0) - ring_glow(1.0)).abs() < 0.001);
        assert!(ring_glow(0.5) > ring_glow(0.0));
        assert!(ring_glow(f32::NAN).is_finite());
    }

    #[test]
    fn highlight_line_grows_with_strength() {
        assert_eq!(highlight_thickness(0.0), 2.0);
        assert_eq!(highlight_thickness(1.0), 4.0);
        assert!(highlight_thickness(5.0) <= 4.4);
    }

    #[test]
    fn frame_step_is_bounded_and_fresh_after_idling() {
        let now = Instant::now();
        assert_eq!(frame_step(None, now), FIRST_STEP_SECS);
        assert_eq!(frame_step(Some(now), now), 0.0);
        let later = now + std::time::Duration::from_millis(30);
        assert!((frame_step(Some(now), later) - 0.03).abs() < 0.001);
        let stalled = now + std::time::Duration::from_millis(70);
        assert_eq!(frame_step(Some(now), stalled), MAX_STEP_SECS);
        let idle = now + std::time::Duration::from_secs(5);
        assert_eq!(frame_step(Some(now), idle), FIRST_STEP_SECS);
    }

    #[test]
    fn only_a_split_or_a_pane_with_its_own_header_shows_a_header() {
        // A lone shell: its tab is its header.
        assert!(!pane_header_shown(1, false));
        assert_eq!(pane_header_height(1, false), px(0.0));
        // Every pane of a split shows the slim one (a zoomed split still counts all its panes).
        assert!(pane_header_shown(2, false));
        assert_eq!(pane_header_height(3, false), PANE_HEADER_SLIM_HEIGHT);
        // A browser brings its address bar, alone or not, at the full height.
        assert!(pane_header_shown(1, true));
        assert_eq!(pane_header_height(1, true), Theme::PANE_HEADER_HEIGHT);
        assert_eq!(pane_header_height(2, true), Theme::PANE_HEADER_HEIGHT);
        assert!(PANE_HEADER_SLIM_HEIGHT < Theme::PANE_HEADER_HEIGHT);
    }

    #[test]
    fn kind_icons() {
        assert_eq!(pane_kind_icon(PaneKind::Shell), IconName::Terminal);
        assert_eq!(pane_kind_icon(PaneKind::Browser), IconName::Globe);
    }

    mod drops {
        use gpui::{
            Context, Modifiers, MouseButton, Pixels, Point, Render, TestAppContext,
            VisualTestContext, Window, div, point, px,
        };
        use xctx_layout::{PaneId, PaneTree, SplitAxis};

        use super::super::*;

        type Log = Rc<RefCell<Vec<String>>>;

        /// Two side-by-side panes whose content stops every mouse release from propagating, as a terminal might.
        struct Host {
            tree: PaneTree,
            log: Log,
        }

        impl Render for Host {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let panes = [PaneId(1), PaneId(2)]
                    .into_iter()
                    .map(|id| {
                        let content = div()
                            .id(("content", id.0))
                            .size_full()
                            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                        PaneView::new(id, format!("pane {}", id.0), content).kind(PaneKind::Shell)
                    })
                    .collect();
                let pane_log = self.log.clone();
                div()
                    .size_full()
                    .child(SplitView::new("split", &self.tree, panes).on_drop_pane(
                        move |dragged, target, edge, _, _| {
                            pane_log
                                .borrow_mut()
                                .push(format!("pane {} on {} {edge:?}", dragged.0, target.0));
                        },
                    ))
            }
        }

        fn host(cx: &mut TestAppContext) -> (Log, &mut VisualTestContext) {
            cx.update(|cx| cx.set_global(Theme::dark()));
            let mut tree = PaneTree::new(PaneId(1));
            assert!(
                tree.split(PaneId(1), SplitAxis::Horizontal, PaneId(2), 0.5)
                    .is_ok()
            );
            let log: Log = Rc::default();
            let host_log = log.clone();
            let (_host, cx) = cx.add_window_view(move |_, _| Host {
                tree,
                log: host_log,
            });
            cx.run_until_parked();
            (log, cx)
        }

        /// Press at `from`, move past GPUI's drag threshold, then over `to` and release there.
        fn drag(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
            cx.simulate_mouse_move(from, None, Modifiers::default());
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(
                from + point(px(12.0), px(6.0)),
                MouseButton::Left,
                Modifiers::default(),
            );
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
        }

        /// The middle of pane `n` (1 or 2) of the two side-by-side panes, and the window's size.
        fn pane_point(cx: &mut VisualTestContext, n: f32, x_share: f32) -> Point<Pixels> {
            let viewport = cx.update(|window, _| window.viewport_size());
            let split_width = viewport.width;
            point(
                split_width * ((n - 1.0) / 2.0 + x_share / 2.0),
                viewport.height / 2.0,
            )
        }

        /// Like [`drag`], but with frames and time passing between the steps, as in a real window where the panes'
        /// springs and the drop preview are running.
        fn drag_with_frames(cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
            let frame = |cx: &mut VisualTestContext| {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(16));
                cx.run_until_parked();
            };
            cx.simulate_mouse_move(from, None, Modifiers::default());
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            frame(cx);
            cx.simulate_mouse_move(
                from + point(px(12.0), px(6.0)),
                MouseButton::Left,
                Modifiers::default(),
            );
            frame(cx);
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            frame(cx);
            frame(cx);
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
        }

        #[gpui::test]
        fn a_header_dropped_with_frames_running_reports_the_edge(cx: &mut TestAppContext) {
            let (log, cx) = host(cx);
            let header = point(px(48.0), Theme::PANE_HEADER_HEIGHT / 2.0);
            let target = pane_point(cx, 2.0, 0.5);
            drag_with_frames(cx, header, target);
            assert_eq!(*log.borrow(), ["pane 1 on 2 Center"]);
        }

        /// Two panes with a draggable tab chip over the bottom-right corner, as the tab bar's tabs are over the
        /// window, taking tabs of any id but 1.
        struct TabHost {
            tree: PaneTree,
            log: Log,
        }

        impl Render for TabHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let panes = [PaneId(1), PaneId(2)]
                    .into_iter()
                    .map(|id| PaneView::new(id, format!("pane {}", id.0), div().size_full()))
                    .collect();
                let log = self.log.clone();
                div()
                    .size_full()
                    .relative()
                    .child(SplitView::new("split", &self.tree, panes).on_drop_tab(
                        1,
                        move |tab, target, edge, _, _| {
                            log.borrow_mut()
                                .push(format!("tab {} on {} {edge:?}", tab.id, target.0));
                        },
                    ))
                    .child(
                        div()
                            .id("tab-chip")
                            .absolute()
                            .right_0()
                            .bottom_0()
                            .w(px(40.0))
                            .h(px(20.0))
                            .on_drag(
                                crate::drag::DraggedTab {
                                    id: 2,
                                    title: "tab".into(),
                                    icon: IconName::Layers,
                                    detail: "1 pane".into(),
                                },
                                |tab, _, _, cx| {
                                    cx.new(|_| DragPreview::new(tab.icon, tab.title.clone()))
                                },
                            ),
                    )
            }
        }

        #[gpui::test]
        fn a_tab_dropped_on_a_pane_reports_the_tab_and_the_edge(cx: &mut TestAppContext) {
            cx.update(|cx| cx.set_global(Theme::dark()));
            let mut tree = PaneTree::new(PaneId(1));
            assert!(
                tree.split(PaneId(1), SplitAxis::Horizontal, PaneId(2), 0.5)
                    .is_ok()
            );
            let log: Log = Rc::default();
            let host_log = log.clone();
            let (_host, cx) = cx.add_window_view(move |_, _| TabHost {
                tree,
                log: host_log,
            });
            cx.run_until_parked();
            let viewport = cx.update(|window, _| window.viewport_size());
            let chip = point(viewport.width - px(20.0), viewport.height - px(10.0));
            let left_of_first = pane_point(cx, 1.0, 0.05);
            drag(cx, chip, left_of_first);
            // The middle of a pane takes the tab to its right: a tab joins beside a pane, never swapping with it.
            let middle_of_first = pane_point(cx, 1.0, 0.5);
            drag(cx, chip, middle_of_first);
            assert_eq!(*log.borrow(), ["tab 2 on 1 Left", "tab 2 on 1 Right"]);
        }

        /// A tab bar row taking dropped panes above two panes, as the app's window is laid out.
        struct BarHost {
            tree: PaneTree,
            log: Log,
        }

        impl Render for BarHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let panes = [PaneId(1), PaneId(2)]
                    .into_iter()
                    .map(|id| {
                        let content = div()
                            .id(("content", id.0))
                            .size_full()
                            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                        PaneView::new(id, format!("pane {}", id.0), content).kind(PaneKind::Shell)
                    })
                    .collect();
                let (bar_log, pane_log) = (self.log.clone(), self.log.clone());
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("bar-tab")
                            .flex_none()
                            .h(px(40.0))
                            .w_full()
                            .occlude()
                            .on_drop(move |dragged: &DraggedPane, _, _| {
                                bar_log
                                    .borrow_mut()
                                    .push(format!("pane {} on tab", dragged.pane.0));
                            }),
                    )
                    .child(div().flex_1().min_h_0().child(
                        SplitView::new("split", &self.tree, panes).on_drop_pane(
                            move |dragged, target, edge, _, _| {
                                pane_log
                                    .borrow_mut()
                                    .push(format!("pane {} on {} {edge:?}", dragged.0, target.0));
                            },
                        ),
                    ))
            }
        }

        #[gpui::test]
        fn a_header_dropped_on_a_tab_above_the_panes_reaches_the_tab(cx: &mut TestAppContext) {
            cx.update(|cx| cx.set_global(Theme::dark()));
            let mut tree = PaneTree::new(PaneId(1));
            assert!(
                tree.split(PaneId(1), SplitAxis::Horizontal, PaneId(2), 0.5)
                    .is_ok()
            );
            let log: Log = Rc::default();
            let host_log = log.clone();
            let (_host, cx) = cx.add_window_view(move |_, _| BarHost {
                tree,
                log: host_log,
            });
            cx.run_until_parked();
            let header = point(px(48.0), px(40.0) + Theme::PANE_HEADER_HEIGHT / 2.0);
            drag_with_frames(cx, header, point(px(200.0), px(20.0)));
            assert_eq!(*log.borrow(), ["pane 1 on tab"]);
        }

        /// Two side-by-side panes split 30/70 whose divider reports every resize.
        struct ResizeHost {
            tree: PaneTree,
            log: Rc<RefCell<Vec<f32>>>,
        }

        impl Render for ResizeHost {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let panes = [PaneId(1), PaneId(2)]
                    .into_iter()
                    .map(|id| PaneView::new(id, format!("pane {}", id.0), div().size_full()))
                    .collect();
                let log = self.log.clone();
                let host = cx.entity();
                div()
                    .size_full()
                    .child(SplitView::new("split", &self.tree, panes).on_resize(
                        move |split, ratio, _, cx| {
                            log.borrow_mut().push(ratio);
                            host.update(cx, |host, cx| {
                                let _ = host.tree.set_split_ratio(split, ratio);
                                cx.notify();
                            });
                        },
                    ))
            }
        }

        fn resize_host(cx: &mut TestAppContext) -> (Rc<RefCell<Vec<f32>>>, &mut VisualTestContext) {
            cx.update(|cx| cx.set_global(Theme::dark()));
            let mut tree = PaneTree::new(PaneId(1));
            assert!(
                tree.split(PaneId(1), SplitAxis::Horizontal, PaneId(2), 0.3)
                    .is_ok()
            );
            let log: Rc<RefCell<Vec<f32>>> = Rc::default();
            let host_log = log.clone();
            let (_host, cx) = cx.add_window_view(move |_, _| ResizeHost {
                tree,
                log: host_log,
            });
            cx.run_until_parked();
            (log, cx)
        }

        /// The middle of the divider of a horizontal split at `ratio` across the whole window.
        fn divider_point(cx: &mut VisualTestContext, ratio: f32) -> Point<Pixels> {
            let viewport = cx.update(|window, _| window.viewport_size());
            let gap = Theme::DIVIDER_THICKNESS;
            point(
                (viewport.width - gap) * ratio + gap / 2.0,
                viewport.height / 2.0,
            )
        }

        #[gpui::test]
        fn a_double_clicked_divider_evens_the_split(cx: &mut TestAppContext) {
            let (log, cx) = resize_host(cx);
            let at = divider_point(cx, 0.3);
            cx.simulate_mouse_move(at, None, Modifiers::default());
            cx.simulate_event(gpui::MouseDownEvent {
                position: at,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            });
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
            cx.simulate_event(gpui::MouseDownEvent {
                position: at,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 2,
                first_mouse: false,
            });
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
            assert_eq!(*log.borrow(), [0.5]);
        }

        #[gpui::test]
        fn a_divider_grabbed_off_centre_does_not_jump(cx: &mut TestAppContext) {
            let (log, cx) = resize_host(cx);
            // Grab 3px right of the line's centre, then move 2px further: the ratio follows the 2px, no more.
            let at = divider_point(cx, 0.3) + point(px(3.0), px(0.0));
            cx.simulate_mouse_move(at, None, Modifiers::default());
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(
                at + point(px(2.0), px(0.0)),
                MouseButton::Left,
                Modifiers::default(),
            );
            cx.simulate_mouse_up(
                at + point(px(2.0), px(0.0)),
                MouseButton::Left,
                Modifiers::default(),
            );
            cx.run_until_parked();
            let viewport = cx.update(|window, _| window.viewport_size());
            let expected = 0.3 + 2.0 / f32::from(viewport.width - Theme::DIVIDER_THICKNESS);
            let log = log.borrow();
            assert_eq!(log.len(), 1);
            assert!((log[0] - expected).abs() < 1e-4, "{} vs {expected}", log[0]);
        }

        #[gpui::test]
        fn a_header_dropped_on_another_pane_reports_the_edge(cx: &mut TestAppContext) {
            let (log, cx) = host(cx);
            let header = point(px(48.0), Theme::PANE_HEADER_HEIGHT / 2.0);
            let middle_of_second = pane_point(cx, 2.0, 0.5);
            drag(cx, header, middle_of_second);
            let right_of_second = pane_point(cx, 2.0, 0.95);
            drag(cx, header, right_of_second);
            // Onto itself: nothing.
            let first = pane_point(cx, 1.0, 0.1);
            drag(cx, header, first);
            assert_eq!(*log.borrow(), ["pane 1 on 2 Center", "pane 1 on 2 Right"]);
        }
    }
}
