//! xctx: a native macOS terminal multiplexer. One window holds tabs; each tab is a tree of split panes, each
//! running a shell.

mod agent_browser;
mod browser;
mod control;
mod deck;
mod engine;
mod keymap;
mod logo;
mod tab_status;
mod tabs;
mod theme;
mod ui_prefs;
mod workspace;

use gpui::{
    App, AppContext, Bounds, Menu, MenuItem, SystemMenuType, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowOptions, point, prelude::*, px, size,
    transparent_black,
};
use xctx_ui::{KitAssets, Theme, gpui_component::Root, init_kit};

use crate::keymap::{Quit, bind_keys};
use crate::workspace::Workspace;

fn main() {
    // Chromium's framework is loaded before anything else; without the app bundle that holds it (a bare
    // `cargo run`), the browser pane reports that it is unavailable.
    #[cfg(feature = "chromium")]
    if !xctx_chromium::load_framework() {
        eprintln!("xctx: Chromium is not in this build's app bundle; run scripts/chromium-dev.sh");
    }
    gpui_platform::application()
        .with_assets(KitAssets)
        .run(|cx: &mut App| {
            cx.set_global(Theme::dark());
            // Chromium starts once GPUI has made its application, and then runs from this loop.
            #[cfg(feature = "chromium")]
            if let Err(e) = xctx_chromium::start() {
                eprintln!("xctx: Chromium did not start: {e}");
            } else if xctx_chromium::available() {
                let exec = cx.background_executor().clone();
                cx.spawn(async move |_| {
                    loop {
                        exec.timer(std::time::Duration::from_millis(4)).await;
                        xctx_chromium::pump();
                    }
                })
                .detach();
            }
            init_kit(cx);
            bind_keys(cx);
            xctx_term_view::bind_keys(cx);
            cx.on_action(|_: &Quit, cx| cx.quit());
            cx.set_menus(vec![Menu::new(xctx_core::APP_NAME).items([
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Quit xctx", Quit),
            ])]);
            cx.on_window_closed(|cx, _window_id| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let data_dir = xctx_core::store::data_dir().ok();
            let prefs = ui_prefs::UiPrefs::load(data_dir.as_deref());
            let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);
            let (light_x, light_y) = Theme::TRAFFIC_LIGHT_POSITION;
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some(xctx_core::APP_NAME.into()),
                        // The window draws its own tab row under the traffic lights, and moves itself from that
                        // row's empty parts.
                        appears_transparent: true,
                        traffic_light_position: Some(point(light_x, light_y)),
                    }),
                    app_owns_titlebar_drag: true,
                    window_background: if prefs.translucent {
                        WindowBackgroundAppearance::Blurred
                    } else {
                        WindowBackgroundAppearance::Opaque
                    },
                    window_min_size: Some(size(px(760.0), px(480.0))),
                    ..Default::default()
                },
                |window, cx| {
                    let workspace = cx.new(|cx| Workspace::new(prefs, data_dir, window, cx));
                    cx.new(|cx| Root::new(workspace, window, cx).bg(transparent_black()))
                },
            );
            if let Err(e) = opened {
                eprintln!("xctx: could not open the main window: {e}");
                cx.quit();
                return;
            }

            cx.activate(true);
        });
}
