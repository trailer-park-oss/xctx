//! The native composer xctx draws for `xctx-harness` (`OSC 7772`): the input card, its
//! control row, the effort menu, and the pickers (`/model`, `/think`, the slash-command menu).
//!
//! Design: one calm card on the pane's own background. Controls in the row are 28px tall
//! on an 8pt grid, quiet until hovered, and each says what it does in a tooltip. Colour
//! carries meaning only: the accent marks what is selected or ready to send; warning and
//! danger say how the session is doing (context pressure, Stop).

use gpui::{
    Animation, AnimationExt, AnyElement, Bounds, BoxShadow, Context, FontWeight, HighlightStyle,
    Hsla, InteractiveElement, IntoElement, ParentElement, PathBuilder, Pixels, ScrollHandle,
    SharedString, Size, StatefulInteractiveElement, Styled, StyledText, canvas, deferred, div,
    fill, point, prelude::FluentBuilder, px, radians, rgba, svg,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use xctx_term::{HarnessComposer, HarnessPicker, HarnessStatus};
use xctx_ui::motion::{OVERLAY_DURATION, enter_animation};
use xctx_ui::{Icon, IconName, MotionSettings, Theme, offset_px, opacity_for};

use crate::TerminalView;
use crate::composer_input::InputGeometry;

/// Reasoning levels in the order the harness defines them.
pub(crate) const THINK_LEVELS: [&str; 7] =
    ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// How each level reads in the bar and its menu.
const THINK_NAMES: [&str; 7] = [
    "Off",
    "Minimal",
    "Low",
    "Medium",
    "High",
    "Extra high",
    "Max",
];

/// Height of one picker row; the scrollbar is sized from it.
const ROW_H: f32 = 32.0;
/// Height of every control in the composer's row.
const CONTROL_H: f32 = 28.0;
/// Label size in the control row.
const LABEL: f32 = 13.0;

/// One soft shadow for anything floating above the terminal.
fn float_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: rgba(0x00000066).into(),
            offset: point(px(0.0), px(10.0)),
            blur_radius: px(28.0),
            spread_radius: px(-10.0),
            inset: false,
        },
        BoxShadow {
            color: rgba(0x00000033).into(),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

/// What a control's tooltip says: a label, an optional second line, and an optional key.
pub(crate) struct Tip {
    label: SharedString,
    detail: Option<SharedString>,
    key: Option<&'static str>,
}

fn tip(label: impl Into<SharedString>, key: Option<&'static str>) -> Tip {
    tip_with(label, None, key)
}

fn tip_with(
    label: impl Into<SharedString>,
    detail: Option<String>,
    key: Option<&'static str>,
) -> Tip {
    Tip {
        label: label.into(),
        detail: detail.map(Into::into),
        key,
    }
}

/// Gap between a control's top edge and its tooltip.
const TIP_GAP: f32 = 6.0;
/// The tooltip keeps this far from the pane's sides.
const TIP_MARGIN: f32 = 8.0;

/// Where the dock's controls and the shown tooltip were laid out last frame, so a tooltip can
/// sit centred above its control and inside the pane (GPUI's own tooltips open below the
/// pointer, which at the bottom edge covers the control).
#[derive(Default)]
pub(crate) struct TipLayout {
    controls: std::collections::HashMap<&'static str, Bounds<Pixels>>,
    dock: Option<Bounds<Pixels>>,
    tip: Option<(&'static str, Size<Pixels>)>,
}

/// The tooltips of one render of the dock: which one is shown, and what each control says.
struct Tips {
    shown: Option<&'static str>,
    layout: Rc<RefCell<TipLayout>>,
    shown_tip: Option<Tip>,
}

/// Give `el` (whose element id is `id`) a tooltip that opens above it after the hover delay.
fn with_tip(
    el: gpui::Stateful<gpui::Div>,
    id: &'static str,
    tip: Tip,
    tips: &mut Tips,
    cx: &mut Context<TerminalView>,
) -> gpui::Stateful<gpui::Div> {
    if tips.shown == Some(id) {
        tips.shown_tip = Some(tip);
    }
    let layout = tips.layout.clone();
    el.relative()
        .on_hover(
            cx.listener(move |this, hovered: &bool, _, cx| {
                this.hover_harness_tip(id, *hovered, cx)
            }),
        )
        // A press hides the tooltip until the pointer leaves, as on macOS.
        .capture_any_mouse_down(cx.listener(|this, _, _, cx| this.hide_harness_tip(cx)))
        .child(
            canvas(
                move |bounds, _, _| {
                    layout.borrow_mut().controls.insert(id, bounds);
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
}

/// The shown tooltip, placed in the dock's coordinates: centred above its control with a
/// 6px gap, clamped inside the pane. It is measured on its first frame (drawn invisible),
/// then placed.
fn render_tip(tips: Tips, theme: Theme) -> Option<AnyElement> {
    let id = tips.shown?;
    let tip = tips.shown_tip?;
    let (control, dock, size) = {
        let layout = tips.layout.borrow();
        let size = layout
            .tip
            .filter(|(tip_id, _)| *tip_id == id)
            .map(|(_, size)| size);
        (*layout.controls.get(id)?, layout.dock?, size)
    };
    let (w, h) = size.map_or((0.0, 0.0), |s| (f32::from(s.width), f32::from(s.height)));
    let dock_w = f32::from(dock.size.width);
    let centre = f32::from(control.center().x - dock.origin.x);
    let left = (centre - w / 2.0)
        .min(dock_w - TIP_MARGIN - w)
        .max(TIP_MARGIN);
    let top = f32::from(control.top() - dock.origin.y) - TIP_GAP - h;
    let layout = tips.layout.clone();
    let body = div()
        .id("harness-tip")
        .debug_selector(|| "harness-tip".into())
        .absolute()
        .left(px(left))
        .top(px(top))
        .when(size.is_none(), |el| el.opacity(0.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(6.0))
        .bg(theme.chrome)
        .border_1()
        .border_color(theme.border_strong)
        .shadow(float_shadow())
        .text_size(px(12.0))
        .line_height(px(16.0))
        .whitespace_nowrap()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(div().text_color(theme.text).child(tip.label))
                .children(
                    tip.key
                        .map(|key| div().text_color(theme.text_subtle).child(key)),
                ),
        )
        .children(
            tip.detail
                .map(|detail| div().text_color(theme.text_muted).child(detail)),
        )
        .child(
            canvas(
                move |bounds, window, _| {
                    let mut layout = layout.borrow_mut();
                    if layout.tip != Some((id, bounds.size)) {
                        layout.tip = Some((id, bounds.size));
                        // Placed from this size on the next frame.
                        window.refresh();
                    }
                },
                |_, (), _, _| {},
            )
            // Over the 1px border too, so the size is the tooltip's outer size.
            .absolute()
            .top(px(-1.0))
            .left(px(-1.0))
            .right(px(-1.0))
            .bottom(px(-1.0)),
        );
    Some(deferred(body).with_priority(3).into_any_element())
}

/// A borderless control in the row: 28px tall, quiet until hovered, darker while pressed.
/// macOS keeps the arrow cursor over buttons.
fn control(id: &'static str, theme: Theme, enabled: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .h(px(CONTROL_H))
        .min_w(px(CONTROL_H))
        .px(px(8.0))
        .rounded(px(7.0))
        .cursor_default()
        .text_size(px(LABEL))
        .whitespace_nowrap()
        .when(enabled, |el| {
            el.hover(move |h| h.bg(theme.hover))
                .active(move |a| a.bg(theme.hover.opacity(2.2)))
        })
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// Element ids of the image chips' remove buttons; chips past the last have no tooltip.
const IMAGE_REMOVE_IDS: [&str; 8] = [
    "harness-image-remove-0",
    "harness-image-remove-1",
    "harness-image-remove-2",
    "harness-image-remove-3",
    "harness-image-remove-4",
    "harness-image-remove-5",
    "harness-image-remove-6",
    "harness-image-remove-7",
];

/// An attached image's tag. Hovering it shows a remove button at its end (the slot is always
/// there, so nothing moves); clicking that asks the harness to drop the image.
fn image_chip(
    index: usize,
    badge: &str,
    theme: Theme,
    tips: &mut Tips,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let group = SharedString::from(format!("harness-image-{index}"));
    let id = IMAGE_REMOVE_IDS.get(index).copied();
    let remove = div()
        .id(("harness-image-remove", index))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.0))
        .cursor_default()
        .invisible()
        .group_hover(group.clone(), |s| s.visible())
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(16.0))
                .rounded_full()
                .bg(theme.text_muted.alpha(0.22))
                .group_hover(
                    SharedString::from(format!("harness-image-x-{index}")),
                    |s| s.bg(theme.text_muted.alpha(0.38)),
                )
                .child(icon(IconName::Close, 10.0, theme.text)),
        )
        .group(SharedString::from(format!("harness-image-x-{index}")))
        .active(|s| s.opacity(0.7))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.remove_harness_image(index, cx);
        }));
    let remove = match id {
        Some(id) => with_tip(
            remove.debug_selector(move || id.into()),
            id,
            tip("Remove image", None),
            tips,
            cx,
        ),
        None => remove,
    };
    div()
        .id(("harness-image", index))
        .group(group)
        .flex()
        .items_center()
        .h(px(24.0))
        .pl(px(8.0))
        .rounded(px(6.0))
        .bg(theme.text_muted.alpha(0.12))
        .hover(|s| s.bg(theme.text_muted.alpha(0.18)))
        .text_color(theme.text_muted)
        .cursor_default()
        .child(badge.to_owned())
        .child(remove)
        .into_any_element()
}

