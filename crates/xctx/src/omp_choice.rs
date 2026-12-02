//! What happens when `omp` is typed at a shell's prompt: the first time, a dialog asks whether to keep omp's own
//! terminal UI there or move the session to xctx's native view; the answer is kept in the window preferences and
//! applied every time after, until "Ask again" in ⌘K forgets it.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, ClickEvent, Context, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, StatefulInteractiveElement,
    Styled, WeakEntity, Window, div, px, relative,
};
use serde::{Deserialize, Serialize};
use xctx_layout::PaneId;
use xctx_ui::{
    Badge, Button, ButtonVariant, Icon, IconName, IconSize, MotionSettings, Overlay, Theme, Tone,
    keycap, offset_px, opacity_for,
};

use xctx_ui::motion::{SPRING_SNAPPY, ease_out_back, spring_animation};

use crate::keymap::{TogglePalette, key_chord};
use crate::workspace::Workspace;

/// Where omp typed at a shell's prompt runs, once the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TypedOmp {
    /// Leave it in the shell, in omp's own terminal UI.
    Terminal,
    /// Move its session to the native view, in the shell pane's place.
    Native,
}

impl TypedOmp {
    /// The other option.
    fn other(self) -> Self {
        match self {
            Self::Terminal => Self::Native,
            Self::Native => Self::Terminal,
        }
    }
}

/// The open dialog: the shell pane omp started in, where the dialog takes the keys, and the highlighted option.
pub(crate) struct OmpChoice {
    pane: PaneId,
    focus: FocusHandle,
    /// The card Enter or Continue confirms.
    selected: TypedOmp,
    /// Bumped on every selection change, so the selected card's highlight animation re-runs.
    generation: u64,
}

/// What a key pressed in the dialog does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyAction {
    /// Highlight this option.
    Select(TypedOmp),
    /// Answer with this option.
    Confirm(TypedOmp),
}

/// The action for unmodified `key` while `selected` is highlighted, or `None` when the dialog ignores the key.
/// Esc is not here: the overlay handles it.
fn key_action(key: &str, selected: TypedOmp) -> Option<KeyAction> {
    Some(match key {
        "left" => KeyAction::Select(TypedOmp::Native),
        "right" => KeyAction::Select(TypedOmp::Terminal),
        "up" | "down" | "tab" => KeyAction::Select(selected.other()),
        "enter" => KeyAction::Confirm(selected),
        "n" => KeyAction::Confirm(TypedOmp::Native),
        "t" => KeyAction::Confirm(TypedOmp::Terminal),
        _ => return None,
    })
}

/// How long a card's entrance runs, delay included; the spring's overshoot fits inside it.
const CARD_ENTER: Duration = Duration::from_millis(500);
/// How far the second card's entrance trails the first.
const CARD_STAGGER: Duration = Duration::from_millis(70);
/// How far a card rises as it fades in.
const CARD_OFFSET_PX: f32 = 22.0;

/// An easing over an animation of `total` that holds at 0 for `delay`, then runs [`ease_out_back`] (a small overshoot) over the rest.
/// GPUI animations have no start delay, so a stagger is a delay folded into the curve.
fn delayed_ease(delay: Duration, total: Duration) -> impl Fn(f32) -> f32 + 'static {
    let start = if total.is_zero() {
        1.0
    } else {
        (delay.as_secs_f32() / total.as_secs_f32()).clamp(0.0, 1.0)
    };
    move |t: f32| {
        if !t.is_finite() || t >= 1.0 {
            return 1.0;
        }
        if t <= start {
            return 0.0;
        }
        ease_out_back((t - start) / (1.0 - start))
    }
}

impl Workspace {
    /// omp just started in front of shell pane `pane`: do what the user chose, or ask.
    pub(crate) fn typed_omp_started(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.prefs.typed_omp {
            Some(TypedOmp::Native) => self.switch_omp_view(pane, window, cx),
            Some(TypedOmp::Terminal) => {}
            None if self.omp_choice.is_none() => {
                let focus = cx.focus_handle();
                focus.focus(window, cx);
                self.omp_choice = Some(OmpChoice {
                    pane,
                    focus,
                    selected: TypedOmp::Native,
                    generation: 0,
                });
                cx.notify();
            }
            None => {}
        }
    }

    /// Highlight `choice` in the open dialog.
    fn select_typed_omp(&mut self, choice: TypedOmp, cx: &mut Context<Self>) {
        let Some(open) = self.omp_choice.as_mut() else {
            return;
        };
        if open.selected != choice {
            open.selected = choice;
            open.generation = open.generation.wrapping_add(1);
            cx.notify();
        }
    }

