//! The window chrome of xctx, drawn with GPUI: the theme, embedded SVG icons, motion helpers, the spinner,
//! overlays, the command palette, drag-and-drop payloads, the split view over an `xctx-layout` pane tree, the
//! prompt input, the status banner, and the small buttons, pills, badges and keycaps they share.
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
pub mod spinner;
pub mod split_view;
pub mod status_bar;
pub mod syntax;
pub mod theme;
pub mod window_chrome;

pub use command_palette::{CommandPalette, PALETTE_CONTEXT, PaletteEvent, bind_palette_keys};
pub use components::{Badge, Button, ButtonSize, ButtonVariant, Keycap, KeycapSize, Pill, Tooltip};
pub use drag::{DragPreview, DraggedPane, DraggedTab, DropEdge};
pub use icon::{Icon, IconName, IconSize, UiAssets};
pub use kit::{
    KitAssets, ScrollableElement, Scrollbar, ScrollbarAxis, gpui_component, init_kit,
    is_dark_theme, sync_kit_theme,
};
pub use motion::{MAX_DURATION, MotionSettings, OVERLAY_OFFSET_PX, offset_px, opacity_for};
pub use overlay::{Overlay, OverlayPlacement};
pub use prompt::{PromptEvent, PromptInput};
pub use spinner::{Spinner, spinner_angle};
pub use split_view::{PaneView, SplitView};
pub use status_bar::{BannerKind, StatusBanner, keycap};
pub use syntax::{highlight_code, language_for_path};
pub use theme::{Theme, Tone, ToneColors};
pub use window_chrome::window_drag_area;
