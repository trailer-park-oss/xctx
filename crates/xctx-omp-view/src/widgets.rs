//! Small pieces the pane repeats: the one-click Copy button, the open-file button, the hover-revealed action
//! cluster, card chrome colours, and counted nouns.

use gpui::{Div, ElementId, Hsla, SharedString, div, prelude::*, px};
use xctx_ui::{Button, ButtonSize, ButtonVariant, IconName, Theme, Tone};

use crate::callbacks::CopyCallback;
use crate::tool_card::OpenFileHandler;

/// `1 line`, `3 lines`: `count` and `noun`, with an `s` unless the count is one.
pub fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// A Copy button: a copy icon that turns into a check and its "copied" label while `key` is the copy key showing
/// feedback. What it copies is worked out only when it is clicked.
pub(crate) struct CopyButton {
    id: ElementId,
    key: String,
    idle: &'static str,
    done: &'static str,
    tooltip: Option<&'static str>,
    selector: Option<String>,
    variant: ButtonVariant,
    disabled: bool,
}

impl CopyButton {
    /// A ghost icon button with element id `id` that copies under feedback key `key`.
    pub fn new(id: impl Into<ElementId>, key: impl Into<String>) -> Self {
        CopyButton {
            id: id.into(),
            key: key.into(),
            idle: "",
            done: "Copied",
            tooltip: None,
            selector: None,
            variant: ButtonVariant::Ghost,
            disabled: false,
        }
    }

    /// Its label at rest and while showing it copied.
    pub fn labels(mut self, idle: &'static str, done: &'static str) -> Self {
        self.idle = idle;
        self.done = done;
        self
    }

    /// Its tooltip.
    pub fn tooltip(mut self, tooltip: &'static str) -> Self {
        self.tooltip = Some(tooltip);
        self
    }

    /// Its test selector.
    pub fn selector(mut self, selector: impl Into<String>) -> Self {
        self.selector = Some(selector.into());
        self
    }

    /// Its button variant (ghost by default).
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Whether it is disabled.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// The button. `copied` is the key showing feedback now; a click runs `payload` and, when it has text, hands
    /// it to `on_copy` with this button's key.
    pub fn build(
        self,
        copied: Option<&str>,
        on_copy: CopyCallback,
        payload: impl Fn() -> Option<String> + 'static,
    ) -> Button {
        let is_copied = copied == Some(self.key.as_str());
        let key = self.key;
        let mut button = Button::new(self.id, if is_copied { self.done } else { self.idle })
            .icon(if is_copied {
                IconName::Check
            } else {
                IconName::Copy
            })
            .variant(self.variant)
            .size(ButtonSize::Compact)
            .disabled(self.disabled)
            .on_click(move |_, _, cx| {
                if let Some(text) = payload() {
                    on_copy(key.clone(), text, cx);
                }
            });
        if let Some(tooltip) = self.tooltip {
            button = button.tooltip(tooltip);
        }
        if let Some(selector) = self.selector {
            button = button.selector(selector);
        }
        button
    }
}

/// The ghost "Open file in side panel" button for `path`, with element id `id` and test selector `selector`.
pub(crate) fn open_file_button(
    id: impl Into<ElementId>,
    selector: impl Into<String>,
    path: String,
    open: OpenFileHandler,
) -> Button {
    Button::new(id, "")
        .icon(IconName::ExternalLink)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::Compact)
        .tooltip("Open file in side panel")
        .selector(selector)
        .on_click(move |_, window, cx| open(&path, window, cx))
}

/// A row of small action buttons that stays hidden until the pointer is over `group`, unless `shown`.
pub(crate) fn hover_actions(group: impl Into<SharedString>, shown: bool) -> Div {
    let group = group.into();
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.0))
        .when(!shown, |row| {
            row.opacity(0.0).group_hover(group, |s| s.opacity(1.0))
        })
}

/// The background and border of a tool or file-changes card: tinted in the danger colour when it failed, lifted
/// while open, quiet at rest.
pub(crate) fn card_colors(failed: bool, open: bool, theme: &Theme) -> (Hsla, Hsla) {
    let translucent = theme.is_translucent();
    if failed {
        (theme.danger.alpha(0.10), theme.tone(Tone::Danger).border)
    } else if open {
        (
            theme.raised.alpha(if translucent { 0.46 } else { 0.65 }),
            theme.border.alpha(if translucent { 0.72 } else { 1.0 }),
        )
    } else {
        (
            theme.raised.alpha(if translucent { 0.24 } else { 0.32 }),
            theme
                .border_subtle
                .alpha(if translucent { 0.48 } else { 0.70 }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::plural;

    #[test]
    fn one_is_singular_and_everything_else_plural() {
        assert_eq!(plural(1, "line"), "1 line");
        assert_eq!(plural(0, "line"), "0 lines");
        assert_eq!(plural(12, "edit"), "12 edits");
    }
}