    /// Answer the open dialog with its highlighted option.
    fn confirm_typed_omp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.omp_choice.as_ref().map(|open| open.selected);
        if selected.is_some() {
            self.choose_typed_omp(selected, window, cx);
        }
    }

    /// The user answered the dialog with `choice` (`None`: dismissed with Esc, which keeps the terminal UI this
    /// once and asks again next time).
    fn choose_typed_omp(
        &mut self,
        choice: Option<TypedOmp>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = self.omp_choice.take() else {
            return;
        };
        if let Some(choice) = choice {
            self.prefs.typed_omp = Some(choice);
            self.save_prefs(cx);
            self.info(
                match choice {
                    TypedOmp::Native => "omp typed in a shell will open in the native view",
                    TypedOmp::Terminal => "omp typed in a shell will stay in its terminal UI",
                },
                cx,
            );
        }
        if choice == Some(TypedOmp::Native) {
            self.switch_omp_view(open.pane, window, cx);
        } else {
            self.focus_pane(open.pane, window, cx);
        }
        cx.notify();
    }

    /// Forget the remembered choice, so the dialog asks the next time omp is typed in a shell.
    pub(crate) fn forget_typed_omp(&mut self, cx: &mut Context<Self>) {
        self.prefs.typed_omp = None;
        self.save_prefs(cx);
        self.info("xctx will ask where omp typed in a shell opens", cx);
    }

    /// The dialog, while it is open.
    pub(crate) fn render_omp_choice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.omp_choice.as_ref()?;
        let theme = Theme::of(cx);
        let reduced = MotionSettings::is_reduced(cx);
        let entity = cx.entity().downgrade();

        let keys = entity.clone();
        let header = div()
            .flex()
            .flex_col()
            .gap(Theme::SPACE_0_5)
            .px(Theme::SPACE_4)
            .pt(Theme::SPACE_4)
            .child(
                div()
                    .text_size(Theme::TEXT_LG)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child("omp is running in this shell"),
            )
            .child(
                div()
                    .text_size(Theme::TEXT_MD)
                    .text_color(theme.text_muted)
                    .child("Where should it live?"),
            );

        let cards = div()
            .flex()
            .gap(Theme::SPACE_3)
            .p(Theme::SPACE_4)
            .child(option_card(
                TypedOmp::Native,
                open,
                &theme,
                reduced,
                entity.clone(),
            ))
            .child(option_card(
                TypedOmp::Terminal,
                open,
                &theme,
                reduced,
                entity.clone(),
            ));

        let (not_now, continue_) = (entity.clone(), entity.clone());
        let footer = div()
            .flex()
            .items_center()
            .gap(Theme::SPACE_2)
            .px(Theme::SPACE_4)
            .py(Theme::SPACE_3)
            .border_t_1()
            .border_color(theme.border_subtle)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .text_size(Theme::TEXT_XS)
                    .text_color(theme.text_subtle)
                    .child("xctx remembers this for next time.")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(Theme::SPACE_1)
                            .child("Change it with")
                            .children(
                                key_chord(&TogglePalette, cx).map(|keys| keycap(keys, &theme)),
                            )
                            .child("→ Ask again."),
                    ),
            )
            .child(
                Button::new("omp-choice-not-now", "Not now")
                    .variant(ButtonVariant::Ghost)
                    .on_click(move |_, window, cx| {
                        let _ =
                            not_now.update(cx, |this, cx| this.choose_typed_omp(None, window, cx));
                    }),
            )
            .child(
                Button::new("omp-choice-continue", "Continue")
                    .variant(ButtonVariant::Primary)
                    .on_click(move |_, window, cx| {
                        let _ = continue_.update(cx, |this, cx| this.confirm_typed_omp(window, cx));
                    }),
            );

        let selected = open.selected;
        let content = div()
            .track_focus(&open.focus)
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let modifiers = &event.keystroke.modifiers;
                if modifiers.platform || modifiers.control || modifiers.alt || modifiers.function {
                    return;
                }
                let Some(action) = key_action(event.keystroke.key.as_str(), selected) else {
                    return;
                };
                cx.stop_propagation();
                let _ = keys.update(cx, |this, cx| match action {
                    KeyAction::Select(choice) => this.select_typed_omp(choice, cx),
                    KeyAction::Confirm(choice) => this.choose_typed_omp(Some(choice), window, cx),
                });
            })
            .flex()
            .flex_col()
            .child(header)
            .child(cards)
            .child(footer);

        let dismiss = entity;
        Some(
            Overlay::new("omp-choice", content)
                .focus_handle(open.focus.clone())
                .width(px(560.0))
                .max_width(px(560.0))
                .on_close(move |window, cx| {
                    let _ = dismiss.update(cx, |this, cx| this.choose_typed_omp(None, window, cx));
                })
                .into_any_element(),
        )
    }

    /// Whether the dialog is open (browser pages hide under it).
    pub(crate) fn omp_choice_open(&self) -> bool {
        self.omp_choice.is_some()
    }
}

