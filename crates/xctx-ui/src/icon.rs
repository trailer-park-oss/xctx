//! Embedded Lucide SVG icons (ISC licence) and the [`Icon`] GPUI component.
//!
//! All SVGs are compiled directly into the binary via `include_bytes!` and exposed through
//! [`UiAssets`] (implementing [`gpui::AssetSource`]), so rendering icons performs zero runtime
//! file I/O. Register [`UiAssets`] when starting the application:
//!
//! ```ignore
//! gpui_platform::application()
//!     .with_assets(xctx_ui::UiAssets)
//!     .run(|cx| { /* ... */ });
//! ```

use std::borrow::Cow;

use gpui::{
    App, AssetSource, Hsla, Pixels, Radians, Result, SharedString, Transformation, Window,
    prelude::*, px, svg,
};

use crate::theme::{Theme, Tone};

/// Every built-in icon bundled with `xctx-ui` (Lucide, ISC licence).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconName {
    // States
    /// Error / failed circle-x.
    Error,
    /// Completed / approved checkmark.
    Check,

    // Roles and pane kinds
    /// Orchestrator agent coordinating subagents.
    Orchestrator,
    /// Shell / terminal pane.
    Terminal,

    // Shell and pane actions
    /// Search / command palette.
    Search,
    /// Create / add item.
    Plus,
    /// Close / dismiss control.
    Close,
    /// Collapsed disclosure chevron.
    ChevronRight,
    /// Back: a chevron pointing left.
    ChevronLeft,
    /// Maximize / zoom pane.
    Maximize,
    /// Refresh / reload.
    Refresh,
    /// Open external link.
    ExternalLink,

    // Tools
    /// Locked: a tool waiting for the user's approval.
    Lock,
    /// A web page: the browser tool.
    Globe,
    /// A folder: the files tool.
    Folder,
    /// Two arrows pointing inwards: end a zoom.
    Minimize,
    /// Stacked sheets: window appearance (translucency).
    Layers,
    /// The command key: the command palette.
    Command,

    // Composer
    /// An arrow pointing up: send a message.
    ArrowUp,
    /// A filled square: stop what is running.
    Stop,
    /// A checklist: the steps a turn took.
    ListChecks,
    /// An open ring, spun while work is in progress.
    Loader,
    /// Up and down chevrons: a pop-up menu button.
    ChevronsUpDown,
    /// A dial: an effort or intensity setting.
    Gauge,

    // Title bar
    /// The harness: a coding agent at work.
    Sparkles,
    /// A git branch.
    GitBranch,
    /// Two columns: split a pane side by side.
    Columns2,
    /// Two rows: split a pane top and bottom.
    Rows2,
    /// Tiles: the harness's widget cards.
    LayoutDashboard,
    /// A pulse line: a system monitor (htop, btop).
    Activity,
    /// Angle brackets: a text editor (vim, helix).
    Code,
    /// A window: a full-screen terminal program.
    AppWindow,
    /// A chevron pointing down: a menu.
    ChevronDown,
}

