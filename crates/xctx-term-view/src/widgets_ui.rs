//! The live widgets `xctx-harness` keeps on screen (`OSC 7772 ; widgets`): todo lists, notes
//! and progress bars, drawn as native cards pinned to the top-right of the terminal.
//!
//! Same design language as the composer (`harness_ui`): one solid surface, neutral greys, a
//! single accent that marks what is active or done. The harness owns the data: every edit the
//! user makes in a card (tick, add, rename, delete, reorder, ...) is a [`WidgetEdit`], sent back
//! as a bracketed paste of one JSON line, and the harness re-emits the widgets. The view applies
//! the edit to its own copy at once so the card feels instant; the next `widgets` event has the
//! final say.
//!
//! Rows and card headers can also be dragged ([`WidgetDrag`]): onto another row of the same list
//! to reorder it, or onto the terminal to paste their text into the prompt.

use std::collections::{HashMap, HashSet};

use gpui::{
    Animation, AnimationExt, AnyElement, AppContext as _, BoxShadow, ClickEvent, Context, Entity,
    FontWeight, InteractiveElement, IntoElement, ParentElement, Pixels, Point, Render,
    SharedString, StatefulInteractiveElement, Styled, Window, div, point, prelude::FluentBuilder,
    px, radians, relative, rgba,
};
use serde_json::{Value, json};
use std::time::Duration;
use xctx_term::{
    HarnessWidget, HarnessWidgetItem, HarnessWidgetItemStatus, HarnessWidgetKind, HarnessWidgets,
};
use xctx_ui::motion::{OVERLAY_DURATION, STANDARD, enter_animation};
use xctx_ui::{
    Icon, IconName, IconSize, MotionSettings, PromptInput, Theme, offset_px, opacity_for,
};

use crate::TerminalView;

/// Prefix of every message a widget edit sends to the harness.
const PASTE_PREFIX: &str = "__xctx_widget__:";
/// Gap between the stack and the pane's top and right edges.
const EDGE: f32 = 10.0;
/// Room inside the scroll area so the cards' shadows are not clipped.
const SHADOW_ROOM: f32 = 10.0;
/// Group names the hover-only controls key off.
const CARD_GROUP: &str = "harness-widget";
const ROW_GROUP: &str = "harness-widget-row";
/// The title the "New list" button gives a list it creates (numbered when taken).
const NEW_LIST_TITLE: &str = "New list";

/// A progress bar mid-animation: the value it moves from, and a counter that restarts the
/// animation each time the value changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BarMotion {
    pub from: f32,
    pub generation: u64,
}

/// One change the user made in a card. Items are numbered from 1, as on the wire.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WidgetEdit {
    /// Give item `item` of widget `id` a status.
    Set {
        id: String,
        item: usize,
        status: HarnessWidgetItemStatus,
    },
    /// Append an item.
    Add { id: String, text: String },
    /// Change an item's text.
    Edit {
        id: String,
        item: usize,
        text: String,
    },
    /// Delete an item.
    Delete { id: String, item: usize },
    /// Move item `item` so it ends up at position `to`.
    Move { id: String, item: usize, to: usize },
    /// Make a new, empty todo list.
    Create { title: String },
    /// Rename a widget.
    Rename { id: String, title: String },
    /// Replace a list's items, keeping each one's status.
    Items {
        id: String,
        items: Vec<HarnessWidgetItem>,
    },
    /// Remove a widget.
    Remove { id: String },
}

/// The wire name of a status.
fn status_name(status: HarnessWidgetItemStatus) -> &'static str {
    match status {
        HarnessWidgetItemStatus::Todo => "todo",
        HarnessWidgetItemStatus::Doing => "doing",
        HarnessWidgetItemStatus::Done => "done",
    }
}

/// The checkbox an item is written with, in an `items` list or a paste into the prompt.
fn status_box(status: HarnessWidgetItemStatus) -> &'static str {
    match status {
        HarnessWidgetItemStatus::Todo => "[ ]",
        HarnessWidgetItemStatus::Doing => "[~]",
        HarnessWidgetItemStatus::Done => "[x]",
    }
}

