//! The window chrome of xctx, drawn with GPUI: the theme, embedded SVG icons, motion helpers, overlays, the
//! command palette, drag-and-drop payloads, the split view over an `xctx-layout` pane tree, the prompt input, the
//! status banner, and the buttons and keycaps they share.
//! Components read their colours from the [`Theme`] global when one is set (`cx.set_global(Theme::dark())`),
//! and fall back to [`Theme::dark`] otherwise. They hold no app state: the app passes in what to show and
//! receives what the user did through callbacks and [`PromptEvent`]s.

pub mod command_palette;
pub mod components;
pub mod drag;
pub mod icon;
pub mod kit;
pub mod motion;
pub mod overlay;
pub mod prompt;
pub mod split_view;
pub mod status_bar;
pub mod theme;
pub mod window_chrome;

pub use command_palette::{CommandPalette, PALETTE_CONTEXT, PaletteEvent, bind_palette_keys};
pub use components::{Button, ButtonSize, ButtonVariant};
pub use drag::{DragPreview, DraggedAgent, DraggedPane, DraggedTab, DropEdge};
pub use icon::{Icon, IconName, IconSize};
pub use kit::{KitAssets, gpui_component, init_kit, sync_kit_theme};
pub use motion::{MAX_DURATION, MotionSettings, offset_px, opacity_for};
pub use overlay::Overlay;
pub use prompt::{PromptEvent, PromptInput};
pub use split_view::{PaneView, SplitView};
pub use status_bar::{BannerKind, StatusBanner, keycap};
pub use theme::{Theme, Tone};
pub use window_chrome::window_drag_area;