fn icon(name: IconName, size: f32, color: Hsla) -> Icon {
    Icon::new(name).size_px(px(size)).color(color)
}

/// A colour for a model provider, so the dot tells providers apart at a glance.
fn provider_color(provider: &str, theme: Theme) -> Hsla {
    if provider.is_empty() {
        return theme.text_muted;
    }
    let hash = provider
        .bytes()
        .fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
    theme.agent[hash % theme.agent.len()]
}

/// Layout facts the dock needs besides the harness state.
pub(crate) struct DockView {
    pub card_count: usize,
    pub drawer_open: bool,
    /// The effort level to show (one just asked for wins over the harness's), if any.
    pub effort_level: Option<usize>,
    pub effort_menu_open: bool,
    /// The terminal's background, so the dock sits on the pane rather than a black band.
    pub background: Hsla,
    /// The window is key; controls dim when it is not, as on macOS.
    pub window_active: bool,
    pub focused: bool,
    /// Width of the terminal pane in pixels; the row drops labels as it narrows.
    pub width: f32,
    /// The control whose tooltip is showing, past the hover delay.
    pub tip_shown: Option<&'static str>,
    pub tip_layout: Rc<RefCell<TipLayout>>,
    /// Where the input's text is laid out, filled in as it paints.
    pub input_geometry: Rc<RefCell<Option<InputGeometry>>>,
    pub input_scroll: ScrollHandle,
    /// The caret's blink phase: drawn now or not.
    pub caret_on: bool,
}