impl WidgetEdit {
    /// The message as the harness reads it: the same object as the agent's widget tool input.
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::Set { id, item, status } => json!({
                "action": "set", "id": clean(id), "item": item, "status": status_name(*status),
            }),
            Self::Add { id, text } => json!({
                "action": "add", "id": clean(id), "items": [clean(text)],
            }),
            Self::Edit { id, item, text } => json!({
                "action": "edit", "id": clean(id), "item": item, "text": clean(text),
            }),
            Self::Delete { id, item } => json!({
                "action": "delete", "id": clean(id), "item": item,
            }),
            Self::Move { id, item, to } => json!({
                "action": "move", "id": clean(id), "item": item, "to": to,
            }),
            Self::Create { title } => json!({
                "action": "create", "kind": "todo", "title": clean(title),
            }),
            Self::Rename { id, title } => json!({
                "action": "update", "id": clean(id), "title": clean(title),
            }),
            Self::Items { id, items } => json!({
                "action": "update",
                "id": clean(id),
                "items": items
                    .iter()
                    .map(|item| format!("{} {}", status_box(item.status), clean(&item.text)))
                    .collect::<Vec<_>>(),
            }),
            Self::Remove { id } => json!({ "action": "remove", "id": clean(id) }),
        }
    }

    /// The bracketed paste that hands the edit to the harness. JSON escapes every control
    /// character, so nothing in it can end the paste early.
    pub(crate) fn paste(&self) -> Vec<u8> {
        format!("\x1b[200~{PASTE_PREFIX}{}\x1b[201~", self.to_json()).into_bytes()
    }

    /// Apply the edit to the view's own copy of the widgets, as the harness will.
    pub(crate) fn apply(&self, widgets: &mut HarnessWidgets) {
        fn widget<'a>(widgets: &'a mut HarnessWidgets, id: &str) -> Option<&'a mut HarnessWidget> {
            widgets.widgets.iter_mut().find(|w| w.id == id)
        }
        match self {
            Self::Set { id, item, status } => {
                if let Some(item) =
                    widget(widgets, id).and_then(|w| w.items.get_mut(item.wrapping_sub(1)))
                {
                    item.status = *status;
                }
            }
            Self::Add { id, text } => {
                if let Some(w) = widget(widgets, id) {
                    w.items.push(HarnessWidgetItem {
                        text: clean(text),
                        status: HarnessWidgetItemStatus::Todo,
                    });
                }
            }
            Self::Edit { id, item, text } => {
                if let Some(item) =
                    widget(widgets, id).and_then(|w| w.items.get_mut(item.wrapping_sub(1)))
                {
                    item.text = clean(text);
                }
            }
            Self::Delete { id, item } => {
                if let Some(w) = widget(widgets, id)
                    && (1..=w.items.len()).contains(item)
                {
                    w.items.remove(item - 1);
                }
            }
            Self::Move { id, item, to } => {
                if let Some(w) = widget(widgets, id)
                    && (1..=w.items.len()).contains(item)
                {
                    let moved = w.items.remove(item - 1);
                    let at = to.saturating_sub(1).min(w.items.len());
                    w.items.insert(at, moved);
                }
            }
            Self::Create { .. } => {}
            Self::Rename { id, title } => {
                if let Some(w) = widget(widgets, id) {
                    w.title = clean(title);
                }
            }
            Self::Items { id, items } => {
                if let Some(w) = widget(widgets, id) {
                    w.items = items.clone();
                }
            }
            Self::Remove { id } => widgets.widgets.retain(|w| &w.id != id),
        }
    }
}

/// Text with every control character dropped (line breaks become spaces), so it stays on one
/// line and can never carry an escape sequence.
fn clean(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

/// The edit that drops every done item of a todo list, as one `update` that keeps the rest
/// with their statuses; `None` when nothing is done.
pub(crate) fn clear_done_edit(widget: &HarnessWidget) -> Option<WidgetEdit> {
    if !widget
        .items
        .iter()
        .any(|item| item.status == HarnessWidgetItemStatus::Done)
    {
        return None;
    }
    Some(WidgetEdit::Items {
        id: widget.id.clone(),
        items: widget
            .items
            .iter()
            .filter(|item| item.status != HarnessWidgetItemStatus::Done)
            .cloned()
            .collect(),
    })
}

/// The edit a row dropped on another row of its list makes: row `from` (from 0) moves to where
/// row `onto` is. `None` when it was dropped on itself.
pub(crate) fn move_for_drop(id: &str, from: usize, onto: usize) -> Option<WidgetEdit> {
    (from != onto).then(|| WidgetEdit::Move {
        id: id.to_owned(),
        item: from + 1,
        to: onto + 1,
    })
}

/// A title for a new list that no widget has yet: "New list", then "New list 2", ...
pub(crate) fn new_list_title(widgets: Option<&HarnessWidgets>) -> String {
    let taken = |title: &str| {
        widgets.is_some_and(|w| {
            w.widgets
                .iter()
                .any(|w| w.title.eq_ignore_ascii_case(title))
        })
    };
    if !taken(NEW_LIST_TITLE) {
        return NEW_LIST_TITLE.to_owned();
    }
    (2..)
        .map(|n| format!("{NEW_LIST_TITLE} {n}"))
        .find(|title| !taken(title))
        .unwrap_or_default()
}

/// What a whole card pastes into the prompt when dropped on the terminal.
pub(crate) fn card_paste_text(widget: &HarnessWidget) -> String {
    let title = display_title(widget);
    match widget.kind {
        HarnessWidgetKind::Todo => {
            let mut text = format!("{title}:");
            for item in &widget.items {
                text.push_str(&format!("\n- {} {}", status_box(item.status), item.text));
            }
            text
        }
        HarnessWidgetKind::Note => format!("{title}:\n{}", widget.text),
        HarnessWidgetKind::Progress => {
            let percent = (widget.value * 100.0).round() as u32;
            if widget.text.is_empty() {
                format!("{title}: {percent}%")
            } else {
                format!("{title}: {percent}% ({})", widget.text)
            }
        }
    }
}

/// A row or a card on the move.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WidgetDrag {
    /// The widget it came from.
    pub id: String,
    /// The row (from 0), or `None` for the whole card.
    pub item: Option<usize>,
    /// What a drop on the terminal pastes.
    pub text: String,
    /// What the drag pill shows.
    pub label: SharedString,
}

/// The pill that follows the pointer while a row or card is dragged.
pub(crate) struct WidgetDragPill {
    label: SharedString,
    card: bool,
    /// Where the drag picked the element up, relative to it. GPUI draws this view at the
    /// element's origin, so the pill is pushed out to sit just by the pointer.
    grab: Point<Pixels>,
}

