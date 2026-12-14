//! Browser panes: a live `WKWebView` (`xctx-web-view`) under a toolbar with Back, Forward, Reload and an address
//! field. The address field takes a URL, a host such as `localhost:3000`, or words to search for.
//!
//! The page draws above GPUI, so each frame the pane's page area places it ([`page_area`]) and the end of the
//! frame hides every page that was not placed ([`Workspace::browser_frame_end`]): another tab is shown, the pane is
//! zoomed away, or the command palette is open over it. A page is closed with its pane.

use std::cell::Cell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::engine::{WebView, WindowHost};
use futures::StreamExt as _;
use gpui::{
    Animation, AnimationExt, AnyElement, AppContext, Context, Entity, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Window, canvas, div, px,
};
use xctx_layout::PaneId;
use xctx_ui::{
    Button, ButtonSize, ButtonVariant, Icon, IconName, IconSize, MotionSettings, PromptEvent,
    PromptInput, Theme,
    motion::{
        MAX_DURATION, SPRING_SMOOTH, SPRING_SNAPPY, SpringAnimation, ambient_animation,
        ambient_enabled, ease_out_quint, opacity_for, spring_animation,
    },
};

use crate::keymap::{ReloadPage, with_key_chord};
use crate::workspace::{Pane, PaneBody, Workspace};

/// The page a new browser pane opens when no address is given.
pub(crate) const START_PAGE: &str = "https://duckduckgo.com/";

/// The current time in Unix seconds.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "cookie" } else { "cookies" }
}

/// What to tell the user after an import, and whether it should stay until dismissed (it does when something
/// was skipped or nothing came in).
fn import_summary(report: &xctx_import::Report, loaded: usize) -> (String, bool) {
    if report.imported.is_empty() && report.skipped.is_empty() {
        return ("No other browsers found.".to_owned(), true);
    }
    let from: Vec<&str> = report
        .imported
        .iter()
        .filter(|(_, count)| *count > 0)
        .map(|(name, _)| name.as_str())
        .collect();
    let mut text = match (loaded, from.split_last()) {
        (0, _) | (_, None) => "No cookies imported.".to_owned(),
        (n, Some((last, []))) => {
            format!(
                "Imported {n} {} from {last}. Reload open pages to use them.",
                plural(n)
            )
        }
        (n, Some((last, rest))) => format!(
            "Imported {n} {} from {} and {last}. Reload open pages to use them.",
            plural(n),
            rest.join(", ")
        ),
    };
    for (name, why) in &report.skipped {
        text.push_str(&format!(" {name}: {why}."));
    }
    (text, loaded == 0 || !report.skipped.is_empty())
}

/// What the address field searches with when given words rather than an address.
const SEARCH_URL: &str = "https://duckduckgo.com/?q=";

/// A browser pane: its page and its address field.
pub(crate) struct BrowserPane {
    pub(crate) view: WebView,
    pub(crate) address: Entity<PromptInput>,
    /// Where the keys go while the pane is focused and its address is not being edited (the window's shortcuts
    /// still reach ⌘L and ⌘R from here).
    pub(crate) focus: FocusHandle,
    /// The loading bar's state across renders.
    loading: LoadingBar,
    _address_events: Subscription,
}

/// What the loading bar remembers between renders, so it can tell a load starting and ending apart from a pane
/// that was simply drawn again.
#[derive(Default)]
struct LoadingBar {
    /// Whether the page was loading when last drawn.
    was_loading: Cell<bool>,
    /// Counts the loads seen; it keys the bar's animations so each load plays them afresh.
    loads: Cell<u64>,
    /// When the last load ended, while its bar may still be fading out.
    ended_at: Cell<Option<Instant>>,
}

/// How long the loading bar takes to fade in when a load starts.
const LOADING_FADE_IN: Duration = Duration::from_millis(120);

/// How long the loading bar takes to fade out when a load ends.
const LOADING_FADE_OUT: Duration = MAX_DURATION;

/// How long the loading bar's highlight takes to sweep once across the page.
const LOADING_SHIMMER_PERIOD: Duration = Duration::from_millis(1200);

/// The width of the loading bar's sweeping highlight, as a share of the page's width.
const LOADING_SHIMMER_WIDTH: f32 = 0.3;