pub(crate) fn render_composer_dock(
    status: &HarnessStatus,
    composer: &HarnessComposer,
    picker: Option<&HarnessPicker>,
    view: DockView,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let DockView {
        card_count,
        drawer_open,
        effort_level,
        effort_menu_open,
        background,
        window_active,
        focused,
        width,
        tip_shown,
        tip_layout,
        input_geometry,
        input_scroll,
        caret_on,
    } = view;
    let mut tips = Tips {
        shown: tip_shown,
        layout: tip_layout.clone(),
        shown_tip: None,
    };
    let theme = Theme::of(cx);
    let reduced = MotionSettings::is_reduced(cx);
    // What fits: the row drops labels to icons in steps as the pane narrows.
    let show_provider = width >= 900.0;
    let effort_prefix = width >= 720.0;
    let effort_name = width >= 520.0;
    let steps_label = width >= 620.0;
    let busy_text = width >= 560.0;
    let context_pct = width >= 460.0;
    let stop_label = width >= 520.0;
    let hint_in_placeholder = width >= 640.0;
    let model_max = if width >= 720.0 {
        220.0
    } else if width >= 460.0 {
        140.0
    } else {
        96.0
    };

    let is_busy = !status.busy.is_empty();
    let has_text = !composer.text.trim().is_empty();
    let has_modal = !composer.modal_title.is_empty() && picker.is_none();
    // `/model` and `/think` are typed into the composer, so they need it empty.
    let can_command =
        picker.is_some() || (composer.text.is_empty() && composer.modal_title.is_empty());
    let can_effort = composer.text.is_empty();
    let (provider, model_short) = status
        .model
        .split_once('/')
        .unwrap_or(("", status.model.as_str()));

    // Modal question, attached images, flash notice.
    let top_strip =
        (has_modal || !composer.images.is_empty() || !composer.flash.is_empty()).then(|| {
            let tag = |text: String, color: Hsla| {
                div()
                    .px(px(8.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded(px(6.0))
                    .bg(color.alpha(0.12))
                    .text_color(color)
                    .child(text)
            };
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .px(px(12.0))
                .pt(px(10.0))
                .text_size(px(12.0))
                .when(has_modal, |el| {
                    el.child(tag(composer.modal_title.clone(), theme.accent))
                })
                .children(
                    composer
                        .images
                        .iter()
                        .enumerate()
                        .map(|(index, badge)| image_chip(index, badge, theme, &mut tips, cx)),
                )
                .when(!composer.flash.is_empty(), |el| {
                    el.child(tag(composer.flash.clone(), theme.warning))
                })
        });

    let caret_color = if !caret_on {
        gpui::transparent_black()
    } else if focused && window_active {
        theme.accent
    } else {
        theme.text_subtle
    };
    let placeholder = Placeholder {
        model: model_short,
        is_busy,
        has_modal,
        with_hint: hint_in_placeholder,
    };
    let colors = InputColors {
        caret: caret_color,
        selection: if focused && window_active {
            theme.accent.alpha(0.30)
        } else {
            theme.text_subtle.alpha(0.24)
        },
    };
    let input_area = div()
        .id("harness-input-scroll")
        .debug_selector(|| "harness-input-scroll".into())
        .track_scroll(&input_scroll)
        .w_full()
        .px(px(14.0))
        .pt(px(12.0))
        .pb(px(6.0))
        .min_h(px(42.0))
        .max_h(px(160.0))
        .overflow_y_scroll()
        .cursor_text()
        .text_size(px(14.0))
        .line_height(px(20.0))
        // A press here edits the harness's text: it keeps the terminal focused and never
        // reaches the dock or the grid.
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, event, window, cx| {
                cx.stop_propagation();
                this.composer_mouse_down(event, window, cx);
            }),
        )
        .on_mouse_down(
            gpui::MouseButton::Right,
            cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.composer_context_menu(event.position, window, cx);
            }),
        )
        .child(render_composer_text(
            composer,
            &placeholder,
            colors,
            theme,
            input_geometry,
        ));

    let hint_bar = (!composer.hint.is_empty() && picker.is_none()).then(|| {
        div()
            .px(px(14.0))
            .pb(px(4.0))
            .text_size(px(12.0))
            .text_color(theme.text_subtle)
            .truncate()
            .child(composer.hint.clone())
    });

    // ---- left: model · effort · steps · busy
    let model_fg = if can_command {
        theme.text
    } else {
        theme.text_muted
    };
    let model_btn = control("harness-model-chip", theme, can_command)
        .debug_selector(|| "harness-model-chip".into())
        .map(|el| {
            let tip = if can_command {
                tip("Choose model", Some("/model"))
            } else {
                tip_with(
                    "Choose model",
                    Some("Send or clear your message first".into()),
                    None,
                )
            };
            with_tip(el, "harness-model-chip", tip, &mut tips, cx)
        })
        .when(can_command, |el| {
            el.on_click(cx.listener(|this, _, _, cx| this.open_harness_model_picker(cx)))
        })
        .child(
            div()
                .size(px(8.0))
                .rounded_full()
                .bg(provider_color(provider, theme)),
        )
        .child(
            div()
                .max_w(px(model_max))
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_color(model_fg)
                .child(model_short.to_owned()),
        )
        .when(!provider.is_empty() && show_provider, |el| {
            el.child(
                div()
                    .text_color(theme.text_subtle)
                    .child(provider.to_owned()),
            )
        })
        .child(icon(IconName::ChevronsUpDown, 12.0, theme.text_subtle));

    let effort = effort_level.map(|level| {
        render_effort(
            level,
            EffortView {
                prefix: effort_prefix,
                name: effort_name,
                enabled: can_effort,
                open: effort_menu_open,
            },
            theme,
            reduced,
            &mut tips,
            cx,
        )
    });

    let steps_btn = (card_count > 0).then(|| {
        let fg = if drawer_open {
            theme.text
        } else {
            theme.text_muted
        };
        control("harness-dock-steps", theme, true)
            .debug_selector(|| "harness-dock-steps".into())
            .when(drawer_open, |el| el.bg(theme.selection))
            .map(|el| {
                let label = if drawer_open {
                    "Hide tool steps"
                } else {
                    "Show tool steps"
                };
                with_tip(
                    el,
                    "harness-dock-steps",
                    tip(label, Some("⌃O")),
                    &mut tips,
                    cx,
                )
            })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_latest_harness_card(cx)))
            .child(icon(
                IconName::ListChecks,
                14.0,
                if drawer_open { theme.accent } else { fg },
            ))
            .child(div().text_color(fg).child(if steps_label {
                format!(
                    "{card_count} step{}",
                    if card_count == 1 { "" } else { "s" }
                )
            } else {
                card_count.to_string()
            }))
    });

    let busy = is_busy.then(|| {
        let spinner = icon(IconName::Loader, 14.0, theme.text_muted);
        let spinner = if reduced {
            spinner.into_any_element()
        } else {
            spinner
                .with_animation(
                    "harness-busy-spinner",
                    Animation::new(Duration::from_millis(900)).repeat(),
                    |icon, t| icon.rotation(radians(t * std::f32::consts::TAU)),
                )
                .into_any_element()
        };
        div()
            .id("harness-busy")
            .flex()
            .items_center()
            .gap(px(8.0))
            .h(px(CONTROL_H))
            .pl(px(8.0))
            .min_w_0()
            .flex_shrink(1.0)
            .text_size(px(LABEL))
            .map(|el| {
                with_tip(
                    el,
                    "harness-busy",
                    tip(status.busy.clone(), None),
                    &mut tips,
                    cx,
                )
            })
            .child(spinner)
            .when(busy_text, |el| {
                el.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.text_muted)
                        .child(status.busy.clone()),
                )
            })
    });

    let left_controls = div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(model_btn)
        .children(effort)
        .children(steps_btn)
        .children(busy);

    // ---- right: context · send/stop
    let mut right_controls = div().flex().flex_none().items_center().gap(px(8.0));
    if status.context_window > 0 {
        let fraction = (status.context_used as f64 / status.context_window as f64).min(1.0);
        let pct = (fraction * 100.0).round() as u64;
        let left = status.context_window.saturating_sub(status.context_used);
        let color = if pct >= 85 {
            theme.danger
        } else if pct >= 60 {
            theme.warning
        } else {
            theme.text_muted
        };
        let mut detail = format!("{} left", short_tokens(left));
        if status.cost_micros > 0 {
            detail.push_str(&format!(
                " · {} this session",
                format_cost(status.cost_micros)
            ));
        }
        right_controls = right_controls.child(
            div()
                .id("harness-context")
                .flex()
                .items_center()
                .gap(px(6.0))
                .h(px(CONTROL_H))
                .px(px(6.0))
                .rounded(px(7.0))
                .text_size(px(12.0))
                .map(|el| {
                    let tip = tip_with(
                        format!(
                            "{pct}% of {} context used",
                            short_tokens(status.context_window)
                        ),
                        Some(detail),
                        None,
                    );
                    with_tip(el, "harness-context", tip, &mut tips, cx)
                })
                .child(context_ring(fraction as f32, theme.border_strong, color))
                .when(context_pct, |el| {
                    el.child(div().text_color(color).child(format!("{pct}%")))
                }),
        );
    }
    right_controls = right_controls.child(render_send(
        SendView {
            is_busy,
            has_text,
            has_modal,
            ready: has_text || !composer.images.is_empty(),
            stop_label,
            window_active,
        },
        theme,
        &mut tips,
        cx,
    ));

    let toolbar = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .pl(px(6.0))
        .pr(px(8.0))
        .pb(px(8.0))
        .child(left_controls)
        .child(right_controls);

    let card = div()
        .id("harness-composer-card")
        .debug_selector(|| "harness-composer-card".into())
        .w_full()
        .rounded(px(14.0))
        .bg(theme.raised)
        .border_1()
        .border_color(if focused && window_active {
            theme.accent.alpha(0.42)
        } else {
            theme.border
        })
        .shadow(float_shadow())
        .flex()
        .flex_col()
        .when(!window_active, |el| el.opacity(0.82))
        .children(top_strip)
        .child(input_area)
        .children(hint_bar)
        .child(toolbar);

    let picker_panel = picker.map(|p| render_picker(p, &composer.text, width, theme, cx));
    let tip = render_tip(tips, theme);

    div()
        .id("harness-composer-dock")
        .debug_selector(|| "harness-composer-dock".into())
        .flex_none()
        .w_full()
        .bg(background)
        .px(px(16.0))
        .pt(px(6.0))
        .pb(px(12.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .relative()
        .cursor_default()
        .occlude()
        .child(
            canvas(
                move |bounds, _, _| tip_layout.borrow_mut().dock = Some(bounds),
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
                // A click anywhere outside an open picker closes it.
                this.dismiss_harness_picker(cx);
                cx.stop_propagation();
            }),
        )
        .children(picker_panel)
        .child(card)
        .children(tip)
        .into_any_element()
}