impl Render for WidgetDragPill {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let reduced = MotionSettings::is_reduced(cx);
        let pill = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .h(px(26.0))
            .max_w(px(240.0))
            .pl(px(8.0))
            .pr(px(10.0))
            .rounded_full()
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.accent_edge())
            .shadow(vec![
                Theme::glow(theme.accent_glow(), 1.0),
                BoxShadow {
                    color: gpui::black().opacity(0.35),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: px(18.0),
                    spread_radius: px(-4.0),
                    inset: false,
                },
            ])
            .text_size(Theme::TEXT_SM)
            .text_color(theme.text)
            .child(
                Icon::new(if self.card {
                    IconName::Layers
                } else {
                    IconName::Check
                })
                .size(IconSize::Xs)
                .color(theme.accent),
            )
            .child(div().min_w_0().truncate().child(self.label.clone()));
        let pill = if reduced {
            pill.into_any_element()
        } else {
            pill.with_animation(
                "harness-widget-drag-lift",
                enter_animation(xctx_ui::motion::MICRO),
                |el, t| el.opacity(opacity_for(t)),
            )
            .into_any_element()
        };
        div()
            .pl((self.grab.x + px(10.0)).max(px(0.0)))
            .pt((self.grab.y - px(13.0)).max(px(0.0)))
            .child(pill)
    }
}

/// Done and total items of a todo widget.
fn todo_counts(widget: &HarnessWidget) -> (usize, usize) {
    let done = widget
        .items
        .iter()
        .filter(|item| item.status == HarnessWidgetItemStatus::Done)
        .count();
    (done, widget.items.len())
}

fn display_title(widget: &HarnessWidget) -> String {
    if widget.title.is_empty() {
        match widget.kind {
            HarnessWidgetKind::Todo => "Todo",
            HarnessWidgetKind::Note => "Note",
            HarnessWidgetKind::Progress => "Progress",
        }
        .to_owned()
    } else {
        widget.title.clone()
    }
}

fn float_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x00000059).into(),
        offset: point(px(0.0), px(8.0)),
        blur_radius: px(24.0),
        spread_radius: px(-8.0),
        inset: false,
    }]
}

/// A 2px accent line along the top (`above`) or bottom edge of a row, where a dragged row will land.
fn drop_line(color: gpui::Hsla, above: bool) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color,
        offset: point(px(0.0), px(if above { 2.0 } else { -2.0 })),
        blur_radius: px(0.0),
        spread_radius: px(0.0),
        inset: true,
    }]
}

fn stable_key(text: &str) -> usize {
    text.bytes()
        .fold(17usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize))
}

/// What the inline editor is editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditTarget {
    /// A new item at the end of list `id`.
    Add { id: String },
    /// The text of row `index` (from 0) of list `id`.
    Item { id: String, index: usize },
    /// The title of widget `id`.
    Title { id: String },
}

impl EditTarget {
    pub(crate) fn id(&self) -> &str {
        match self {
            Self::Add { id } | Self::Item { id, .. } | Self::Title { id } => id,
        }
    }
}

/// Layout facts the stack needs besides the widgets.
pub(crate) struct StackView<'a> {
    pub folded: &'a HashSet<String>,
    pub bars: &'a HashMap<String, BarMotion>,
    /// The open inline editor and its input, if any.
    pub editor: Option<(&'a EditTarget, &'a Entity<PromptInput>)>,
    /// The widget, and row, being dragged.
    pub dragging: Option<(&'a str, Option<usize>)>,
    /// Size of the terminal area in pixels.
    pub width: f32,
    pub height: f32,
}

/// Per-card slice of [`StackView`].
struct CardView<'a> {
    folded: bool,
    bar: Option<BarMotion>,
    editor: Option<(&'a EditTarget, &'a Entity<PromptInput>)>,
    dragging: Option<Option<usize>>,
}

/// The widget stack, as an absolutely placed overlay for the terminal area. Only the cards
/// take the mouse; the space around them still reaches the terminal.
pub(crate) fn render_widget_stack(
    widgets: &HarnessWidgets,
    view: StackView<'_>,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let StackView {
        folded,
        bars,
        editor,
        dragging,
        width,
        height,
    } = view;
    let theme = Theme::of(cx);
    let card_w = (width * 0.45)
        .max(260.0_f32.min(width - 2.0 * EDGE))
        .clamp(120.0, 380.0);
    let max_h = (height * 0.6).max(120.0);
    let cards = widgets
        .widgets
        .iter()
        .map(|widget| {
            render_card(
                widget,
                CardView {
                    folded: folded.contains(&widget.id),
                    bar: bars.get(&widget.id).copied(),
                    editor: editor.filter(|(target, _)| target.id() == widget.id),
                    dragging: dragging
                        .filter(|(id, _)| *id == widget.id)
                        .map(|(_, item)| item),
                },
                cx,
            )
        })
        .collect::<Vec<_>>();

    // A quiet pill under the cards that starts a new list.
    let new_list = div().flex().justify_end().child(
        div()
            .id("harness-widget-new")
            .debug_selector(|| "harness-widget-new".to_owned())
            .flex()
            .items_center()
            .gap(px(4.0))
            .h(px(22.0))
            .px(px(8.0))
            .rounded_full()
            .bg(theme.raised)
            .border_1()
            .border_color(theme.border)
            .text_size(Theme::TEXT_XS)
            .text_color(theme.text_muted)
            .cursor_default()
            .opacity(0.75)
            .hover(|s| {
                s.opacity(1.0)
                    .text_color(theme.text)
                    .border_color(theme.border_strong)
            })
            .block_mouse_except_scroll()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.create_harness_widget(cx);
            }))
            .child(
                Icon::new(IconName::Plus)
                    .size(IconSize::Xs)
                    .color(theme.text_muted),
            )
            .child("New list"),
    );

    div()
        .absolute()
        .top(px(EDGE - SHADOW_ROOM / 2.0))
        .right(px(EDGE - SHADOW_ROOM))
        .w(px(card_w + 2.0 * SHADOW_ROOM))
        .child(
            div()
                .id("harness-widgets")
                .max_h(px(max_h + 2.0 * SHADOW_ROOM))
                .overflow_y_scroll()
                .px(px(SHADOW_ROOM))
                .pt(px(SHADOW_ROOM / 2.0))
                .pb(px(SHADOW_ROOM * 1.5))
                .flex()
                .flex_col()
                .gap(px(8.0))
                // Runs after this list scrolled itself: the wheel over the cards must not also
                // scroll the terminal underneath.
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .children(cards),
        )
        // Outside the scroll area, so it stays just under the stack however long the lists are.
        .child(div().px(px(SHADOW_ROOM)).mt(px(2.0)).child(new_list))
        .into_any_element()
}