/// One of the two option cards: icon, title, a line of description and a small preview. Click selects it,
/// double-click answers with it.
fn option_card(
    kind: TypedOmp,
    open: &OmpChoice,
    theme: &Theme,
    reduced: bool,
    entity: WeakEntity<Workspace>,
) -> AnyElement {
    let selected = open.selected == kind;
    let (id, icon, title, detail, hint, delay) = match kind {
        TypedOmp::Native => (
            "omp-choice-native",
            IconName::Writer,
            "Native view",
            "Replaces this pane with xctx's chat view.",
            "N",
            Duration::ZERO,
        ),
        TypedOmp::Terminal => (
            "omp-choice-terminal",
            IconName::Terminal,
            "Terminal UI",
            "Keeps omp's own interface in this shell.",
            "T",
            CARD_STAGGER,
        ),
    };

    // The card's outline and tint live on a layer behind its content. The selected layer fades in, keyed by
    // the selection generation so it re-runs every time the highlight moves.
    let radius = Theme::RADIUS_LG;
    let frame = div().absolute().inset_0().rounded(radius).border_1();
    let frame: AnyElement = if selected {
        let glow_color = theme.accent.alpha(0.3);
        let layer = frame
            .border_color(theme.accent)
            .bg(theme.accent.alpha(0.08));
        if reduced {
            layer.into_any_element()
        } else {
            layer
                .with_animation(
                    ("omp-choice-selected", open.generation),
                    spring_animation(SPRING_SNAPPY),
                    move |el, delta| {
                        let glow = delta.max(0.0);
                        el.opacity(opacity_for(delta.min(1.0)))
                            .shadow(vec![Theme::glow(glow_color, 1.4 * glow)])
                    },
                )
                .into_any_element()
        }
    } else {
        frame.border_color(theme.border).into_any_element()
    };

    let (tile_bg, icon_color) = if selected {
        (theme.accent.alpha(0.14), theme.accent)
    } else {
        (theme.raised, theme.text_muted)
    };
    let head = div()
        .flex()
        .items_center()
        .gap(Theme::SPACE_2)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(28.0))
                .rounded(Theme::RADIUS_MD)
                .bg(tile_bg)
                .child(Icon::new(icon).size(IconSize::Md).color(icon_color)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(Theme::SPACE_2)
                .child(
                    div()
                        .text_size(Theme::TEXT_MD)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text)
                        .whitespace_nowrap()
                        .child(title),
                )
                .children(
                    (kind == TypedOmp::Native)
                        .then(|| Badge::new("Recommended").tone(Tone::Accent)),
                ),
        )
        .child(keycap(hint, theme));

    let preview = match kind {
        TypedOmp::Native => native_preview(theme, selected),
        TypedOmp::Terminal => terminal_preview(theme, selected),
    };

    let hover = theme.hover;
    let card = div()
        .id(id)
        .relative()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(Theme::SPACE_2)
        .p(Theme::SPACE_3)
        .rounded(radius)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(move |event: &ClickEvent, window, cx| {
            cx.stop_propagation();
            let _ = entity.update(cx, |this, cx| {
                this.select_typed_omp(kind, cx);
                if event.click_count() >= 2 {
                    this.confirm_typed_omp(window, cx);
                }
            });
        })
        .child(frame)
        .child(head)
        .child(
            div()
                .text_size(Theme::TEXT_SM)
                .text_color(theme.text_muted)
                .child(detail),
        )
        .child(preview);

    if reduced {
        return card.into_any_element();
    }
    card.with_animation(
        ("omp-choice-enter", kind as u64),
        Animation::new(CARD_ENTER).with_easing(delayed_ease(delay, CARD_ENTER)),
        |el, delta| {
            el.opacity(opacity_for(delta))
                .top(offset_px(CARD_OFFSET_PX, delta))
        },
    )
    .into_any_element()
}