/// The context gauge: a 16px pie filled clockwise from the top inside a thin ring, so it
/// reads as "how full" rather than as a spinner.
fn context_ring(fraction: f32, track: Hsla, fill: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let center = bounds.center();
            let outer = f32::from(bounds.size.width.min(bounds.size.height)) / 2.0 - 0.75;
            let at = |r: f32, angle: f32| {
                point(
                    center.x + px(r * angle.sin()),
                    center.y - px(r * angle.cos()),
                )
            };
            let mut ring = PathBuilder::stroke(px(1.5));
            let radii = point(px(outer), px(outer));
            ring.move_to(at(outer, 0.0));
            ring.arc_to(radii, px(0.0), false, true, at(outer, std::f32::consts::PI));
            ring.arc_to(radii, px(0.0), false, true, at(outer, 0.0));
            if let Ok(path) = ring.build() {
                window.paint_path(path, track);
            }
            if fraction <= 0.0 {
                return;
            }
            let r = outer - 2.75;
            let radii = point(px(r), px(r));
            let mut pie = PathBuilder::fill();
            if fraction >= 0.995 {
                pie.move_to(at(r, 0.0));
                pie.arc_to(radii, px(0.0), false, true, at(r, std::f32::consts::PI));
                pie.arc_to(radii, px(0.0), false, true, at(r, 0.0));
            } else {
                // Never thinner than a visible sliver.
                let angle = (fraction * std::f32::consts::TAU).max(0.4);
                pie.move_to(center);
                pie.line_to(at(r, 0.0));
                pie.arc_to(
                    radii,
                    px(0.0),
                    angle > std::f32::consts::PI,
                    true,
                    at(r, angle),
                );
            }
            pie.close();
            if let Ok(path) = pie.build() {
                window.paint_path(path, fill);
            }
        },
    )
    .flex_none()
    .size(px(16.0))
}