/// The group an [`icon_button`]'s hit target names, so its face lights while it is hovered.
const ICON_BUTTON_GROUP: &str = "harness-widget-icon-button";

/// A square icon button `size` across, quiet until hovered, darker while pressed, with a
/// tooltip. It takes the pointer over at least 24pt: the target overhangs the drawn square by
/// negative margins, so layout is the square's alone.
fn icon_button(
    id: impl Into<gpui::ElementId>,
    selector: String,
    icon: IconName,
    tooltip: &'static str,
    size: f32,
    theme: Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let overhang = px(((24.0 - size) / 2.0).max(0.0));
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .group(ICON_BUTTON_GROUP)
        .flex()
        .flex_none()
        .p(overhang)
        .m(-overhang)
        // The arrow, as on every macOS control.
        .cursor_default()
        .tooltip(move |_, cx| xctx_ui::components::Tooltip::view(tooltip, cx))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx);
        })
        .child(
            div()
                .id("face")
                .size(px(size))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.0))
                .group_hover(ICON_BUTTON_GROUP, move |h| h.bg(theme.hover))
                .group_active(ICON_BUTTON_GROUP, move |a| a.bg(theme.hover.opacity(1.8)))
                .child(Icon::new(icon).size(IconSize::Xs).color(theme.text_muted)),
        )
}

/// The inline editor's input, framed to sit in a row of a card.
fn editor_slot(input: &Entity<PromptInput>) -> gpui::Div {
    div().flex_1().min_w_0().child(input.clone())
}

