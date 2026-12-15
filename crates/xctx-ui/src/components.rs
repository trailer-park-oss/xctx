//! Buttons, pills, badges and keycaps with the theme's colours and hover states, shared by the bars and by the
//! app's Home, draft and ship/discard views.

use std::rc::Rc;

use gpui::{
    App, ClickEvent, ElementId, FontWeight, Hsla, Pixels, SharedString, Window, div, prelude::*,
    px, transparent_black,
};

use crate::icon::{Icon, IconName, IconSize};
use crate::theme::{Theme, Tone};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// How prominent a [`Button`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ButtonVariant {
    /// The main action of a view, filled with the accent.
    Primary,
    /// An ordinary action on a raised surface with an outline.
    #[default]
    Secondary,
    /// A quiet action with no fill until hovered, for toolbars and pane headers.
    Ghost,
    /// A destructive action, tinted with the danger colour.
    Danger,
}

/// The colours of a button in one state, from [`ButtonVariant::colors`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ButtonColors {
    /// Resting fill.
    pub bg: Hsla,
    /// Fill under the mouse.
    pub bg_hover: Hsla,
    /// Label colour.
    pub fg: Hsla,
    /// Outline.
    pub border: Hsla,
}

impl ButtonVariant {
    /// The colours of this variant in `theme`. A `selected` button (a toggled pill, the current tab) shows the
    /// accent whatever its variant.
    pub(crate) fn colors(self, theme: &Theme, selected: bool) -> ButtonColors {
        if selected {
            return ButtonColors {
                bg: theme.selection,
                bg_hover: theme.accent.alpha(0.32),
                fg: theme.text,
                border: theme.accent_edge(),
            };
        }
        match self {
            Self::Primary => ButtonColors {
                bg: theme.accent,
                bg_hover: theme.accent_hover,
                fg: theme.on_accent,
                border: theme.accent,
            },
            Self::Secondary => ButtonColors {
                bg: theme.raised,
                bg_hover: theme.border_subtle,
                fg: theme.text,
                border: theme.border,
            },
            Self::Ghost => ButtonColors {
                bg: transparent_black(),
                bg_hover: theme.hover,
                fg: theme.text_muted,
                border: transparent_black(),
            },
            Self::Danger => {
                let tone = theme.tone(Tone::Danger);
                ButtonColors {
                    bg: tone.bg,
                    bg_hover: theme.danger.alpha(0.24),
                    fg: tone.fg,
                    border: tone.border,
                }
            }
        }
    }
}

/// How big a [`Button`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ButtonSize {
    /// A small square-ish button for glyphs in pane headers (18px high).
    Compact,
    /// The bar and dialog button (24px high).
    #[default]
    Regular,
    /// A title bar or toolbar button, such as the new tab button (28px high, the height of a tab).
    Toolbar,
}

impl ButtonSize {
    /// The button's height.
    pub fn height(self) -> Pixels {
        match self {
            Self::Compact => px(18.0),
            Self::Regular => px(24.0),
            Self::Toolbar => px(28.0),
        }
    }

    /// The horizontal padding on each side of the label.
    pub fn padding_x(self) -> Pixels {
        match self {
            Self::Compact => px(4.0),
            Self::Regular => Theme::SPACE_2,
            Self::Toolbar => Theme::SPACE_2 + px(2.0),
        }
    }

    /// The label's font size.
    pub fn text_size(self) -> Pixels {
        match self {
            Self::Compact => Theme::TEXT_XS,
            Self::Regular => Theme::TEXT_SM,
            Self::Toolbar => Theme::TEXT_MD,
        }
    }
}

/// A clickable text button. Its `id` must be unique among its siblings' ids, as GPUI tracks clicks by id.
#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: SharedString,
    icon: Option<IconName>,
    tooltip: Option<SharedString>,
    tooltip_keys: Option<SharedString>,
    variant: ButtonVariant,
    size: ButtonSize,
    selected: bool,
    disabled: bool,
    rounded_full: bool,
    selector: Option<String>,
    on_click: Option<ClickHandler>,
}

