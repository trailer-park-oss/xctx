//! The native composer xctx draws for `xctx-harness` (`OSC 7772`): the input card, its
//! control bar, and the pickers (`/model`, `/think`, the slash-command menu).
//!
//! Design: one solid surface, neutral greys, a single accent. Colour carries meaning only:
//! the accent marks what is selected or active; success, warning and danger say how the
//! session is doing (idle/busy lamp, context pressure, Stop).

use gpui::{
    Animation, AnimationExt, AnyElement, BoxShadow, Context, FontWeight, HighlightStyle,
    InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, StyledText,
    div, point, prelude::FluentBuilder, px, rgba,
};
use std::time::Duration;
use xctx_term::{HarnessComposer, HarnessPicker, HarnessStatus};
use xctx_ui::motion::{OVERLAY_DURATION, enter_animation};
use xctx_ui::{MotionSettings, Theme, offset_px, opacity_for};

use crate::TerminalView;

/// Reasoning levels in the order the harness defines them.
pub(crate) const THINK_LEVELS: [&str; 7] =
    ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Height of one picker row; the scrollbar is sized from it.
const ROW_H: f32 = 30.0;

/// One soft shadow for anything floating above the terminal.
fn float_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: rgba(0x00000059).into(),
        offset: point(px(0.0), px(8.0)),
        blur_radius: px(24.0),
        spread_radius: px(-8.0),
        inset: false,
    }]
}

/// A thin vertical rule between groups in the control bar.
fn divider(theme: Theme) -> gpui::Div {
    div().w(px(1.0)).h(px(14.0)).bg(theme.border_subtle)
}