impl Drop for BrowserPane {
    fn drop(&mut self) {
        // Take the page off the window with its pane.
        self.view.close();
    }
}

impl BrowserPane {
    /// The pane's title: the page's title, else its host, else "browser".
    pub(crate) fn title(&self) -> String {
        let status = self.view.status();
        if let Some(title) = status.title.filter(|t| !t.trim().is_empty()) {
            return title;
        }
        status
            .url
            .as_deref()
            .and_then(host_of)
            .map_or_else(|| "browser".to_owned(), str::to_owned)
    }
}

/// The host part of `url`, such as `example.com` for `https://example.com/a`.
fn host_of(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty()).then_some(host)
}

/// What to load for `input` typed in the address field: a URL as it is; `localhost`, an IP address or a dotted host
/// (with an optional port and path) over `http` for local addresses and `https` otherwise; anything else as a
/// search. `None` for blank input.
pub(crate) fn address_url(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if input.contains("://") || input.starts_with("about:") {
        return Some(input.to_owned());
    }
    let host = input.split(['/', '?', '#']).next().unwrap_or(input);
    let name = host.rsplit_once(':').map_or(host, |(name, port)| {
        if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
            name
        } else {
            host
        }
    });
    let local = name == "localhost"
        || name.ends_with(".localhost")
        || name.parse::<std::net::Ipv4Addr>().is_ok();
    let looks_like_host = !input.contains(char::is_whitespace)
        && (local || (name.contains('.') && !name.starts_with('.') && !name.ends_with('.')));
    if looks_like_host {
        let scheme = if local { "http" } else { "https" };
        return Some(format!("{scheme}://{input}"));
    }
    Some(format!("{SEARCH_URL}{}", query_escape(input)))
}