/// The box both previews draw in.
fn preview_frame(theme: &Theme) -> gpui::Div {
    div()
        .h(px(78.0))
        .p(Theme::SPACE_2)
        .rounded(Theme::RADIUS_MD)
        .border_1()
        .border_color(theme.border_subtle)
        .bg(theme.glass(theme.surface, 0.6))
        .overflow_hidden()
}

/// A tiny chat: two incoming bars, one outgoing, and an input bar.
fn native_preview(theme: &Theme, selected: bool) -> AnyElement {
    let accent = theme.accent.alpha(if selected { 0.45 } else { 0.25 });
    let bar = |width: f32, color| {
        div()
            .h(px(7.0))
            .w(relative(width))
            .rounded(Theme::RADIUS_FULL)
            .bg(color)
    };
    preview_frame(theme)
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(bar(0.62, theme.border))
        .child(div().flex().justify_end().child(bar(0.44, accent)))
        .child(bar(0.36, theme.border))
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .h(px(14.0))
                .px(px(3.0))
                .rounded(Theme::RADIUS_FULL)
                .border_1()
                .border_color(theme.border)
                .bg(theme.raised)
                .child(div().size(px(6.0)).rounded(Theme::RADIUS_FULL).bg(accent)),
        )
        .into_any_element()
}

/// A tiny shell: the command, a line of omp output, and a prompt with a block cursor.
fn terminal_preview(theme: &Theme, selected: bool) -> AnyElement {
    let prompt = if selected {
        theme.accent
    } else {
        theme.text_subtle
    };
    let line = || {
        div()
            .flex()
            .items_center()
            .gap(px(5.0))
            .h(px(16.0))
            .whitespace_nowrap()
    };
    preview_frame(theme)
        .flex()
        .flex_col()
        .font_family("Menlo")
        .text_size(px(10.0))
        .text_color(theme.text_muted)
        .child(
            line()
                .child(div().text_color(prompt).child("$"))
                .child("omp"),
        )
        .child(
            line()
                .text_color(theme.text_subtle)
                .child("omp ready · ctrl-c to exit"),
        )
        .child(
            line()
                .child(div().text_color(prompt).child("›"))
                .child(div().w(px(6.0)).h(px(11.0)).bg(theme.text_muted)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_and_tab_move_the_selection() {
        use KeyAction::*;
        use TypedOmp::*;
        assert_eq!(key_action("left", Terminal), Some(Select(Native)));
        assert_eq!(key_action("left", Native), Some(Select(Native)));
        assert_eq!(key_action("right", Native), Some(Select(Terminal)));
        assert_eq!(key_action("tab", Native), Some(Select(Terminal)));
        assert_eq!(key_action("tab", Terminal), Some(Select(Native)));
        assert_eq!(key_action("up", Native), Some(Select(Terminal)));
        assert_eq!(key_action("down", Terminal), Some(Select(Native)));
    }

    #[test]
    fn enter_confirms_the_selection_and_letters_pick_directly() {
        use KeyAction::*;
        use TypedOmp::*;
        assert_eq!(key_action("enter", Native), Some(Confirm(Native)));
        assert_eq!(key_action("enter", Terminal), Some(Confirm(Terminal)));
        assert_eq!(key_action("n", Terminal), Some(Confirm(Native)));
        assert_eq!(key_action("t", Native), Some(Confirm(Terminal)));
        assert_eq!(key_action("escape", Native), None);
        assert_eq!(key_action("x", Native), None);
    }

    #[test]
    fn delayed_ease_holds_then_settles() {
        let ease = delayed_ease(CARD_STAGGER, CARD_ENTER);
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(0.1), 0.0);
        assert_eq!(ease(1.0), 1.0);
        for step in 0..=20 {
            let value = ease(step as f32 / 20.0);
            assert!((0.0..=1.11).contains(&value));
        }
        let no_delay = delayed_ease(Duration::ZERO, CARD_ENTER);
        assert!((no_delay(0.5) - ease_out_back(0.5)).abs() < 1e-6);
        assert_eq!(delayed_ease(CARD_ENTER, Duration::ZERO)(1.0), 1.0);
    }

    #[test]
    fn card_motion_fits_the_budget() {
        assert!(CARD_ENTER <= xctx_ui::MAX_DURATION);
        assert!(CARD_STAGGER < CARD_ENTER);
    }

    #[test]
    fn typed_omp_keeps_its_saved_form() {
        assert_eq!(
            serde_json::to_string(&TypedOmp::Native).ok().as_deref(),
            Some("\"native\"")
        );
        assert_eq!(
            serde_json::to_string(&TypedOmp::Terminal).ok().as_deref(),
            Some("\"terminal\"")
        );
    }
}