/// A borderless control: quiet until hovered.
fn ghost(id: &'static str, theme: Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(26.0))
        .px(px(8.0))
        .rounded(px(7.0))
        .cursor_pointer()
        .hover(move |h| h.bg(theme.hover))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// Layout facts the dock needs besides the harness state.
pub(crate) struct DockView {
    pub card_count: usize,
    pub drawer_open: bool,
    pub focused: bool,
    /// Width of the terminal pane in pixels; the bar drops detail as it narrows.
    pub width: f32,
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
        focused,
        width,
    } = view;
    let theme = Theme::of(cx);
    // What fits: the bar drops detail in steps as the pane narrows instead of overlapping.
    let wide = width >= 900.0;
    let medium = width >= 700.0;
    let roomy = width >= 560.0;
    let is_busy = !status.busy.is_empty();
    let has_text = !composer.text.trim().is_empty();
    let has_modal = !composer.modal_title.is_empty() && picker.is_none();
    let model_short = status
        .model
        .split_once('/')
        .map_or(status.model.as_str(), |(_, id)| id);

    // Modal question, attached images, flash notice.
    let top_strip =
        (has_modal || !composer.images.is_empty() || !composer.flash.is_empty()).then(|| {
            let tag = |text: String, color: gpui::Hsla| {
                div()
                    .px(px(8.0))
                    .py(px(2.0))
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
                .px(px(14.0))
                .pt(px(10.0))
                .text_size(Theme::TEXT_XS)
                .when(has_modal, |el| {
                    el.child(tag(composer.modal_title.clone(), theme.accent))
                })
                .children(
                    composer
                        .images
                        .iter()
                        .map(|badge| tag(badge.clone(), theme.text_muted)),
                )
                .when(!composer.flash.is_empty(), |el| {
                    el.child(tag(composer.flash.clone(), theme.warning))
                })
        });

    let caret_color = if focused {
        theme.accent
    } else {
        theme.text_subtle
    };
    let input_area = div()
        .id("harness-input-scroll")
        .w_full()
        .px(px(14.0))
        .pt(px(12.0))
        .pb(px(8.0))
        .min_h(px(40.0))
        .max_h(px(148.0))
        .overflow_y_scroll()
        .cursor_text()
        .text_size(px(13.5))
        .line_height(px(20.0))
        .child(render_composer_text(
            composer,
            model_short,
            caret_color,
            theme,
            is_busy,
            has_modal,
        ));

    let hint_bar = (!composer.hint.is_empty() && picker.is_none()).then(|| {
        div()
            .px(px(14.0))
            .pb(px(4.0))
            .text_size(Theme::TEXT_XS)
            .text_color(theme.text_subtle)
            .truncate()
            .child(composer.hint.clone())
    });

    // ---- control bar, left: model · effort · steps · busy
    let lamp_color = if is_busy {
        theme.warning
    } else {
        theme.success
    };
    let lamp = div().size(px(6.0)).rounded_full().bg(lamp_color);
    let lamp = if is_busy && !MotionSettings::is_reduced(cx) {
        lamp.with_animation(
            "harness-busy-lamp",
            Animation::new(Duration::from_millis(1200)).repeat(),
            |el, t| el.opacity(0.3 + 0.7 * (t * std::f32::consts::PI).sin()),
        )
        .into_any_element()
    } else {
        lamp.into_any_element()
    };
    let provider = status.model.split_once('/').map_or("", |(p, _)| p);
    let model_btn = ghost("harness-model-chip", theme)
        .on_click(cx.listener(|this, _, _, cx| this.open_harness_model_picker(cx)))
        .child(lamp)
        .child(
            div()
                .max_w(px(if medium { 220.0 } else { 120.0 }))
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(model_short.to_owned()),
        )
        .when(!provider.is_empty() && wide, |el| {
            el.child(
                div()
                    .text_color(theme.text_subtle)
                    .child(provider.to_owned()),
            )
        })
        .child(div().text_color(theme.text_subtle).child("⌄"));

    let effort =
        (!status.thinking.is_empty()).then(|| render_effort(&status.thinking, medium, theme, cx));

    let steps_btn = (card_count > 0 && roomy).then(|| {
        ghost("harness-dock-steps", theme)
            .when(drawer_open, |el| el.bg(theme.selection))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_latest_harness_card(cx)))
            .child(
                div()
                    .text_color(if drawer_open {
                        theme.text
                    } else {
                        theme.text_muted
                    })
                    .child(format!(
                        "{} {card_count} step{}",
                        if drawer_open { "▾" } else { "▸" },
                        if card_count == 1 { "" } else { "s" }
                    )),
            )
    });

    let busy_label = (is_busy && medium).then(|| {
        div()
            .pl(px(4.0))
            .max_w(px(200.0))
            .text_color(theme.text_muted)
            .truncate()
            .child(status.busy.clone())
    });

    let left_controls = div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .min_w_0()
        .flex_shrink(1.0)
        .overflow_hidden()
        .child(model_btn)
        .when(effort.is_some(), |el| el.child(divider(theme)))
        .children(effort)
        .when(steps_btn.is_some(), |el| el.child(divider(theme)))
        .children(steps_btn)
        .children(busy_label);

    // ---- control bar, right: context · cost · send
    let mut right_controls = div().flex().items_center().gap(px(12.0)).flex_none();
    if status.context_window > 0 {
        let fraction = (status.context_used as f64 / status.context_window as f64).min(1.0);
        let pct = (fraction * 100.0).round() as u64;
        let left = status.context_window.saturating_sub(status.context_used);
        let (fill_color, pct_color) = if pct >= 85 {
            (theme.danger, theme.danger)
        } else if pct >= 60 {
            (theme.warning, theme.warning)
        } else {
            (theme.text_muted, theme.text_muted)
        };
        const TRACK: f32 = 56.0;
        let fill = if status.context_used == 0 {
            0.0
        } else {
            (fraction as f32 * TRACK).max(2.0)
        };
        right_controls = right_controls.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .when(roomy, |el| {
                    el.child(
                        div()
                            .w(px(TRACK))
                            .h(px(4.0))
                            .rounded_full()
                            .bg(theme.border)
                            .child(div().h_full().w(px(fill)).rounded_full().bg(fill_color)),
                    )
                })
                .child(div().text_color(pct_color).child(format!("{pct}%")))
                .when(medium, |el| {
                    el.child(
                        div()
                            .text_color(theme.text_subtle)
                            .child(format!("{} left", short_tokens(left))),
                    )
                }),
        );
    }
    if status.cost_micros > 0 && wide {
        right_controls = right_controls.child(
            div()
                .text_color(theme.text_subtle)
                .child(format_cost(status.cost_micros)),
        );
    }

    // Send when idle; mid-turn it is Steer with text typed, Stop with none.
    let stopping = is_busy && !has_text && !has_modal;
    let ready = has_text || !composer.images.is_empty();
    let (label, bg, fg) = if stopping {
        ("■  Stop", theme.danger.alpha(0.16), theme.danger)
    } else if is_busy && ready {
        ("↳  Steer", theme.accent, theme.on_accent)
    } else if ready {
        ("↑", theme.accent, theme.on_accent)
    } else {
        ("↑", theme.hover, theme.text_subtle)
    };
    let send_btn = div()
        .id("harness-send-btn")
        .h(px(28.0))
        .min_w(px(28.0))
        .px(px(if label.len() > 3 { 10.0 } else { 0.0 }))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .bg(bg)
        .text_color(fg)
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|h| h.opacity(0.85))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| this.submit_harness_input(cx)))
        .child(label);
    right_controls = right_controls.child(send_btn);

    let toolbar = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(10.0))
        .gap_y(px(4.0))
        .px(px(6.0))
        .pb(px(6.0))
        .text_size(Theme::TEXT_XS)
        .child(left_controls)
        .child(right_controls);

    let card = div()
        .id("harness-composer-card")
        .w_full()
        .rounded(px(12.0))
        .bg(theme.raised)
        .border_1()
        .border_color(if focused {
            theme.accent.alpha(0.45)
        } else {
            theme.border
        })
        .shadow(float_shadow())
        .flex()
        .flex_col()
        .children(top_strip)
        .child(input_area)
        .children(hint_bar)
        .child(toolbar);

    let picker_panel = picker.map(|p| render_picker(p, &composer.text, width, theme, cx));

    div()
        .id("harness-composer-dock")
        .flex_none()
        .w_full()
        .px(px(14.0))
        .pt(px(4.0))
        .pb(px(14.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .occlude()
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
        .into_any_element()
}

/// Reasoning effort, inline in the bar: seven stops on a track. Click a stop to set it;
/// click the name to open the full list.
fn render_effort(
    level: &str,
    with_track: bool,
    theme: Theme,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let current = think_level(level);
    const GAP: f32 = 15.0;
    const DOT: f32 = 8.0;
    let width = GAP * (THINK_LEVELS.len() - 1) as f32 + DOT;
    let reach = GAP * current as f32;
    let stops = THINK_LEVELS.iter().enumerate().map(|(i, name)| {
        let lit = i <= current && current > 0;
        let here = i == current;
        div()
            .id(("harness-effort-stop", i))
            .absolute()
            .left(px(GAP * i as f32 - 3.0))
            .top(px(0.0))
            .size(px(DOT + 6.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| this.set_harness_thinking(name, cx)))
            .child(
                div()
                    .size(px(if here { DOT + 2.0 } else { DOT - 2.0 }))
                    .rounded_full()
                    .when(here, |el| {
                        el.bg(theme.raised)
                            .border_2()
                            .border_color(if current == 0 {
                                theme.text_muted
                            } else {
                                theme.accent
                            })
                    })
                    .when(!here, |el| {
                        el.bg(if lit {
                            theme.accent
                        } else {
                            theme.border_strong
                        })
                        .hover(|h| h.bg(theme.text_muted))
                    }),
            )
    });
    let track = div()
        .relative()
        .w(px(width + 6.0))
        .h(px(DOT + 6.0))
        .child(
            div()
                .absolute()
                .left(px(DOT / 2.0 + 3.0))
                .top(px(DOT / 2.0 + 2.0))
                .w(px(width - DOT))
                .h(px(2.0))
                .rounded_full()
                .bg(theme.border),
        )
        .child(
            div()
                .absolute()
                .left(px(DOT / 2.0 + 3.0))
                .top(px(DOT / 2.0 + 2.0))
                .w(px(reach))
                .h(px(2.0))
                .rounded_full()
                .bg(theme.accent),
        )
        .children(stops);
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .px(px(6.0))
        .when(with_track, |el| {
            el.child(div().text_color(theme.text_subtle).child("Effort"))
                .child(track)
        })
        .child(
            ghost("harness-thinking-chip", theme)
                .px(px(6.0))
                .on_click(cx.listener(|this, _, _, cx| this.open_harness_thinking_picker(cx)))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if current == 0 {
                            theme.text_muted
                        } else {
                            theme.text
                        })
                        .child(level.to_owned()),
                ),
        )
        .into_any_element()
}