fn render_card(
    widget: &HarnessWidget,
    view: CardView<'_>,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let CardView {
        folded,
        bar,
        editor,
        dragging,
    } = view;
    let theme = Theme::of(cx);
    let reduced = MotionSettings::is_reduced(cx);
    let key = stable_key(&widget.id);
    let selector_id = clean(&widget.id);
    let (done, total) = todo_counts(widget);
    let is_todo = widget.kind == HarnessWidgetKind::Todo;
    let complete = is_todo && total > 0 && done == total;

    let pill_text = match widget.kind {
        HarnessWidgetKind::Todo if total > 0 => Some(format!("{done}/{total}")),
        HarnessWidgetKind::Progress => Some(format!("{}%", (widget.value * 100.0).round() as u32)),
        _ => None,
    };
    let pill = pill_text.map(|text| {
        div()
            .flex_none()
            .px(px(6.0))
            .h(px(18.0))
            .flex()
            .items_center()
            .rounded_full()
            .text_size(Theme::TEXT_XS)
            .font_weight(FontWeight::MEDIUM)
            .when(complete, |el| {
                el.bg(theme.accent.alpha(0.14)).text_color(theme.accent)
            })
            .when(!complete, |el| {
                el.bg(theme.hover).text_color(theme.text_muted)
            })
            .child(text)
    });

    let title = display_title(widget);
    let editing_title = editor.filter(|(target, _)| matches!(target, EditTarget::Title { .. }));

    let pop_out = icon_button(
        "harness-widget-pop",
        "harness-widget-pop".to_owned(),
        IconName::ExternalLink,
        "Open in a pane",
        22.0,
        theme,
        cx.listener(|this, _, _, cx| this.pop_out_harness_widgets(cx)),
    );
    let remove = {
        let id = widget.id.clone();
        icon_button(
            "harness-widget-remove",
            format!("harness-widget-remove-{selector_id}"),
            IconName::Close,
            "Remove list",
            22.0,
            theme,
            cx.listener(move |this, _, _, cx| this.remove_harness_widget(&id, cx)),
        )
    };
    let clear_done = (is_todo && done > 0).then(|| {
        let id = widget.id.clone();
        let selector = format!("harness-widget-clear-{selector_id}");
        div()
            .id("harness-widget-clear")
            .debug_selector(move || selector.clone())
            .flex()
            .flex_none()
            .items_center()
            .h(px(22.0))
            .px(px(7.0))
            .rounded(px(6.0))
            .text_size(Theme::TEXT_XS)
            .text_color(theme.text_muted)
            .cursor_default()
            .hover(move |h| h.bg(theme.hover).text_color(theme.text))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.clear_done_harness_widget(&id, cx);
            }))
            .child("Clear done")
    });
    // Laid over the right of the header, on the card's own colour, so at rest the pill sits flush
    // right and on hover the buttons take its place. They can only be clicked while the pointer is
    // on the card, which is exactly when they show.
    let actions = (editing_title.is_none()).then(|| {
        div()
            .absolute()
            .top(px(6.0))
            .right(px(6.0))
            .flex()
            .items_center()
            .gap(px(2.0))
            .pl(px(6.0))
            .rounded(px(6.0))
            .bg(theme.raised)
            .opacity(0.0)
            .group_hover(CARD_GROUP, |s| s.opacity(1.0))
            .children(clear_done)
            .child(pop_out)
            .child(remove)
    });

    let title_el = match editing_title {
        Some((_, input)) => editor_slot(input).into_any_element(),
        None => {
            let id = widget.id.clone();
            let selector = format!("harness-widget-title-{selector_id}");
            div()
                .id("harness-widget-title")
                .debug_selector(move || selector.clone())
                .min_w_0()
                .truncate()
                .text_size(Theme::TEXT_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                // A double-click renames; a single click on the title does nothing, so it never
                // folds the card out from under the second click.
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    if event.click_count() >= 2 {
                        this.open_widget_editor(EditTarget::Title { id: id.clone() }, window, cx);
                    }
                }))
                .child(title.clone())
                .into_any_element()
        }
    };

    let fold_id = widget.id.clone();
    let lifted_card = dragging == Some(None);
    let header = div()
        .id("harness-widget-head")
        .debug_selector({
            let selector = format!("harness-widget-head-{selector_id}");
            move || selector.clone()
        })
        .relative()
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(34.0))
        .pl(px(8.0))
        .pr(px(6.0))
        .cursor_default()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_harness_widget_fold(&fold_id, cx)))
        // The header carries the whole card: drop it on the terminal to paste the list.
        .when(editing_title.is_none(), |el| {
            let view = cx.weak_entity();
            el.on_drag(
                WidgetDrag {
                    id: widget.id.clone(),
                    item: None,
                    text: card_paste_text(widget),
                    label: title.clone().into(),
                },
                move |drag, grab, _, cx| {
                    let started = (drag.id.clone(), None);
                    view.update(cx, |this, cx| this.harness_widget_drag_started(started, cx))
                        .ok();
                    cx.new(|_| WidgetDragPill {
                        label: drag.label.clone(),
                        card: true,
                        grab,
                    })
                },
            )
        })
        .child(
            div()
                .size(px(16.0))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size(IconSize::Xs)
                        .color(theme.text_subtle)
                        .when(!folded, |icon| {
                            icon.rotation(radians(std::f32::consts::FRAC_PI_2))
                        }),
                ),
        )
        .child(title_el)
        .when(editing_title.is_none(), |el| el.child(div().flex_1()))
        .children(pill)
        .children(actions);

    // A hairline under the header: how much of the list is done.
    let hairline = (is_todo && total > 0).then(|| {
        div()
            .mx(px(12.0))
            .h(px(2.0))
            .rounded_full()
            .bg(theme.border_subtle)
            .child(
                div()
                    .h_full()
                    .w(relative(done as f32 / total as f32))
                    .rounded_full()
                    .bg(theme.accent),
            )
    });

    let body = (!folded).then(|| match widget.kind {
        HarnessWidgetKind::Todo => render_todo_body(
            widget,
            TodoView {
                editor,
                dragging: dragging.flatten(),
            },
            theme,
            reduced,
            cx,
        ),
        HarnessWidgetKind::Note => render_note_body(widget, theme),
        HarnessWidgetKind::Progress => render_progress_body(widget, bar, theme, reduced),
    });

    let card = div()
        .id(("harness-widget", key))
        .group(CARD_GROUP)
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .bg(theme.raised)
        .border_1()
        .border_color(theme.border)
        .shadow(float_shadow())
        .overflow_hidden()
        .cursor_default()
        .when(lifted_card, |el| el.opacity(0.55).border_dashed())
        // The terminal underneath gets neither clicks nor hover here; the list above still
        // scrolls under the wheel.
        .block_mouse_except_scroll()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(header)
        .children(hairline)
        .children(body);

    if reduced {
        return card.into_any_element();
    }
    card.with_animation(
        ("harness-widget-enter", key),
        enter_animation(OVERLAY_DURATION),
        |el, t| el.opacity(opacity_for(t)).mt(offset_px(-6.0, t)),
    )
    .into_any_element()
}

/// What the todo body needs besides the widget.
struct TodoView<'a> {
    editor: Option<(&'a EditTarget, &'a Entity<PromptInput>)>,
    /// The row of this list being dragged.
    dragging: Option<usize>,
}