struct SendView {
    is_busy: bool,
    has_text: bool,
    has_modal: bool,
    ready: bool,
    stop_label: bool,
    window_active: bool,
}

/// Send when idle; mid-turn it steers with text typed, and is Stop with none.
fn render_send(
    view: SendView,
    theme: Theme,
    tips: &mut Tips,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    const ID: &str = "harness-send-btn";
    let stopping = view.is_busy && !view.has_text && !view.has_modal;
    let base = div()
        .id("harness-send-btn")
        .debug_selector(|| "harness-send-btn".into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(CONTROL_H))
        .min_w(px(CONTROL_H))
        .rounded_full()
        .cursor_default()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| this.submit_harness_input(cx)));
    if stopping {
        let fg = theme.danger;
        return base
            .gap(px(6.0))
            .when(view.stop_label, |el| el.pl(px(10.0)).pr(px(12.0)))
            .bg(fg.alpha(0.16))
            .hover(move |h| h.bg(fg.alpha(0.24)))
            .active(move |a| a.bg(fg.alpha(0.32)))
            .text_color(fg)
            .text_size(px(LABEL))
            .font_weight(FontWeight::MEDIUM)
            .map(|el| with_tip(el, ID, tip("Stop the agent", Some("esc")), tips, cx))
            .child(icon(IconName::Stop, 12.0, fg))
            .when(view.stop_label, |el| el.child("Stop"))
            .into_any_element();
    }
    let (label, key) = if view.is_busy && view.ready {
        ("Steer this turn", Some("⏎"))
    } else if view.ready {
        ("Send", Some("⏎"))
    } else {
        ("Type a message to send", None)
    };
    let tooltip = tip(label, key);
    if view.ready {
        let (bg, fg, hover) = if view.window_active {
            (theme.accent, theme.on_accent, theme.accent_hover)
        } else {
            (theme.border_strong, theme.text, theme.border_strong)
        };
        base.w(px(CONTROL_H))
            .bg(bg)
            .hover(move |h| h.bg(hover))
            .active(move |a| a.bg(bg.opacity(0.8)))
            .map(|el| with_tip(el, ID, tooltip, tips, cx))
            .child(icon(IconName::ArrowUp, 16.0, fg))
            .into_any_element()
    } else {
        base.w(px(CONTROL_H))
            .bg(theme.hover)
            .map(|el| with_tip(el, ID, tooltip, tips, cx))
            .child(icon(IconName::ArrowUp, 16.0, theme.text_subtle))
            .into_any_element()
    }
}

struct EffortView {
    /// Show "Effort" before the level.
    prefix: bool,
    /// Show the level's name (else only the gauge icon).
    name: bool,
    enabled: bool,
    open: bool,
}