fn render_composer_text(
    composer: &HarnessComposer,
    model_short: &str,
    caret_color: gpui::Hsla,
    theme: Theme,
    is_busy: bool,
    has_modal: bool,
) -> AnyElement {
    if composer.text.is_empty() {
        let placeholder = if has_modal {
            "Type to filter…".to_owned()
        } else if is_busy {
            "Steer this turn, or Tab to queue next…".to_owned()
        } else if model_short.is_empty() {
            "Ask anything…".to_owned()
        } else {
            format!("Message {model_short}…")
        };
        let mut combined = String::with_capacity(4 + placeholder.len());
        combined.push('▎');
        let caret_end = combined.len();
        combined.push_str(&placeholder);
        let styled = StyledText::new(combined).with_highlights([
            (
                0..caret_end,
                HighlightStyle {
                    color: Some(caret_color),
                    ..HighlightStyle::default()
                },
            ),
            (
                caret_end..(caret_end + placeholder.len()),
                HighlightStyle {
                    color: Some(theme.text_subtle),
                    ..HighlightStyle::default()
                },
            ),
        ]);
        return div().child(styled).into_any_element();
    }

    let display_chars: Vec<char> = if composer.secret {
        composer
            .text
            .chars()
            .map(|c| if c == '\n' { '\n' } else { '•' })
            .collect()
    } else {
        composer.text.chars().collect()
    };
    let cursor_idx = composer.cursor.min(display_chars.len());

    let mut lines: Vec<(String, Option<usize>)> = Vec::new();
    let mut current = String::new();
    let mut cursor_col_in_line: Option<usize> = None;
    for (idx, &ch) in display_chars.iter().enumerate() {
        if idx == cursor_idx {
            cursor_col_in_line = Some(current.len());
        }
        if ch == '\n' {
            lines.push((std::mem::take(&mut current), cursor_col_in_line.take()));
        } else {
            current.push(ch);
        }
    }
    if cursor_idx == display_chars.len() {
        cursor_col_in_line = Some(current.len());
    }
    lines.push((current, cursor_col_in_line));

    let children = lines.into_iter().map(|(line, caret_byte)| {
        if let Some(byte_pos) = caret_byte {
            let mut combined = String::with_capacity(line.len() + 4);
            combined.push_str(&line[..byte_pos]);
            let start = combined.len();
            combined.push('▎');
            let end = combined.len();
            combined.push_str(&line[byte_pos..]);
            let styled = StyledText::new(combined).with_highlights([(
                start..end,
                HighlightStyle {
                    color: Some(caret_color),
                    ..HighlightStyle::default()
                },
            )]);
            div().text_color(theme.text).child(styled)
        } else if line.is_empty() {
            div().text_color(theme.text).child(" ")
        } else {
            div().text_color(theme.text).child(line)
        }
    });

    div()
        .flex()
        .flex_col()
        .children(children)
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
        "no match".to_owned()
    } else {
        format!("{} / {}", picker.current, picker.total)
    };

    let header = div()
        .flex()
        .items_center()
        .gap(px(10.0))
        .px(px(12.0))
        .h(px(40.0))
        .border_b_1()
        .border_color(theme.border_subtle)
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(Theme::TEXT_SM)
                .text_color(theme.text)
                .child(picker.title.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(Theme::TEXT_SM)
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
                .text_size(Theme::TEXT_XS)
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
        let thumb_h = (list_h * shown as f32 / total as f32).max(18.0);
        let top = (list_h - thumb_h) * picker.above as f32 / (total - shown) as f32;
        div()
            .absolute()
            .right(px(3.0))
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
            .gap(px(5.0))
            .child(
                div()
                    .px(px(5.0))
                    .rounded(px(4.0))
                    .bg(theme.hover)
                    .text_color(theme.text_muted)
                    .child(k.to_owned()),
            )
            .child(div().text_color(theme.text_subtle).child(what.to_owned()))
    };
    let footer = div()
        .flex()
        .items_center()
        .gap(px(14.0))
        .px(px(12.0))
        .h(px(32.0))
        .border_t_1()
        .border_color(theme.border_subtle)
        .text_size(Theme::TEXT_XS)
        .child(key("↑↓", "move"))
        .child(match kind {
            Kind::Commands => key("tab", "complete"),
            _ => key("⏎", "select"),
        })
        .when(kind == Kind::Commands, |el| el.child(key("⏎", "run")))
        .child(key("esc", "close"));

    let panel = div()
        .id("harness-picker")
        .w(px((width - 48.0).clamp(
            240.0,
            if kind == Kind::Commands { 520.0 } else { 560.0 },
        )))
        .max_w_full()
        .rounded(px(10.0))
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

    let lead: AnyElement = match kind {
        // A level's place on the scale, as six small bars.
        Kind::Thinking => {
            let level = think_level(&item.label);
            div()
                .flex()
                .items_end()
                .gap(px(2.0))
                .w(px(34.0))
                .h(px(12.0))
                .children((1..THINK_LEVELS.len()).map(|n| {
                    div()
                        .w(px(3.0))
                        .h(px(2.0 + n as f32 * 1.7))
                        .rounded(px(1.0))
                        .bg(if n <= level {
                            if selected {
                                theme.accent
                            } else {
                                theme.text_muted
                            }
                        } else {
                            theme.border
                        })
                }))
                .into_any_element()
        }
        _ => div().into_any_element(),
    };

    div()
        .id(("harness-picker-row", idx))
        .relative()
        .flex()
        .items_center()
        .gap(px(10.0))
        .h(px(ROW_H))
        .pl(px(10.0))
        .pr(px(16.0))
        .rounded(px(6.0))
        .cursor_pointer()
        .when(selected, |el| el.bg(theme.selection))
        .when(!selected, |el| el.hover(|h| h.bg(theme.hover)))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, _, cx| this.select_harness_picker_row(idx, cx)))
        .when(kind == Kind::Thinking, |el| el.child(lead))
        .child(
            div()
                .when(kind == Kind::Commands, |el| el.w(px(92.0)).flex_none())
                .when(kind == Kind::Thinking, |el| el.w(px(72.0)).flex_none())
                .min_w_0()
                .truncate()
                .text_size(Theme::TEXT_SM)
                .font_weight(if selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(match kind {
                    Kind::Commands => theme.accent,
                    _ => theme.text,
                })
                .child(name.to_owned()),
        )
        .when(!provider.is_empty(), |el| {
            el.child(
                div()
                    .text_size(Theme::TEXT_XS)
                    .text_color(theme.text_subtle)
                    .child(provider.to_owned()),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(Theme::TEXT_XS)
                .text_color(theme.text_subtle)
                .child(about.join(" · ")),
        )
        .children(meta.into_iter().map(|m| {
            div()
                .text_size(Theme::TEXT_XS)
                .text_color(theme.text_subtle)
                .child(m)
        }))
        .when(current, |el| {
            el.child(
                div()
                    .text_size(Theme::TEXT_XS)
                    .text_color(theme.accent)
                    .child("● current"),
            )
        })
        .into_any_element()
}

fn think_level(level: &str) -> usize {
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