fn render_checkbox(
    status: HarnessWidgetItemStatus,
    theme: Theme,
    reduced: bool,
) -> gpui::AnyElement {
    let box_el = div()
        .size(px(14.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(4.0));
    match status {
        HarnessWidgetItemStatus::Todo => box_el
            .border_1()
            .border_color(theme.border_strong)
            .group_hover(ROW_GROUP, |s| s.border_color(theme.text_subtle))
            .into_any_element(),
        HarnessWidgetItemStatus::Doing => {
            let dot = div().size(px(6.0)).rounded_full().bg(theme.accent);
            let dot = if reduced {
                dot.into_any_element()
            } else {
                dot.with_animation(
                    "harness-widget-doing",
                    Animation::new(Duration::from_millis(1400)).repeat(),
                    |el, t| el.opacity(0.45 + 0.55 * (t * std::f32::consts::PI).sin()),
                )
                .into_any_element()
            };
            box_el
                .border_1()
                .border_color(theme.accent)
                .bg(theme.accent.alpha(0.12))
                .child(dot)
                .into_any_element()
        }
        HarnessWidgetItemStatus::Done => box_el
            .bg(theme.accent)
            .child(
                Icon::new(IconName::Check)
                    .size_px(px(10.0))
                    .color(theme.on_accent),
            )
            .into_any_element(),
    }
}

fn render_todo_body(
    widget: &HarnessWidget,
    view: TodoView<'_>,
    theme: Theme,
    reduced: bool,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let TodoView { editor, dragging } = view;
    let selector_id = clean(&widget.id);
    let editing_row = editor.and_then(|(target, input)| match target {
        EditTarget::Item { index, .. } => Some((*index, input)),
        _ => None,
    });
    let adding = editor
        .and_then(|(target, input)| matches!(target, EditTarget::Add { .. }).then_some(input));
    let rows = widget.items.iter().enumerate().map(|(index, item)| {
        let status = item.status;
        let doing = status == HarnessWidgetItemStatus::Doing;
        let done = status == HarnessWidgetItemStatus::Done;
        let editing = editing_row
            .filter(|(row, _)| *row == index)
            .map(|(_, input)| input);
        let lifted = dragging == Some(index);

        // The checkbox has a hit area a little larger than itself; a click moves the item on.
        let checkbox = {
            let id = widget.id.clone();
            let selector = format!("harness-widget-check-{selector_id}-{index}");
            div()
                .id(("harness-widget-check", index))
                .debug_selector(move || selector.clone())
                .size(px(18.0))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(5.0))
                .cursor_default()
                .hover(move |h| h.bg(theme.hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.cycle_harness_widget_item(&id, index + 1, cx)
                }))
                .child(render_checkbox(status, theme, reduced))
        };

        let text = match editing {
            Some(input) => editor_slot(input).into_any_element(),
            None => {
                let id = widget.id.clone();
                let selector = format!("harness-widget-text-{selector_id}-{index}");
                div()
                    .id(("harness-widget-text", index))
                    .debug_selector(move || selector.clone())
                    .flex_1()
                    .min_w_0()
                    .pt(px(1.0))
                    .text_size(Theme::TEXT_SM)
                    .line_height(px(18.0))
                    .when(done, |el| el.text_color(theme.text_subtle).line_through())
                    .when(doing, |el| {
                        el.text_color(theme.text).font_weight(FontWeight::MEDIUM)
                    })
                    .when(!done && !doing, |el| el.text_color(theme.text))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() >= 2 {
                            cx.stop_propagation();
                            this.open_widget_editor(
                                EditTarget::Item {
                                    id: id.clone(),
                                    index,
                                },
                                window,
                                cx,
                            );
                        }
                    }))
                    .child(item.text.clone())
                    .into_any_element()
            }
        };

        let delete = editing.is_none().then(|| {
            let id = widget.id.clone();
            icon_button(
                ("harness-widget-delete", index),
                format!("harness-widget-delete-{selector_id}-{index}"),
                IconName::Close,
                "Delete item",
                20.0,
                theme,
                cx.listener(move |this, _, _, cx| {
                    this.delete_harness_widget_item(&id, index + 1, cx)
                }),
            )
            .opacity(0.0)
            .group_hover(ROW_GROUP, |s| s.opacity(1.0))
        });

        let drop_id = widget.id.clone();
        let over_id = widget.id.clone();
        let accept_id = widget.id.clone();
        let view = cx.weak_entity();
        let row = div()
            .id(("harness-widget-row", index))
            .debug_selector({
                let selector = format!("harness-widget-row-{selector_id}-{index}");
                move || selector.clone()
            })
            .group(ROW_GROUP)
            .flex()
            .items_start()
            .gap(px(7.0))
            .pl(px(6.0))
            .pr(px(4.0))
            .py(px(3.0))
            .rounded(px(7.0))
            .when(editing.is_none(), |el| el.cursor_grab())
            .when(doing, |el| el.bg(theme.accent.alpha(0.08)))
            .when(!lifted && editing.is_none(), |el| {
                el.hover(move |h| {
                    h.bg(if doing {
                        theme.accent.alpha(0.14)
                    } else {
                        theme.hover
                    })
                })
            })
            .when(lifted, |el| el.opacity(0.35))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(editing.is_none(), |el| {
                el.on_drag(
                    WidgetDrag {
                        id: widget.id.clone(),
                        item: Some(index),
                        text: item.text.clone(),
                        label: item.text.clone().into(),
                    },
                    move |drag, grab, _, cx| {
                        let started = (drag.id.clone(), drag.item);
                        view.update(cx, |this, cx| this.harness_widget_drag_started(started, cx))
                            .ok();
                        cx.new(|_| WidgetDragPill {
                            label: drag.label.clone(),
                            card: false,
                            grab,
                        })
                    },
                )
            })
            .child(checkbox)
            .child(text)
            .children(delete);
        // The row sits in a square slot that takes the drop, so the landing line is straight.
        div()
            .id(("harness-widget-slot", index))
            .py(px(1.0))
            // Another row of this list dragged over this one: a line shows where it will land,
            // below this row when it comes from above, above it when it comes from below.
            .drag_over::<WidgetDrag>(move |style, drag, _, _| match drag.item {
                Some(from) if drag.id == over_id && from != index => {
                    style.shadow(drop_line(theme.accent, from > index))
                }
                _ => style,
            })
            .can_drop(move |value, _, _| {
                value
                    .downcast_ref::<WidgetDrag>()
                    .is_some_and(|drag| drag.id == accept_id && drag.item.is_some())
            })
            .on_drop(cx.listener(move |this, drag: &WidgetDrag, _, cx| {
                cx.stop_propagation();
                this.drop_harness_widget_row(&drop_id, drag, index, cx);
            }))
            .child(row)
    });

    // The last row adds an item: a quiet "+ Add item" that turns into an input.
    let add_row = match adding {
        Some(input) => div()
            .flex()
            .items_center()
            .gap(px(7.0))
            .pl(px(6.0))
            .pr(px(4.0))
            .py(px(2.0))
            .child(
                div()
                    .size(px(18.0))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .size(px(14.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_dashed()
                            .border_color(theme.border_strong),
                    ),
            )
            .child(editor_slot(input))
            .into_any_element(),
        None => {
            let id = widget.id.clone();
            div()
                .id("harness-widget-add")
                .debug_selector({
                    let selector = format!("harness-widget-add-{selector_id}");
                    move || selector.clone()
                })
                .flex()
                .items_center()
                .gap(px(7.0))
                .pl(px(6.0))
                .pr(px(4.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .text_size(Theme::TEXT_SM)
                .line_height(px(18.0))
                .text_color(theme.text_subtle)
                .cursor_default()
                .hover(move |h| h.bg(theme.hover).text_color(theme.text_muted))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.open_widget_editor(EditTarget::Add { id: id.clone() }, window, cx);
                }))
                .child(
                    div()
                        .size(px(18.0))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::Plus)
                                .size(IconSize::Xs)
                                .color(theme.text_subtle),
                        ),
                )
                .child("Add item")
                .into_any_element()
        }
    };

    div()
        .flex()
        .flex_col()
        .px(px(4.0))
        .pt(px(5.0))
        .pb(px(5.0))
        .children(rows)
        .child(add_row)
        .into_any_element()
}

