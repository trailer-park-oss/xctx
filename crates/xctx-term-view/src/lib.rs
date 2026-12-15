//! A GPUI view of an `xctx-term` terminal session: draws the grid, feeds it keys, mouse,
//! paste, focus and resize, and reports title, bell, exit and focus to its parent.
//!
//! Create one with [`TerminalView::spawn`] and subscribe to [`TerminalViewEvent`]s. Look and
//! feel come from [`TerminalFont`] and [`TerminalTheme`].

mod composer_input;
mod context_menu;
mod grid;
mod harness_ui;
mod keys;
mod link_preview;
mod popup;
mod theme;
mod view;
mod widgets_ui;
mod widgets_visibility;

pub use keys::key_event_for_keystroke;
pub use link_preview::PreviewTarget;
pub use theme::{CellColors, TerminalFont, TerminalTheme};
pub use view::{TerminalView, TerminalViewEvent, bind_keys, shell_quote_paths};
pub use widgets_visibility::{set_widgets_hidden, widgets_hidden};