/// `text` escaped for a URL query value.
fn query_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `url` as the address field shows it while not being edited: the host, then the rest (path and query), without
/// the scheme or a trailing slash.
fn split_display_url(url: &str) -> (String, String) {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    let (host, path) = match rest.find(['/', '?', '#']) {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let path = if path == "/" { "" } else { path };
    (host.to_owned(), path.to_owned())
}

/// The page area of a browser pane: it places `view` over itself while it is drawn and `place` holds.
fn page_area(view: WebView, place: bool) -> AnyElement {
    canvas(
        move |bounds, _, _| {
            if place {
                view.place(bounds);
                // The page has the keyboard only after the user clicked into it, never because it focused one of
                // its own inputs (an autofocused search box would take what is typed in the address field).
                if !view.user_clicked_inside() {
                    view.release_focus();
                }
            }
        },
        |_, _, _, _| {},
    )
    .size_full()
    .into_any_element()
}

/// The 2px loading strip at the top of a browser pane, above the page (the page is a native view drawn over GPUI, so
/// the strip keeps its own row instead of lying over the page; the row is always there so the page never moves).
///
/// While `loading`, it fades in and shows the real `progress` in the accent colour, with a highlight sweeping across
/// it over and over; when the load ends, the full bar fades out. With `reduced_motion`, the bar shows the progress
/// with no sweep and no fades. The sweep is ambient: it runs only while `ambient` holds (the window is active and
/// motion is not reduced), so an inactive window schedules no frames. `now` is the app's clock, and `bar` keeps what it needs across renders.
fn loading_bar(
    bar: &LoadingBar,
    loading: bool,
    progress: f64,
    reduced_motion: bool,
    ambient: bool,
    now: Instant,
    theme: &Theme,
) -> AnyElement {
    let was_loading = bar.was_loading.replace(loading);
    if loading && !was_loading {
        bar.loads.set(bar.loads.get().wrapping_add(1));
        bar.ended_at.set(None);
    } else if !loading && was_loading {
        bar.ended_at.set(Some(now));
    }
    let load = bar.loads.get();
    let strip = div()
        .relative()
        .flex_none()
        .w_full()
        .h(px(2.0))
        .overflow_hidden();
    let fill = |share: f32| {
        div()
            .absolute()
            .top_0()
            .left_0()
            .h_full()
            .w(gpui::relative(share))
            .bg(theme.accent)
    };
    // The progress fill glides to each new value with a critically damped spring, keeping its velocity when
    // progress updates arrive mid-glide. It mounts at its target, so nothing replays on re-render.
    let springy_fill = |share: f32| {
        div()
            .absolute()
            .top_0()
            .left_0()
            .h_full()
            .bg(theme.accent)
            .with_spring(
                ("web-loading-fill", load),
                SpringAnimation::new(SPRING_SMOOTH).to(share),
                |el, share| el.w(gpui::relative(share.clamp(0.0, 1.0))),
            )
    };
    if loading {
        let share = if progress.is_finite() {
            progress.clamp(0.05, 1.0) as f32
        } else {
            0.05
        };
        if reduced_motion {
            return strip.child(fill(share)).into_any_element();
        }
        let fill_layer = springy_fill(share);
        let sweep = div()
            .absolute()
            .top_0()
            .h_full()
            .w(gpui::relative(LOADING_SHIMMER_WIDTH))
            .bg(gpui::white().opacity(0.45));
        let shimmer = ambient.then(|| {
            sweep.with_animation(
                ("web-loading-shimmer", load),
                ambient_animation(LOADING_SHIMMER_PERIOD).with_easing(gpui::ease_in_out),
                |shimmer, delta| {
                    let from = -LOADING_SHIMMER_WIDTH;
                    shimmer.left(gpui::relative(from + (1.0 - from) * delta))
                },
            )
        });
        let bar = div()
            .absolute()
            .inset_0()
            .bg(theme.accent.opacity(0.18))
            .child(fill_layer)
            .children(shimmer)
            .with_animation(
                ("web-loading-in", load),
                Animation::new(LOADING_FADE_IN).with_easing(ease_out_quint),
                |bar, delta| bar.opacity(opacity_for(delta)),
            );
        return strip.child(bar).into_any_element();
    }
    let fading = !reduced_motion
        && bar
            .ended_at
            .get()
            .is_some_and(|ended| now.saturating_duration_since(ended) < LOADING_FADE_OUT);
    if !fading {
        bar.ended_at.set(None);
        return strip.into_any_element();
    }
    strip
        .child(fill(1.0).with_animation(
            ("web-loading-out", load),
            Animation::new(LOADING_FADE_OUT).with_easing(ease_out_quint),
            |bar, delta| bar.opacity(1.0 - opacity_for(delta)),
        ))
        .into_any_element()
}

impl Workspace {
    /// A new browser pane `pane` showing `url` (the [`START_PAGE`] when `None`). Shows the error
    /// and returns `None` when the window cannot hold a page.
    pub(crate) fn spawn_browser(
        &mut self,
        pane: PaneId,
        url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Pane> {
        let created = WindowHost::of(window).and_then(|host| WebView::new(&host));
        let (view, mut changes) = match created {
            Ok(created) => created,
            Err(e) => {
                self.error(format!("could not open a browser: {e}"), cx);
                return None;
            }
        };
        let url = url.unwrap_or_else(|| START_PAGE.to_owned());
        if let Err(e) = view.load(&url) {
            self.error(format!("could not open {url}: {e}"), cx);
        }
        let address = cx.new(|cx| {
            let mut input = PromptInput::new(cx)
                .compact(true)
                .borderless(true)
                .placeholder("Search or enter an address");
            input.set_value(&url, cx);
            input
        });
        let address_events = cx.subscribe_in(
            &address,
            window,
            move |this, _, event: &PromptEvent, window, cx| match event {
                PromptEvent::Submit(text) => {
                    this.browser_go(pane, text, cx);
                    this.leave_address(pane, false, window, cx);
                }
                PromptEvent::Cancel => this.leave_address(pane, true, window, cx),
            },
        );
        // Redraw as the page loads, and keep the address field on the page's URL while it is not being edited.
        cx.spawn_in(window, async move |this, cx| {
            while changes.next().await.is_some() {
                let redrawn = this.update_in(cx, |this, window, cx| {
                    this.browser_changed(pane, window, cx);
                });
                if redrawn.is_err() {
                    break;
                }
            }
        })
        .detach();
        Some(Pane::new(
            PaneBody::Browser(Box::new(BrowserPane {
                view,
                address,
                focus: cx.focus_handle(),
                loading: LoadingBar::default(),
                _address_events: address_events,
            })),
            None::<PathBuf>,
        ))
    }

    fn browser_mut(&mut self, pane: PaneId) -> Option<&mut BrowserPane> {
        match &mut self.pane_mut(pane)?.body {
            PaneBody::Browser(browser) => Some(browser),
            _ => None,
        }
    }

    /// Load what was typed in the address field of browser pane `pane`.
    pub(crate) fn browser_go(&mut self, pane: PaneId, text: &str, cx: &mut Context<Self>) {
        let Some(url) = address_url(text) else {
            return;
        };
        let Some(browser) = self.browser_mut(pane) else {
            return;
        };
        let loaded = browser.view.load(&url);
        let address = browser.address.clone();
        address.update(cx, |input, cx| input.set_value(&url, cx));
        if let Err(e) = loaded {
            self.error(format!("could not open {url}: {e}"), cx);
        }
        cx.notify();
    }

    /// Enter or Esc in the address field: take the keys off the field (they go to the window's shortcuts until the
    /// page is clicked); with `reset` (Esc), drop the edit and show the page's address again.
    fn leave_address(
        &mut self,
        pane: PaneId,
        reset: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(browser) = self.browser_mut(pane) else {
            return;
        };
        let address = browser.address.clone();
        if reset && let Some(url) = browser.view.url() {
            address.update(cx, |input, cx| input.set_value(&url, cx));
        }
        browser.focus.focus(window, cx);
        cx.notify();
    }

    /// The page of browser pane `pane` changed: show its URL in the address field unless the user is typing there.
    fn browser_changed(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(browser) = self.browser_mut(pane) else {
            return;
        };
        // The page is a native view, so a click in it never reaches the pane: its monitor reports the click here.
        let clicked = browser.view.user_clicked_inside();
        let address = browser.address.clone();
        let url = browser.view.url();
        if clicked
            && self
                .active_tab()
                .is_some_and(|tab| tab.tree.contains(pane) && tab.tree.focused() != pane)
        {
            self.focus_pane(pane, window, cx);
            return;
        }
        let editing = address.focus_handle(cx).is_focused(window);
        if let Some(url) = url.filter(|_| !editing)
            && address.read(cx).value() != url
        {
            address.update(cx, |input, cx| input.set_value(&url, cx));
        }
        cx.notify();
    }

    /// The header row of browser pane `pane`, drawn in place of its title: Back, Forward, Reload, the address field
    /// and Open in your browser.
    pub(crate) fn browser_header(
        &self,
        pane: PaneId,
        browser: &BrowserPane,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx);
        let status = browser.view.status();
        let entity = cx.entity().downgrade();
        let nav = |id: &'static str, icon: IconName, tooltip: SharedString, enabled: bool| {
            Button::new((id, pane.0), "")
                .icon(icon)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Compact)
                .tooltip(tooltip)
                .disabled(!enabled)
        };
        let act = |run: fn(&WebView)| {
            let entity = entity.clone();
            move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                let _ = entity.update(cx, |this, cx| {
                    if let Some(browser) = this.browser_mut(pane) {
                        run(&browser.view);
                    }
                    cx.notify();
                });
            }
        };
        let editing = browser.address.focus_handle(cx).is_focused(window);
        let url = status.url.clone().unwrap_or_default();
        let secure = url.starts_with("https://");
        let field: AnyElement = if editing {
            browser.address.clone().into_any_element()
        } else {
            let (host, rest) = split_display_url(&url);
            let focus = entity.clone();
            let hover = theme.hover;
            div()
                .id(("web-address", pane.0))
                .flex()
                .items_center()
                .gap(Theme::SPACE_1)
                .size_full()
                .min_w_0()
                .cursor_text()
                .child(
                    Icon::new(if secure {
                        IconName::Lock
                    } else {
                        IconName::Globe
                    })
                    .size(IconSize::Xs)
                    .color(theme.text_subtle),
                )
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .truncate()
                        .text_size(Theme::TEXT_SM)
                        .child(div().flex_none().text_color(theme.text).child(host))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(theme.text_subtle)
                                .child(rest),
                        ),
                )
                .hover(move |style| style.bg(hover))
                .on_click(move |_, window, cx| {
                    let _ = focus.update(cx, |this, cx| this.focus_address(pane, window, cx));
                })
                .into_any_element()
        };
        // While editing, an accent border and tint fade in over the pill (opacity only). The layer is drawn behind
        // the field and takes no mouse events; it is only drawn while editing, so it replays each time editing
        // starts.
        let accent = editing.then(|| {
            let layer = div()
                .absolute()
                .top(px(-1.0))
                .left(px(-1.0))
                .right(px(-1.0))
                .bottom(px(-1.0))
                .rounded(Theme::RADIUS_FULL)
                .border_1()
                .border_color(theme.glass(theme.accent, 0.6))
                .bg(theme.accent.opacity(0.08));
            let glow_color = theme.accent.opacity(0.35);
            if MotionSettings::is_reduced(cx) {
                layer.into_any_element()
            } else {
                layer
                    .with_animation(
                        ("web-address-focus", pane.0),
                        spring_animation(SPRING_SNAPPY),
                        move |layer, delta| {
                            let glow = delta.max(0.0);
                            layer
                                .opacity(opacity_for(delta.min(1.0)))
                                .shadow(vec![Theme::glow(glow_color, glow)])
                        },
                    )
                    .into_any_element()
            }
        });
        let pill = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .h(px(22.0))
            .px(Theme::SPACE_2)
            .rounded(Theme::RADIUS_FULL)
            .bg(theme.hover)
            .border_1()
            .border_color(theme.border_subtle)
            .children(accent)
            .child(field);
        let external = entity.clone();
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(2.0))
            .child(
                nav(
                    "web-back",
                    IconName::ChevronLeft,
                    "Back".into(),
                    status.can_go_back,
                )
                .on_click(act(WebView::go_back)),
            )
            .child(
                nav(
                    "web-forward",
                    IconName::ChevronRight,
                    "Forward".into(),
                    status.can_go_forward,
                )
                .on_click(act(WebView::go_forward)),
            )
            .child(
                nav(
                    "web-reload",
                    if status.loading {
                        IconName::Close
                    } else {
                        IconName::Refresh
                    },
                    if status.loading {
                        "Stop".into()
                    } else {
                        with_key_chord("Reload", &ReloadPage, cx)
                    },
                    true,
                )
                .on_click(act(|view| {
                    if view.is_loading() {
                        view.stop();
                    } else {
                        view.reload();
                    }
                })),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .px(Theme::SPACE_1)
                    .child(pill),
            )
            .child(
                nav(
                    "web-external",
                    IconName::ExternalLink,
                    "Open in your browser".into(),
                    !url.is_empty(),
                )
                .on_click(move |_, _, cx| {
                    let url =
                        external
                            .upgrade()
                            .and_then(|ws| match &ws.read(cx).pane(pane)?.body {
                                PaneBody::Browser(browser) => browser.view.url(),
                                _ => None,
                            });
                    if let Some(url) = url {
                        cx.open_url(&url);
                    }
                }),
            )
            .into_any_element()
    }

    /// The content of browser pane `browser`: a loading bar and any load error over its page. The page is placed
    /// only when `place` holds (nothing is drawn over the panes).
    pub(crate) fn render_browser(
        &self,
        browser: &BrowserPane,
        place: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::of(cx);
        let status = browser.view.status();
        let progress = loading_bar(
            &browser.loading,
            status.loading,
            status.progress,
            MotionSettings::is_reduced(cx),
            ambient_enabled(window, cx),
            cx.background_executor().now(),
            &theme,
        );
        let error = status.error.clone().map(|error| {
            div()
                .flex_none()
                .px(Theme::SPACE_3)
                .py(Theme::SPACE_1)
                .text_size(Theme::TEXT_SM)
                .text_color(theme.danger)
                .child(error)
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .track_focus(&browser.focus)
            .child(progress)
            .children(error)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(page_area(browser.view.clone(), place)),
            )
            .into_any_element()
    }

    /// ⌘L, or a click on the address: edit the address of browser pane `pane`, with all of it selected.
    pub(crate) fn focus_address(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(browser) = self.browser_mut(pane) else {
            return;
        };
        let address = browser.address.clone();
        if let Some(url) = browser.view.url() {
            address.update(cx, |input, cx| input.set_value(&url, cx));
        }
        address.update(cx, |input, cx| input.select_all(cx));
        address.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Open `url` in the shown tab's browser: the first browser pane of the tab, else a new one beside the focused
    /// pane.
    /// Copy the cookies of the other browsers on this Mac into the browser panes' store, then say what happened.
    /// Reading Chrome-family cookies makes macOS ask for Keychain access, so this runs off the main thread.
    pub(crate) fn import_browser_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            self.error("could not find your home folder", cx);
            return;
        };
        self.info(
            "Reading cookies from your browsers… macOS may ask to use the Keychain.",
            cx,
        );
        let now = unix_now();
        cx.spawn_in(window, async move |this, cx| {
            let report = cx
                .background_executor()
                .spawn(async move { xctx_import::import_all(&home, now) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let loaded = match WindowHost::of(window) {
                    Ok(host) => host.load_cookies(&report.cookies, now),
                    Err(e) => {
                        this.error(format!("could not load the cookies: {e}"), cx);
                        return;
                    }
                };
                let (message, sticky) = import_summary(&report, loaded);
                if sticky {
                    this.error(message, cx);
                } else {
                    this.info(message, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_in_browser(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.active_tab().and_then(|tab| {
            tab.pane_ids().into_iter().find(|id| {
                tab.pane_body(*id)
                    .is_some_and(|body| matches!(body, PaneBody::Browser(_)))
            })
        });
        match existing {
            Some(pane) => {
                self.browser_go(pane, url, cx);
                self.focus_pane(pane, window, cx);
            }
            None => self.split_browser_at(url.to_owned(), window, cx),
        }
    }

    /// Hide every page no pane placed this frame. Draw it after the panes.
    pub(crate) fn browser_frame_end(&self) -> AnyElement {
        let views: Vec<WebView> = self
            .tabs()
            .iter()
            .flat_map(|tab| tab.pane_bodies())
            .filter_map(|body| match body {
                PaneBody::Browser(browser) => Some(browser.view.clone()),
                _ => None,
            })
            .collect();
        canvas(
            |_, _, _| {},
            move |_, _, _, _| {
                for view in &views {
                    view.end_frame();
                }
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_import_summary_names_what_came_in_and_what_was_skipped() {
        let mut report = xctx_import::Report::default();
        assert_eq!(
            import_summary(&report, 0),
            ("No other browsers found.".into(), true)
        );
        report.imported = vec![("Safari".into(), 128)];
        assert_eq!(
            import_summary(&report, 128),
            (
                "Imported 128 cookies from Safari. Reload open pages to use them.".into(),
                false
            )
        );
        report.imported.push(("Firefox".into(), 40));
        report.imported.push(("Arc".into(), 0));
        report.skipped = vec![(
            "Google Chrome".into(),
            "Keychain access was not allowed".into(),
        )];
        let (text, sticky) = import_summary(&report, 150);
        assert!(
            text.starts_with("Imported 150 cookies from Safari and Firefox."),
            "{text}"
        );
        assert!(
            text.ends_with("Google Chrome: Keychain access was not allowed."),
            "{text}"
        );
        assert!(sticky);
    }

    #[test]
    fn addresses_become_urls_and_words_become_searches() {
        assert_eq!(
            address_url("https://example.com/a").as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(
            address_url("example.com").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            address_url("localhost:3000/api").as_deref(),
            Some("http://localhost:3000/api")
        );
        assert_eq!(
            address_url("127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            address_url("rust gpui").as_deref(),
            Some("https://duckduckgo.com/?q=rust+gpui")
        );
        assert_eq!(
            address_url("a&b").as_deref(),
            Some("https://duckduckgo.com/?q=a%26b")
        );
        assert_eq!(address_url("   "), None);
    }

    #[test]
    fn urls_show_as_host_then_path() {
        assert_eq!(
            split_display_url("https://www.example.com/a/b?c=1"),
            ("example.com".to_owned(), "/a/b?c=1".to_owned())
        );
        assert_eq!(
            split_display_url("https://duckduckgo.com/"),
            ("duckduckgo.com".to_owned(), String::new())
        );
        assert_eq!(split_display_url(""), (String::new(), String::new()));
    }

    #[test]
    fn hosts_are_read_from_urls() {
        assert_eq!(host_of("https://example.com/a?b"), Some("example.com"));
        assert_eq!(host_of("about:blank"), None);
    }
}