fn render_note_body(widget: &HarnessWidget, theme: Theme) -> AnyElement {
    let lines = widget.text.lines().map(|line| {
        div().child(if line.is_empty() {
            " ".to_owned()
        } else {
            line.to_owned()
        })
    });
    div()
        .flex()
        .flex_col()
        .px(px(14.0))
        .pt(px(2.0))
        .pb(px(12.0))
        .text_size(Theme::TEXT_SM)
        .line_height(px(18.0))
        .text_color(theme.text_muted)
        .children(lines)
        .into_any_element()
}

fn render_progress_body(
    widget: &HarnessWidget,
    bar: Option<BarMotion>,
    theme: Theme,
    reduced: bool,
) -> AnyElement {
    let to = widget.value;
    let fill = div()
        .h_full()
        .rounded_full()
        .bg(theme.accent)
        .w(relative(to));
    let fill = match bar {
        Some(BarMotion { from, generation }) if !reduced => fill
            .with_animation(
                (
                    "harness-widget-bar",
                    stable_key(&widget.id) ^ (generation as usize),
                ),
                enter_animation(STANDARD),
                move |el, t| el.w(relative(from + (to - from) * t)),
            )
            .into_any_element(),
        _ => fill.into_any_element(),
    };
    // The header pill already shows the percentage; the label says what is progressing.
    let label = (!widget.text.is_empty()).then(|| {
        div()
            .truncate()
            .text_size(Theme::TEXT_XS)
            .text_color(theme.text_muted)
            .child(widget.text.clone())
    });
    div()
        .flex()
        .flex_col()
        .gap(px(7.0))
        .px(px(12.0))
        .pt(px(4.0))
        .pb(px(12.0))
        .child(
            div()
                .h(px(6.0))
                .w_full()
                .rounded_full()
                .bg(theme.border)
                .overflow_hidden()
                .child(fill),
        )
        .children(label)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use HarnessWidgetItemStatus::*;

    fn paste(edit: WidgetEdit) -> String {
        String::from_utf8(edit.paste()).unwrap()
    }

    fn item(text: &str, status: HarnessWidgetItemStatus) -> HarnessWidgetItem {
        HarnessWidgetItem {
            text: text.into(),
            status,
        }
    }

    fn list(items: Vec<HarnessWidgetItem>) -> HarnessWidgets {
        HarnessWidgets {
            dir: String::new(),
            widgets: vec![HarnessWidget {
                id: "l".into(),
                kind: HarnessWidgetKind::Todo,
                title: "List".into(),
                items,
                text: String::new(),
                value: 0.0,
                by: String::new(),
            }],
        }
    }

    fn texts(widgets: &HarnessWidgets) -> Vec<&str> {
        widgets.widgets[0]
            .items
            .iter()
            .map(|i| i.text.as_str())
            .collect()
    }

    #[test]
    fn edits_are_one_json_line_in_a_bracketed_paste() {
        let id = || "ship-it".to_owned();
        let p = |json: &str| format!("\x1b[200~__xctx_widget__:{json}\x1b[201~");
        assert_eq!(
            paste(WidgetEdit::Set {
                id: id(),
                item: 2,
                status: Doing
            }),
            p(r#"{"action":"set","id":"ship-it","item":2,"status":"doing"}"#)
        );
        assert_eq!(
            paste(WidgetEdit::Add {
                id: id(),
                text: "write tests".into()
            }),
            p(r#"{"action":"add","id":"ship-it","items":["write tests"]}"#)
        );
        assert_eq!(
            paste(WidgetEdit::Edit {
                id: id(),
                item: 1,
                text: "new".into()
            }),
            p(r#"{"action":"edit","id":"ship-it","item":1,"text":"new"}"#)
        );
        assert_eq!(
            paste(WidgetEdit::Delete { id: id(), item: 3 }),
            p(r#"{"action":"delete","id":"ship-it","item":3}"#)
        );
        assert_eq!(
            paste(WidgetEdit::Move {
                id: id(),
                item: 1,
                to: 3
            }),
            p(r#"{"action":"move","id":"ship-it","item":1,"to":3}"#)
        );
        assert_eq!(
            paste(WidgetEdit::Create {
                title: "New list".into()
            }),
            p(r#"{"action":"create","kind":"todo","title":"New list"}"#)
        );
        assert_eq!(
            paste(WidgetEdit::Rename {
                id: id(),
                title: "Ship".into()
            }),
            p(r#"{"action":"update","id":"ship-it","title":"Ship"}"#)
        );
        assert_eq!(
            paste(WidgetEdit::Items {
                id: id(),
                items: vec![item("a", Todo), item("b", Doing)],
            }),
            p(r#"{"action":"update","id":"ship-it","items":["[ ] a","[~] b"]}"#)
        );
        assert_eq!(
            paste(WidgetEdit::Remove { id: id() }),
            p(r#"{"action":"remove","id":"ship-it"}"#)
        );
    }

    #[test]
    fn control_characters_cannot_end_the_paste_early() {
        let bytes = WidgetEdit::Add {
            id: "a\x1b[201~b".into(),
            text: "x\x1b[201~\ny\u{7}".into(),
        }
        .paste();
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!(
            text,
            "\x1b[200~__xctx_widget__:{\"action\":\"add\",\"id\":\"a[201~b\",\"items\":[\"x[201~ y\"]}\x1b[201~"
        );
        assert_eq!(
            text.matches('\x1b').count(),
            2,
            "only the paste's own brackets"
        );
    }

    #[test]
    fn edits_apply_locally_as_the_harness_will() {
        let mut w = list(vec![
            item("a", Todo),
            item("b", Done),
            item("c", Todo),
            item("d", Done),
        ]);
        WidgetEdit::Move {
            id: "l".into(),
            item: 1,
            to: 3,
        }
        .apply(&mut w);
        assert_eq!(texts(&w), ["b", "c", "a", "d"]);
        WidgetEdit::Move {
            id: "l".into(),
            item: 4,
            to: 1,
        }
        .apply(&mut w);
        assert_eq!(texts(&w), ["d", "b", "c", "a"]);
        WidgetEdit::Delete {
            id: "l".into(),
            item: 2,
        }
        .apply(&mut w);
        assert_eq!(texts(&w), ["d", "c", "a"]);
        WidgetEdit::Edit {
            id: "l".into(),
            item: 2,
            text: "C".into(),
        }
        .apply(&mut w);
        WidgetEdit::Add {
            id: "l".into(),
            text: "e".into(),
        }
        .apply(&mut w);
        assert_eq!(texts(&w), ["d", "C", "a", "e"]);
        WidgetEdit::Set {
            id: "l".into(),
            item: 4,
            status: Done,
        }
        .apply(&mut w);
        let clear = clear_done_edit(&w.widgets[0]).expect("some are done");
        assert_eq!(clear.to_json()["items"], json!(["[ ] C", "[ ] a"]));
        clear.apply(&mut w);
        assert_eq!(texts(&w), ["C", "a"]);
        assert_eq!(clear_done_edit(&w.widgets[0]), None);
        WidgetEdit::Delete {
            id: "l".into(),
            item: 9,
        }
        .apply(&mut w);
        assert_eq!(texts(&w), ["C", "a"], "out of range is ignored");
        WidgetEdit::Rename {
            id: "l".into(),
            title: "T".into(),
        }
        .apply(&mut w);
        assert_eq!(w.widgets[0].title, "T");
        WidgetEdit::Remove { id: "l".into() }.apply(&mut w);
        assert!(w.widgets.is_empty());
    }

    #[test]
    fn a_row_dropped_on_another_moves_to_its_place() {
        assert_eq!(
            move_for_drop("l", 0, 2),
            Some(WidgetEdit::Move {
                id: "l".into(),
                item: 1,
                to: 3
            })
        );
        assert_eq!(
            move_for_drop("l", 3, 1),
            Some(WidgetEdit::Move {
                id: "l".into(),
                item: 4,
                to: 2
            })
        );
        assert_eq!(move_for_drop("l", 1, 1), None);
    }

    #[test]
    fn a_card_pastes_as_a_markdown_checklist() {
        let w = list(vec![item("a", Todo), item("b", Done), item("c", Doing)]);
        assert_eq!(
            card_paste_text(&w.widgets[0]),
            "List:\n- [ ] a\n- [x] b\n- [~] c"
        );
    }

    #[test]
    fn new_lists_get_a_free_title() {
        assert_eq!(new_list_title(None), "New list");
        let mut w = list(vec![]);
        w.widgets[0].title = "New list".into();
        assert_eq!(new_list_title(Some(&w)), "New list 2");
        let mut second = w.widgets[0].clone();
        second.title = "new list 2".into();
        w.widgets.push(second);
        assert_eq!(new_list_title(Some(&w)), "New list 3");
    }
}
