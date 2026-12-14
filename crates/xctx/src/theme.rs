//! The window's theme for the system appearance, and the terminal palette drawn from it.

use gpui::{Hsla, WindowAppearance};
use xctx_term_view::TerminalTheme;
use xctx_ui::Theme;

/// The theme for the system `appearance`, translucent when `translucent`.
pub(crate) fn theme_for(appearance: WindowAppearance, translucent: bool) -> Theme {
    let theme = match appearance {
        WindowAppearance::Light | WindowAppearance::VibrantLight => Theme::light(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Theme::dark(),
    };
    if translucent {
        theme.translucent()
    } else {
        theme
    }
}

/// Build the terminal palette from the active window [`Theme`]. Every terminal sits in a frame painted with
/// `surface`, so its own default background is fully transparent: one surface layer, in opaque and translucent
/// windows alike. Text and the cursor stay opaque.
pub(crate) fn terminal_theme(theme: &Theme) -> TerminalTheme {
    let opaque = |color: Hsla| color.alpha(1.0).to_rgb();
    TerminalTheme {
        foreground: opaque(theme.text),
        background: theme.surface.alpha(0.0).to_rgb(),
        cursor: opaque(theme.text),
        cursor_text: opaque(theme.surface),
        selection: theme.accent.alpha(0.33).to_rgb(),
        scrollback_indicator: theme.text_muted.alpha(0.40).to_rgb(),
        ansi: theme.ansi.map(Hsla::to_rgb),
        drop_highlight: theme.accent.alpha(0.18).to_rgb(),
    }
}
