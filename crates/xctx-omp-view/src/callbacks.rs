//! Callback types shared by the pane's drawers, tool cards and transcript.

use std::rc::Rc;

use gpui::App;

/// Callback invoked when the user clicks a copy control: `(copy_key, clipboard_text, cx)`.
pub type CopyCallback = Rc<dyn Fn(String, String, &mut App)>;

/// A callback with no arguments, such as a drawer's Close button.
pub(crate) type VoidCallback = Rc<dyn Fn(&mut App)>;
