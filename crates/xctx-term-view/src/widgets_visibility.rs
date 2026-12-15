//! Whether the harness's widget cards (todo, note, progress) are drawn over the terminals: one switch for the
//! whole app, kept as a GPUI global so the title bar can flip it without reaching into each view.

use gpui::{App, Global};

/// Set while the user has hidden the harness widget cards.
#[derive(Debug, Clone, Copy, Default)]
struct WidgetsHidden(bool);

impl Global for WidgetsHidden {}

/// Whether the harness widget cards are hidden.
pub fn widgets_hidden(cx: &App) -> bool {
    cx.try_global::<WidgetsHidden>()
        .is_some_and(|hidden| hidden.0)
}

/// Hide or show the harness widget cards. Terminal views are cached by their parents, so notify each one that
/// shows widgets for the change to be drawn.
pub fn set_widgets_hidden(hidden: bool, cx: &mut App) {
    cx.set_global(WidgetsHidden(hidden));
}