/// The effort pop-up button, and its menu above it while open. The wheel over the button
/// steps the level.
fn render_effort(
    level: usize,
    view: EffortView,
    theme: Theme,
    reduced: bool,
    tips: &mut Tips,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let name = THINK_NAMES.get(level).copied().unwrap_or("Medium");
    let fg = if !view.enabled || level == 0 {
        theme.text_muted
    } else {
        theme.text
    };
    let button = control("harness-thinking-chip", theme, view.enabled)
        .debug_selector(|| "harness-thinking-chip".into())
        .when(view.open, |el| el.bg(theme.hover))
        .when(!view.open, |el| {
            let tip = if view.enabled {
                tip_with(
                    "Reasoning effort",
                    Some("Click to choose · scroll to step".into()),
                    Some("/think"),
                )
            } else {
                tip_with(
                    "Reasoning effort",
                    Some("Send or clear your message first".into()),
                    None,
                )
            };
            with_tip(el, "harness-thinking-chip", tip, tips, cx)
        })
        .when(view.enabled, |el| {
            el.on_click(cx.listener(|this, _, _, cx| this.toggle_harness_effort_menu(cx)))
                .on_scroll(cx.listener(|this, event, window, cx| {
                    this.scroll_harness_effort(event, window, cx)
                }))
        })
        .when(!view.name, |el| {
            el.child(icon(IconName::Gauge, 14.0, theme.text_muted))
        })
        .when(view.prefix, |el| {
            el.child(div().text_color(theme.text_subtle).child("Effort"))
        })
        .when(view.name, |el| {
            el.child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .child(name),
            )
        })
        .child(icon(IconName::ChevronsUpDown, 12.0, theme.text_subtle));

    let menu = view
        .open
        .then(|| render_effort_menu(level, theme, reduced, cx));
    div()
        .relative()
        .flex_none()
        .child(button)
        .children(menu)
        .into_any_element()
}

/// A small macOS-style menu of the seven levels: the current one checked, the row under
/// the mouse filled with the accent.
fn render_effort_menu(
    level: usize,
    theme: Theme,
    reduced: bool,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let rows = THINK_NAMES.iter().enumerate().map(|(i, name)| {
        let group: SharedString = format!("harness-effort-row-{i}").into();
        let here = i == level;
        div()
            .id(("harness-effort-row", i))
            .debug_selector(move || format!("harness-effort-row-{i}"))
            .group(group.clone())
            .flex()
            .items_center()
            .gap(px(6.0))
            .h(px(28.0))
            .pl(px(6.0))
            .pr(px(10.0))
            .rounded(px(6.0))
            .cursor_default()
            .text_size(px(LABEL))
            .text_color(theme.text)
            .hover(|h| h.bg(theme.accent).text_color(theme.on_accent))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| this.choose_harness_effort(i, cx)))
            .child(div().w(px(16.0)).flex().justify_center().when(here, |el| {
                el.child(
                    svg()
                        .path(IconName::Check.path())
                        .size(px(13.0))
                        .text_color(theme.text)
                        .group_hover(group.clone(), |s| s.text_color(theme.on_accent)),
                )
            }))
            .child(
                div()
                    .flex_1()
                    .font_weight(if here {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .child(*name),
            )
            .child(level_bars(i, theme, Some(group)))
    });
    let panel = div()
        .id("harness-effort-menu")
        .absolute()
        .bottom(px(CONTROL_H + 8.0))
        .left(px(-4.0))
        .w(px(208.0))
        .p(px(5.0))
        .rounded(px(10.0))
        .bg(theme.overlay)
        .border_1()
        .border_color(theme.border)
        .shadow(float_shadow())
        .flex()
        .flex_col()
        .occlude()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_harness_effort_menu(cx)))
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .px(px(8.0))
                .pt(px(4.0))
                .pb(px(4.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_subtle)
                .child("Reasoning effort"),
        )
        .children(rows);
    let panel = if reduced {
        panel.into_any_element()
    } else {
        panel
            .with_animation(
                "harness-effort-menu-enter",
                enter_animation(OVERLAY_DURATION),
                |el, t| el.opacity(opacity_for(t)).mb(offset_px(-4.0, t)),
            )
            .into_any_element()
    };
    deferred(panel).with_priority(2).into_any_element()
}

/// A level's place on the scale as six small rising bars.
fn level_bars(level: usize, theme: Theme, group: Option<SharedString>) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_end()
        .gap(px(2.0))
        .h(px(12.0))
        .children((1..THINK_LEVELS.len()).map(move |n| {
            let lit = n <= level;
            let bar = div()
                .w(px(3.0))
                .h(px(3.0 + n as f32 * 1.5))
                .rounded(px(1.0))
                .bg(if lit { theme.text_muted } else { theme.border });
            match &group {
                Some(group) => bar.group_hover(group.clone(), move |s| {
                    s.bg(if lit {
                        theme.on_accent
                    } else {
                        theme.on_accent.alpha(0.35)
                    })
                }),
                None => bar,
            }
        }))
}

struct Placeholder<'a> {
    model: &'a str,
    is_busy: bool,
    has_modal: bool,
    with_hint: bool,
}

/// Colours of the caret and the selection highlight.
#[derive(Clone, Copy)]
struct InputColors {
    caret: Hsla,
    selection: Hsla,
}