impl Button {
    /// A [`ButtonVariant::Secondary`], [`ButtonSize::Regular`] button showing `label`.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            tooltip: None,
            tooltip_keys: None,
            variant: ButtonVariant::default(),
            size: ButtonSize::default(),
            selected: false,
            disabled: false,
            rounded_full: false,
            selector: None,
            on_click: None,
        }
    }

    /// Name the button for GPUI's test `debug_bounds`, so a test can find and click it. Recorded only in test
    /// builds.
    pub fn selector(mut self, selector: impl Into<String>) -> Self {
        self.selector = Some(selector.into());
        self
    }

    /// Set how prominent the button is.
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Set the button's size.
    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// Show the button as toggled on.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Dim the button and ignore clicks.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Round the ends fully, as a pill.
    pub fn rounded_full(mut self) -> Self {
        self.rounded_full = true;
        self
    }

    /// Call `handler` when the button is clicked (not while disabled).
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    /// Draw `icon` before the label; with an empty label the button is a square icon button.
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Show `text` in a tooltip while the mouse rests on the button, such as what an icon button does and its
    /// key chord.
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    /// Show `label` in a tooltip with `keys` (the key chord that does the same, such as `⌘T`) after it in the
    /// quieter key colour, the way macOS menus show shortcuts. No keys shows just the label.
    pub fn tooltip_with_keys(
        mut self,
        label: impl Into<SharedString>,
        keys: Option<impl Into<SharedString>>,
    ) -> Self {
        self.tooltip = Some(label.into());
        self.tooltip_keys = keys.map(Into::into);
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = Theme::of(cx);
        let colors = self.variant.colors(&theme, self.selected);
        let radius = if self.rounded_full {
            Theme::RADIUS_FULL
        } else {
            Theme::RADIUS_SM
        };
        let weight = match self.variant {
            ButtonVariant::Primary => FontWeight::SEMIBOLD,
            _ if self.selected => FontWeight::SEMIBOLD,
            _ => FontWeight::MEDIUM,
        };
        let icon_size = match self.size {
            ButtonSize::Compact => IconSize::Xs,
            ButtonSize::Regular | ButtonSize::Toolbar => IconSize::Sm,
        };
        let radius = if self.size == ButtonSize::Toolbar && !self.rounded_full {
            Theme::RADIUS_MD
        } else {
            radius
        };
        let icon_only = self.icon.is_some() && self.label.is_empty();
        // The drawn button; a hit target around it (below) takes the pointer.
        let mut face = div()
            .id("face")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(Theme::SPACE_1 + px(2.0))
            .h(self.size.height())
            .min_w(self.size.height())
            .when(!icon_only, |face| face.px(self.size.padding_x()))
            .rounded(radius)
            .border_1()
            .border_color(colors.border)
            .bg(colors.bg)
            .text_color(colors.fg)
            .text_size(self.size.text_size())
            .font_weight(weight)
            .whitespace_nowrap()
            .children(
                self.icon
                    .map(|icon| Icon::new(icon).size(icon_size).color(colors.fg)),
            )
            .when(!self.label.is_empty(), |face| face.child(self.label));
        // A button smaller than 24pt still takes a 24pt target: the target overhangs it by
        // negative margins, so the layout is exactly the drawn button's.
        let overhang = ((MIN_HIT_TARGET - self.size.height()) / 2.0).max(px(0.0));
        let mut button = div()
            .id(self.id)
            .group(BUTTON_GROUP)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .p(overhang)
            .m(-overhang);
        if let Some(text) = self.tooltip {
            let keys = self.tooltip_keys;
            button =
                button.tooltip(move |_, cx| Tooltip::with_keys(text.clone(), keys.clone(), cx));
        }
        if let Some(selector) = self.selector {
            button = button.debug_selector(|| selector);
        }
        if self.disabled {
            face = face.opacity(0.45);
        } else {
            let hover_bg = colors.bg_hover;
            let glow = colors.border;
            // The arrow, as on every macOS control: the pointing hand is for links.
            button = button.cursor_default();
            face = face
                .group_hover(BUTTON_GROUP, move |style| {
                    // Hover lifts the fill and adds a faint glow in the variant's border colour.
                    style
                        .bg(hover_bg)
                        .shadow(vec![Theme::glow(glow.opacity(0.35), 0.8)])
                })
                // Pressed reads darker than hovered, as a macOS button does under the mouse.
                .group_active(BUTTON_GROUP, move |style| {
                    style.bg(hover_bg.opacity(1.6)).shadow(Vec::new())
                });
            if let Some(handler) = self.on_click {
                button = button.on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    handler(event, window, cx);
                });
            }
        }
        button.child(face)
    }
}

/// The smallest target a button takes the pointer over, the macOS minimum for a control.
pub const MIN_HIT_TARGET: Pixels = px(24.0);

/// The group a [`Button`]'s hit target names, so its face lights while the target is hovered.
const BUTTON_GROUP: &str = "xctx-button";

/// The small label shown over a control while the mouse rests on it ([`Button::tooltip`]).
pub struct Tooltip {
    text: SharedString,
    keys: Option<SharedString>,
}

impl Tooltip {
    /// A tooltip view showing `text`, for GPUI's `.tooltip(..)` on any interactive element. GPUI shows it after
    /// the pointer rests for half a second.
    pub fn view(text: impl Into<SharedString>, cx: &mut App) -> gpui::AnyView {
        Self::with_keys(text, None::<SharedString>, cx)
    }