impl IconName {
    /// All bundled icons in declaration order, grouped by state, role and action.
    pub const ALL: &'static [Self] = &[
        Self::Error,
        Self::Check,
        Self::Orchestrator,
        Self::Terminal,
        Self::Search,
        Self::Plus,
        Self::Close,
        Self::ChevronRight,
        Self::ChevronLeft,
        Self::Maximize,
        Self::Refresh,
        Self::ExternalLink,
        Self::Lock,
        Self::Globe,
        Self::Folder,
        Self::Minimize,
        Self::Layers,
        Self::Command,
        Self::ArrowUp,
        Self::Stop,
        Self::ListChecks,
        Self::Loader,
        Self::ChevronsUpDown,
        Self::Gauge,
        Self::Sparkles,
        Self::GitBranch,
        Self::Columns2,
        Self::Rows2,
        Self::LayoutDashboard,
        Self::Activity,
        Self::Code,
        Self::AppWindow,
        Self::ChevronDown,
    ];

    /// The asset path used with [`UiAssets`] and [`gpui::svg`].
    pub const fn path(self) -> &'static str {
        match self {
            Self::Error => "icons/error.svg",
            Self::Check => "icons/check.svg",
            Self::Orchestrator => "icons/orchestrator.svg",
            Self::Terminal => "icons/terminal.svg",
            Self::Search => "icons/search.svg",
            Self::Plus => "icons/plus.svg",
            Self::Close => "icons/close.svg",
            Self::ChevronRight => "icons/chevron-right.svg",
            Self::ChevronLeft => "icons/chevron-left.svg",
            Self::Maximize => "icons/maximize.svg",
            Self::Refresh => "icons/refresh.svg",
            Self::ExternalLink => "icons/external-link.svg",
            Self::Lock => "icons/lock.svg",
            Self::Globe => "icons/globe.svg",
            Self::Folder => "icons/folder.svg",
            Self::Minimize => "icons/minimize.svg",
            Self::Layers => "icons/layers.svg",
            Self::Command => "icons/command.svg",
            Self::ArrowUp => "icons/arrow-up.svg",
            Self::Stop => "icons/stop.svg",
            Self::ListChecks => "icons/list-checks.svg",
            Self::Loader => "icons/loader.svg",
            Self::ChevronsUpDown => "icons/chevrons-up-down.svg",
            Self::Gauge => "icons/gauge.svg",
            Self::Sparkles => "icons/sparkles.svg",
            Self::GitBranch => "icons/git-branch.svg",
            Self::Columns2 => "icons/columns-2.svg",
            Self::Rows2 => "icons/rows-2.svg",
            Self::LayoutDashboard => "icons/layout-dashboard.svg",
            Self::Activity => "icons/activity.svg",
            Self::Code => "icons/code.svg",
            Self::AppWindow => "icons/app-window.svg",
            Self::ChevronDown => "icons/chevron-down.svg",
        }
    }

    /// Short kebab-case name matching the SVG file stem.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Check => "check",
            Self::Orchestrator => "orchestrator",
            Self::Terminal => "terminal",
            Self::Search => "search",
            Self::Plus => "plus",
            Self::Close => "close",
            Self::ChevronRight => "chevron-right",
            Self::ChevronLeft => "chevron-left",
            Self::Maximize => "maximize",
            Self::Refresh => "refresh",
            Self::ExternalLink => "external-link",
            Self::Lock => "lock",
            Self::Globe => "globe",
            Self::Folder => "folder",
            Self::Minimize => "minimize",
            Self::Layers => "layers",
            Self::Command => "command",
            Self::ArrowUp => "arrow-up",
            Self::Stop => "stop",
            Self::ListChecks => "list-checks",
            Self::Loader => "loader",
            Self::ChevronsUpDown => "chevrons-up-down",
            Self::Gauge => "gauge",
            Self::Sparkles => "sparkles",
            Self::GitBranch => "git-branch",
            Self::Columns2 => "columns-2",
            Self::Rows2 => "rows-2",
            Self::LayoutDashboard => "layout-dashboard",
            Self::Activity => "activity",
            Self::Code => "code",
            Self::AppWindow => "app-window",
            Self::ChevronDown => "chevron-down",
        }
    }

    /// Raw embedded SVG bytes for this icon.
    pub const fn bytes(self) -> &'static [u8] {
        match self {
            Self::Error => include_bytes!("../assets/icons/error.svg"),
            Self::Check => include_bytes!("../assets/icons/check.svg"),
            Self::Orchestrator => include_bytes!("../assets/icons/orchestrator.svg"),
            Self::Terminal => include_bytes!("../assets/icons/terminal.svg"),
            Self::Search => include_bytes!("../assets/icons/search.svg"),
            Self::Plus => include_bytes!("../assets/icons/plus.svg"),
            Self::Close => include_bytes!("../assets/icons/close.svg"),
            Self::ChevronRight => include_bytes!("../assets/icons/chevron-right.svg"),
            Self::ChevronLeft => include_bytes!("../assets/icons/chevron-left.svg"),
            Self::Maximize => include_bytes!("../assets/icons/maximize.svg"),
            Self::Refresh => include_bytes!("../assets/icons/refresh.svg"),
            Self::ExternalLink => include_bytes!("../assets/icons/external-link.svg"),
            Self::Lock => include_bytes!("../assets/icons/lock.svg"),
            Self::Globe => include_bytes!("../assets/icons/globe.svg"),
            Self::Folder => include_bytes!("../assets/icons/folder.svg"),
            Self::Minimize => include_bytes!("../assets/icons/minimize.svg"),
            Self::Layers => include_bytes!("../assets/icons/layers.svg"),
            Self::Command => include_bytes!("../assets/icons/command.svg"),
            Self::ArrowUp => include_bytes!("../assets/icons/arrow-up.svg"),
            Self::Stop => include_bytes!("../assets/icons/stop.svg"),
            Self::ListChecks => include_bytes!("../assets/icons/list-checks.svg"),
            Self::Loader => include_bytes!("../assets/icons/loader.svg"),
            Self::ChevronsUpDown => include_bytes!("../assets/icons/chevrons-up-down.svg"),
            Self::Gauge => include_bytes!("../assets/icons/gauge.svg"),
            Self::Sparkles => include_bytes!("../assets/icons/sparkles.svg"),
            Self::GitBranch => include_bytes!("../assets/icons/git-branch.svg"),
            Self::Columns2 => include_bytes!("../assets/icons/columns-2.svg"),
            Self::Rows2 => include_bytes!("../assets/icons/rows-2.svg"),
            Self::LayoutDashboard => include_bytes!("../assets/icons/layout-dashboard.svg"),
            Self::Activity => include_bytes!("../assets/icons/activity.svg"),
            Self::Code => include_bytes!("../assets/icons/code.svg"),
            Self::AppWindow => include_bytes!("../assets/icons/app-window.svg"),
            Self::ChevronDown => include_bytes!("../assets/icons/chevron-down.svg"),
        }
    }

    /// Look up an icon by its [`IconName::path`].
    pub fn from_path(path: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|icon| icon.path() == path)
    }
}