fn render_composer_text(
    composer: &HarnessComposer,
    placeholder: &Placeholder,
    colors: InputColors,
    theme: Theme,
    slot: Rc<RefCell<Option<InputGeometry>>>,
) -> AnyElement {
    let caret_color = colors.caret;
    if composer.text.is_empty() {
        let (text, hint) = if placeholder.has_modal {
            ("Type to filter…".to_owned(), "")
        } else if placeholder.is_busy {
            ("Steer this turn, or Tab to queue next…".to_owned(), "")
        } else if placeholder.model.is_empty() {
            ("Ask anything…".to_owned(), "   ⏎ send  ·  ⇧⏎ new line")
        } else {
            (
                format!("Message {}…", placeholder.model),
                "   ⏎ send  ·  ⇧⏎ new line",
            )
        };
        let hint = if placeholder.with_hint { hint } else { "" };
        let mut combined = String::with_capacity(4 + text.len() + hint.len());
        combined.push('▎');
        let caret_end = combined.len();
        combined.push_str(&text);
        let text_end = combined.len();
        combined.push_str(hint);
        let styled = StyledText::new(combined).with_highlights([
            (
                0..caret_end,
                HighlightStyle {
                    color: Some(caret_color),
                    ..HighlightStyle::default()
                },
            ),
            (
                caret_end..text_end,
                HighlightStyle {
                    color: Some(theme.text_subtle),
                    ..HighlightStyle::default()
                },
            ),
            (
                text_end..text_end + hint.len(),
                HighlightStyle {
                    color: Some(theme.text_subtle.alpha(0.55)),
                    ..HighlightStyle::default()
                },
            ),
        ]);
        // Nothing to hit-test: every click puts the caret at the start.
        slot.borrow_mut().take();
        return div().truncate().child(styled).into_any_element();
    }

    let display: SharedString = if composer.secret {
        composer
            .text
            .chars()
            .map(|c| if c == '\n' { '\n' } else { '•' })
            .collect::<String>()
            .into()
    } else {
        composer.text.clone().into()
    };
    let char_len = composer.text.chars().count();
    let cursor = composer.cursor.min(char_len);
    let selection = composer
        .selection()
        .map(|r| r.start.min(char_len)..r.end.min(char_len))
        .filter(|r| !r.is_empty());
    let text = StyledText::new(display.clone());
    let layout = text.layout().clone();
    // Painted under the text, after every element is laid out: the selection, the caret,
    // and the layout kept for hit-testing the pointer.
    let overlay = canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            let geometry = InputGeometry { layout, display };
            if let Some(range) = selection.clone() {
                for rect in geometry.selection_rects(range) {
                    window.paint_quad(fill(rect, colors.selection).corner_radii(px(2.0)));
                }
            } else if let Some(origin) = geometry
                .caret_origin(cursor)
                .filter(|_| colors.caret.a > 0.0)
            {
                let line_height = geometry.line_height();
                let caret = Bounds::new(
                    point(origin.x - px(0.5), origin.y + px(1.5)),
                    gpui::size(px(2.0), line_height - px(3.0)),
                );
                window.paint_quad(fill(caret, colors.caret).corner_radii(px(1.0)));
            }
            *slot.borrow_mut() = Some(geometry);
        },
    )
    .absolute()
    .inset_0();

    div()
        .relative()
        .w_full()
        .text_color(theme.text)
        .child(overlay)
        .child(text)
        .into_any_element()
}

/// The picker popover above the composer: a list (models, levels, commands) with a
/// search field, a scrollbar, and wheel scrolling.
fn render_picker(
    picker: &HarnessPicker,
    filter: &str,
    width: f32,
    theme: Theme,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let kind = match picker.title.as_str() {
        "Commands" => Kind::Commands,
        "Thinking level" => Kind::Thinking,
        _ => Kind::Generic,
    };
    let count = if picker.total == 0 {
        "No match".to_owned()
    } else {
        format!("{} of {}", picker.current, picker.total)
    };

    let header = div()
        .flex()
        .items_center()
        .gap(px(10.0))
        .px(px(14.0))
        .h(px(40.0))
        .border_b_1()
        .border_color(theme.border_subtle)
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(13.0))
                .text_color(theme.text)
                .child(picker.title.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13.0))
                .truncate()
                .child(if filter.is_empty() {
                    div()
                        .text_color(theme.text_subtle)
                        .child(if kind == Kind::Thinking {
                            ""
                        } else {
                            "Type to filter…"
                        })
                } else {
                    div().text_color(theme.text).child(format!("{filter}▎"))
                }),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(theme.text_subtle)
                .child(count),
        );

    let rows = picker
        .items
        .iter()
        .enumerate()
        .map(|(idx, item)| render_row(idx, item, kind, theme, cx))
        .collect::<Vec<_>>();

    // Scrollbar: where the visible window sits in the whole filtered list.
    let shown = picker.items.len().max(1);
    let total = picker.total.max(shown);
    let list_h = ROW_H * shown as f32;
    let scrollbar = (total > shown).then(|| {
        let thumb_h = (list_h * shown as f32 / total as f32).max(20.0);
        let top = (list_h - thumb_h) * picker.above as f32 / (total - shown) as f32;
        div()
            .absolute()
            .right(px(-3.0))
            .top(px(0.0))
            .w(px(4.0))
            .h(px(list_h))
            .child(
                div()
                    .absolute()
                    .top(px(top))
                    .w_full()
                    .h(px(thumb_h))
                    .rounded_full()
                    .bg(theme.border_strong),
            )
    });

    let list = div()
        .id("harness-picker-list")
        .relative()
        .px(px(6.0))
        .py(px(6.0))
        .on_scroll(
            cx.listener(|this, event, window, cx| this.scroll_harness_picker(event, window, cx)),
        )
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .children(rows)
                .children(scrollbar),
        );

    let key = |k: &str, what: &str| {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .h(px(18.0))
                    .min_w(px(18.0))
                    .px(px(5.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .bg(theme.raised)
                    .border_1()
                    .border_color(theme.border)
                    .text_color(theme.text_muted)
                    .child(k.to_owned()),
            )
            .child(div().text_color(theme.text_subtle).child(what.to_owned()))
    };
    let footer = div()
        .flex()
        .items_center()
        .gap(px(16.0))
        .px(px(14.0))
        .h(px(34.0))
        .border_t_1()
        .border_color(theme.border_subtle)
        .text_size(px(11.0))
        .child(key("↑↓", "Move"))
        .child(match kind {
            Kind::Commands => key("⇥", "Complete"),
            _ => key("⏎", "Choose"),
        })
        .when(kind == Kind::Commands, |el| el.child(key("⏎", "Run")))
        .child(key("esc", "Close"));

    let panel = div()
        .id("harness-picker")
        .w(px((width - 48.0).clamp(
            260.0,
            if kind == Kind::Commands { 520.0 } else { 560.0 },
        )))
        .max_w_full()
        .rounded(px(12.0))
        .overflow_hidden()
        .bg(theme.overlay)
        .border_1()
        .border_color(theme.border)
        .shadow(float_shadow())
        .flex()
        .flex_col()
        // Clicks inside the picker never count as "outside".
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(header)
        .child(list)
        .child(footer);

    if MotionSettings::is_reduced(cx) {
        return panel.into_any_element();
    }
    let key = picker
        .title
        .bytes()
        .fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize));
    panel
        .with_animation(
            ("harness-picker-enter", key),
            enter_animation(OVERLAY_DURATION),
            |el, t| el.opacity(opacity_for(t)).mt(offset_px(6.0, t)),
        )
        .into_any_element()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Commands,
    Thinking,
    Generic,
}