    /// A tooltip showing `text` and, after it in the quieter key colour, `keys` (such as `⌘T`).
    pub fn with_keys(
        text: impl Into<SharedString>,
        keys: Option<impl Into<SharedString>>,
        cx: &mut App,
    ) -> gpui::AnyView {
        let (text, keys) = (text.into(), keys.map(Into::into));
        cx.new(|_| Self { text, keys }).into()
    }
}

impl gpui::Render for Tooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        div()
            .px(Theme::SPACE_2)
            .py(Theme::SPACE_1)
            .rounded(Theme::RADIUS_MD)
            .border_1()
            .border_color(theme.border_strong)
            .bg(theme.overlay)
            .shadow_md()
            .flex()
            .items_center()
            .gap(Theme::SPACE_2)
            .text_size(Theme::TEXT_SM)
            .text_color(theme.text)
            .whitespace_nowrap()
            .child(self.text.clone())
            .children(
                self.keys
                    .clone()
                    .map(|keys| div().text_color(theme.text_subtle).child(keys)),
            )
    }
}

/// How big a [`Keycap`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KeycapSize {
    /// 16px square at least: chords in the status line, the title bar and the Roster.
    #[default]
    Compact,
    /// 18px square at least: the per-key caps beside the command palette's results.
    Regular,
}

impl KeycapSize {
    /// The keycap's height, which is also its smallest width.
    pub fn height(self) -> Pixels {
        match self {
            Self::Compact => px(16.0),
            Self::Regular => px(18.0),
        }
    }
}

/// A key or key chord such as `⌘K` drawn as a small keycap: [`Theme::TEXT_XS`] in `meta`, on `raised` with a
/// `border` outline. It never wraps or shrinks.
#[derive(IntoElement)]
pub struct Keycap {
    label: SharedString,
    size: KeycapSize,
}

impl Keycap {
    /// A [`KeycapSize::Compact`] keycap showing `label`.
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            size: KeycapSize::default(),
        }
    }

    /// Set the keycap's size.
    pub fn size(mut self, size: KeycapSize) -> Self {
        self.size = size;
        self
    }

    /// The keycap as a plain `Div` in `theme`'s colours, for a caller that holds a theme rather than reading the
    /// global one, or that styles it further.
    pub fn into_div(self, theme: &Theme) -> gpui::Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(self.size.height())
            .min_w(self.size.height())
            .px(Theme::SPACE_1)
            .rounded(Theme::RADIUS_SM)
            .bg(theme.raised)
            .border_1()
            .border_color(theme.border)
            .text_size(Theme::TEXT_XS)
            .text_color(theme.meta)
            .whitespace_nowrap()
            .child(self.label)
    }
}

impl RenderOnce for Keycap {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.into_div(&Theme::of(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VARIANTS: [ButtonVariant; 4] = [
        ButtonVariant::Primary,
        ButtonVariant::Secondary,
        ButtonVariant::Ghost,
        ButtonVariant::Danger,
    ];

    #[test]
    fn every_variant_changes_on_hover() {
        let theme = Theme::dark();
        for variant in VARIANTS {
            for selected in [false, true] {
                let colors = variant.colors(&theme, selected);
                assert_ne!(
                    colors.bg, colors.bg_hover,
                    "{variant:?} selected={selected}"
                );
            }
        }
    }

    #[test]
    fn selected_looks_the_same_for_every_variant() {
        let theme = Theme::dark();
        let selected = ButtonVariant::Ghost.colors(&theme, true);
        for variant in VARIANTS {
            assert_eq!(variant.colors(&theme, true), selected);
        }
        assert_eq!(selected.bg, theme.selection);
    }

    #[test]
    fn primary_is_filled_with_the_accent_and_danger_uses_danger() {
        let theme = Theme::dark();
        let primary = ButtonVariant::Primary.colors(&theme, false);
        assert_eq!(primary.bg, theme.accent);
        assert_eq!(primary.bg_hover, theme.accent_hover);
        assert_eq!(primary.fg, theme.on_accent);
        assert_eq!(ButtonVariant::Danger.colors(&theme, false).fg, theme.danger);
        assert_eq!(ButtonVariant::Ghost.colors(&theme, false).bg.a, 0.0);
    }

    #[test]
    fn keycap_sizes_grow() {
        assert!(KeycapSize::Compact.height() < KeycapSize::Regular.height());
        assert_eq!(KeycapSize::default(), KeycapSize::Compact);
    }

    #[test]
    fn sizes_grow() {
        let sizes = [
            ButtonSize::Compact,
            ButtonSize::Regular,
            ButtonSize::Toolbar,
        ];
        for pair in sizes.windows(2) {
            assert!(pair[0].height() < pair[1].height());
            assert!(pair[0].padding_x() < pair[1].padding_x());
            assert!(pair[0].text_size() < pair[1].text_size());
        }
    }
}