/// Standard icon sizes aligned to the 4px shell density grid.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum IconSize {
    /// 12px: status line, compact badges, inline indicators.
    Xs,
    /// 14px: pane headers (24px), roster rows (28px), compact buttons.
    #[default]
    Sm,
    /// 16px: regular buttons, inspector tabs, toast icons.
    Md,
    /// Explicit size in logical pixels.
    Custom(Pixels),
}

impl IconSize {
    /// The icon's square side length in pixels.
    pub fn pixels(self) -> Pixels {
        match self {
            Self::Xs => px(12.0),
            Self::Sm => px(14.0),
            Self::Md => px(16.0),
            Self::Custom(size) => size,
        }
    }
}

/// Zero-I/O [`AssetSource`] serving all embedded `xctx-ui` SVG icons.
#[derive(Debug, Clone, Copy, Default)]
pub struct UiAssets;

impl AssetSource for UiAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(IconName::from_path(path).map(|icon| Cow::Borrowed(icon.bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let prefix = path.trim_end_matches('/');
        let items = IconName::ALL
            .iter()
            .map(|icon| icon.path())
            .filter(|asset_path| {
                prefix.is_empty()
                    || *asset_path == prefix
                    || asset_path
                        .strip_prefix(prefix)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
            .map(SharedString::new_static)
            .collect();
        Ok(items)
    }
}

/// A monochrome SVG icon drawn from [`UiAssets`] and tinted via `text_color`.
#[derive(IntoElement)]
pub struct Icon {
    name: IconName,
    size: IconSize,
    color: Option<Hsla>,
    tone: Option<Tone>,
    rotation: Option<Radians>,
}

impl Icon {
    /// Create a new icon at [`IconSize::Sm`] (14px) using the theme's muted text colour by default.
    pub fn new(name: IconName) -> Self {
        Self {
            name,
            size: IconSize::default(),
            color: None,
            tone: None,
            rotation: None,
        }
    }

    /// Set the icon size from a preset or [`IconSize::Custom`].
    pub fn size(mut self, size: IconSize) -> Self {
        self.size = size;
        self
    }

    /// Set the icon size directly in logical pixels.
    pub fn size_px(mut self, size: Pixels) -> Self {
        self.size = IconSize::Custom(size);
        self
    }

    /// Tint the icon with an explicit colour, overriding any [`Tone`].
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    /// Tint the icon with the foreground colour of `tone` from the active [`Theme`].
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }

    /// Rotate the rendered SVG around its centre without affecting layout.
    pub fn rotation(mut self, angle: Radians) -> Self {
        self.rotation = Some(angle);
        self
    }

    /// Resolve the effective tint colour against `theme`.
    pub fn resolved_color(&self, theme: &Theme) -> Hsla {
        if let Some(color) = self.color {
            color
        } else if let Some(tone) = self.tone {
            theme.tone(tone).fg
        } else {
            theme.text_muted
        }
    }
}

impl RenderOnce for Icon {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = Theme::of(cx);
        let color = self.resolved_color(&theme);
        let mut element = svg()
            .path(self.name.path())
            .size(self.size.pixels())
            .flex_none()
            .text_color(color);
        if let Some(angle) = self.rotation {
            element = element.with_transformation(Transformation::rotate(angle));
        }
        element
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use gpui::SvgRenderer;

    use super::*;

    #[test]
    fn all_icons_have_unique_paths_and_labels() {
        let mut paths = HashSet::new();
        let mut labels = HashSet::new();
        for &icon in IconName::ALL {
            assert!(paths.insert(icon.path()), "duplicate path {}", icon.path());
            assert!(
                labels.insert(icon.label()),
                "duplicate label {}",
                icon.label()
            );
            assert_eq!(IconName::from_path(icon.path()), Some(icon));
        }
        assert!(IconName::ALL.len() >= 18);
    }

    #[test]
    fn ui_assets_loads_and_lists_every_embedded_svg() {
        let assets = UiAssets;
        for &icon in IconName::ALL {
            let loaded = assets
                .load(icon.path())
                .expect("UiAssets::load should not fail")
                .expect("every IconName path must resolve");
            let text = std::str::from_utf8(&loaded).expect("SVG must be valid UTF-8");
            assert!(text.starts_with("<svg "), "invalid svg: {}", icon.path());
            assert!(
                text.contains(r#"stroke="currentColor""#),
                "missing currentColor stroke: {}",
                icon.path()
            );
        }
        assert!(assets.load("icons/does-not-exist.svg").unwrap().is_none());

        let listed = assets.list("icons").unwrap();
        assert_eq!(listed.len(), IconName::ALL.len());
        let all_listed = assets.list("").unwrap();
        assert_eq!(all_listed.len(), IconName::ALL.len());
        assert!(assets.list("other").unwrap().is_empty());
    }

    #[test]
    fn every_embedded_svg_parses_and_rasterizes_with_gpui() {
        let renderer = SvgRenderer::new(Arc::new(UiAssets));
        for &icon in IconName::ALL {
            let parsed = renderer
                .parse_svg(icon.bytes())
                .unwrap_or_else(|e| panic!("failed to parse {}: {e}", icon.path()));
            let rendered = renderer
                .render_parsed(&parsed, 1.0)
                .unwrap_or_else(|e| panic!("failed to rasterize {}: {e}", icon.path()));
            let size = rendered.size(0);
            assert!(
                size.width.0 > 0 && size.height.0 > 0,
                "empty render for {}",
                icon.path()
            );
        }
    }

    #[test]
    fn icon_color_precedence_and_sizes() {
        let theme = Theme::dark();
        assert_eq!(IconSize::Xs.pixels(), px(12.0));
        assert_eq!(IconSize::Sm.pixels(), px(14.0));
        assert_eq!(IconSize::Md.pixels(), px(16.0));
        assert_eq!(IconSize::Custom(px(18.0)).pixels(), px(18.0));

        assert_eq!(
            Icon::new(IconName::Check).resolved_color(&theme),
            theme.text_muted
        );
        assert_eq!(
            Icon::new(IconName::Check)
                .tone(Tone::Success)
                .resolved_color(&theme),
            theme.success
        );
        assert_eq!(
            Icon::new(IconName::Check)
                .tone(Tone::Success)
                .color(theme.danger)
                .resolved_color(&theme),
            theme.danger
        );
    }
}