fn render_row(
    idx: usize,
    item: &xctx_term::HarnessPickerItem,
    kind: Kind,
    theme: Theme,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let selected = item.selected;
    let mut current = false;
    let mut meta = Vec::new();
    let mut about = Vec::new();
    for part in item.note.split(" · ").filter(|p| !p.is_empty()) {
        if part == "current" {
            current = true;
        } else if let Some(rest) = part.strip_prefix('✓') {
            meta.push(rest.trim().to_owned());
        } else {
            about.push(part);
        }
    }
    let (name, provider) = match item.label.split_once('/') {
        Some((p, n)) if kind == Kind::Generic => (n, p),
        _ => (item.label.as_str(), ""),
    };
    // The level a /think row stands for, by label.
    let think = THINK_LEVELS.iter().position(|l| *l == item.label);

    div()
        .id(("harness-picker-row", idx))
        .debug_selector(move || format!("harness-picker-row-{idx}"))
        .relative()
        .flex()
        .items_center()
        .gap(px(8.0))
        .h(px(ROW_H))
        .pl(px(6.0))
        .pr(px(14.0))
        .rounded(px(7.0))
        .cursor_default()
        .when(selected, |el| el.bg(theme.selection))
        .when(!selected, |el| el.hover(|h| h.bg(theme.hover)))
        .active(|a| a.bg(theme.accent.alpha(0.24)))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, _, cx| this.select_harness_picker_row(idx, cx)))
        // A check marks what is in use now, as in a macOS menu.
        .when(kind != Kind::Commands, |el| {
            el.child(
                div()
                    .w(px(18.0))
                    .flex()
                    .flex_none()
                    .justify_center()
                    .when(current, |el| {
                        el.child(icon(IconName::Check, 13.0, theme.accent))
                    }),
            )
        })
        .when(kind == Kind::Commands, |el| el.pl(px(12.0)))
        .when(kind == Kind::Generic && !provider.is_empty(), |el| {
            el.child(
                div()
                    .size(px(7.0))
                    .flex_none()
                    .rounded_full()
                    .bg(provider_color(provider, theme)),
            )
        })
        .child(
            div()
                .when(kind == Kind::Commands, |el| el.w(px(96.0)).flex_none())
                .when(kind == Kind::Thinking, |el| el.w(px(84.0)).flex_none())
                .min_w_0()
                .truncate()
                .text_size(px(13.0))
                .font_weight(if selected || current {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(match kind {
                    Kind::Commands => theme.accent,
                    _ => theme.text,
                })
                .child(match think {
                    Some(level) if kind == Kind::Thinking => THINK_NAMES[level].to_owned(),
                    _ => name.to_owned(),
                }),
        )
        .when(!provider.is_empty(), |el| {
            el.child(
                div()
                    .flex_none()
                    .text_size(px(12.0))
                    .text_color(theme.text_subtle)
                    .child(provider.to_owned()),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.0))
                .text_color(theme.text_subtle)
                .child(about.join(" · ")),
        )
        .children(meta.into_iter().map(|m| {
            div()
                .flex_none()
                .px(px(6.0))
                .h(px(18.0))
                .flex()
                .items_center()
                .rounded(px(4.0))
                .bg(theme.hover)
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .child(m)
        }))
        .when_some(think.filter(|_| kind == Kind::Thinking), |el, level| {
            el.child(level_bars(level, theme, None))
        })
        .into_any_element()
}

pub(crate) fn think_level(level: &str) -> usize {
    THINK_LEVELS.iter().position(|l| *l == level).unwrap_or(3)
}

fn short_tokens(tokens: u64) -> String {
    let (value, suffix) = match tokens {
        1_000_000.. => (tokens as f64 / 1e6, "M"),
        1_000.. => (tokens as f64 / 1e3, "k"),
        _ => return tokens.to_string(),
    };
    let s = format!("{value:.1}");
    format!("{}{suffix}", s.trim_end_matches('0').trim_end_matches('.'))
}

fn format_cost(micros: u64) -> String {
    let dollars = micros as f64 / 1_000_000.0;
    if dollars >= 0.1 {
        format!("${dollars:.2}")
    } else {
        format!("${dollars:.4}")
    }
}
