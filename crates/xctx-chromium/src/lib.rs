//! A Chromium browser view inside a GPUI window: the browser pane shows it and the user browses in it.
//!
//! The view is a subview of GPUI's native `NSView` ([`WindowHost`]) so it draws above GPUI's Metal layer, like
//! the WebKit view it replaces: the app places it over the pane every frame it draws the pane
//! ([`WebView::place`]) and hides it on every frame it does not ([`WebView::end_frame`]).
//!
//! Chromium brings the DevTools protocol, so the agent's page work here is the real thing: pages are read and
//! driven through `Runtime`, `Input` and `Page` commands, mouse and key input arrives as trusted events, and
//! screenshots come from the compositor. Everything runs on the main thread, and nothing blocks. Changes the
//! pane should redraw for are signalled on the [`Changes`] receiver made with the view.

#![warn(missing_docs)]

mod automation;
mod cdp;
mod client;
mod geometry;
mod runtime;

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use cef::{
    Browser, BrowserSettings, CefString, ImplBrowser, ImplBrowserHost, ImplFrame, Rect,
    RuntimeStyle, WindowInfo, browser_host_create_browser_sync,
};
use futures::channel::mpsc;
use gpui::{Bounds, Pixels};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSView};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use xctx_browser::{BrowserError, Result, app_may_open};

use geometry::{Frame, host_frame};

pub use automation::Screenshot;
pub use runtime::{available, load_framework, pump, start};

/// A signal, sent (coalesced) whenever what a view shows changed: a load started, committed, finished or
/// failed. Redraw the pane when one arrives.
pub type Changes = mpsc::Receiver<()>;

/// GPUI's native view of a window, which the browser views are added to. Keep one per window; it is cheap to
/// clone.
#[derive(Clone)]
pub struct WindowHost {
    view: Retained<NSView>,
}

impl std::fmt::Debug for WindowHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowHost").finish_non_exhaustive()
    }
}

impl WindowHost {
    /// The native view of `window`. Fails off the main thread, or when the window has no AppKit view.
    pub fn of(window: &gpui::Window) -> Result<WindowHost> {
        let unavailable = |why: &str| BrowserError::Unavailable(why.to_owned());
        MainThreadMarker::new().ok_or_else(|| unavailable("not on the main thread"))?;
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|e| BrowserError::Unavailable(format!("no window handle: {e}")))?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Err(unavailable("the window is not an AppKit window"));
        };
        // SAFETY: the handle's `ns_view` is the window's live NSView; retaining it keeps it valid for as long
        // as the host is kept.
        let view = unsafe { Retained::retain(appkit.ns_view.as_ptr().cast::<NSView>()) }
            .ok_or_else(|| unavailable("the window has no view"))?;
        Ok(WindowHost { view })
    }

    /// Loads `cookies` into the browser's store; pages loaded afterwards send them. Returns how many it
    /// accepted. The answer is given when Chromium has applied them (see [`WebView::set_cookies`]).
    pub fn load_cookies(&self, cookies: &[xctx_browser::Cookie], now: i64) -> usize {
        // Cookies go in over DevTools, which needs a browser: a hidden one does it and is closed after.
        let Ok((view, _changes)) = WebView::new(self) else {
            return 0;
        };
        let request = view.set_cookies(cookies, now);
        automation::spawn(async move {
            let _ = request.await;
            view.close();
        });
        cookies.len()
    }
}

/// What a view shows now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageStatus {
    /// The page's URL; `None` before anything was loaded.
    pub url: Option<String>,
    /// The page's title, when it has one.
    pub title: Option<String>,
    /// Whether a load is in progress.
    pub loading: bool,
    /// How far the load is, 0 to 1.
    pub progress: f64,
    /// Whether Back goes anywhere.
    pub can_go_back: bool,
    /// Whether Forward goes anywhere.
    pub can_go_forward: bool,
    /// Why the last load failed or was refused, until the next one starts.
    pub error: Option<String>,
}

/// What the handlers keep, shared with the view.
pub(crate) struct Shared {
    pub(crate) status: RefCell<PageStatus>,
    pub(crate) changes: RefCell<mpsc::Sender<()>>,
    pub(crate) cdp: cdp::Cdp,
    /// The browser, once Chromium has made it.
    pub(crate) browser: RefCell<Option<Browser>>,
    /// Chromium's view of the browser, kept until the browser has closed: it is taken out of the window then.
    pub(crate) view: RefCell<Option<Retained<NSView>>>,
    /// Whether the automation script is registered for new pages. Until it is, a load waits, so the first
    /// page gets the script too.
    pub(crate) ready: Cell<bool>,
    /// The page asked for before the browser was ready.
    pub(crate) waiting: RefCell<Option<String>>,
}

impl Shared {
    /// Tells the pane to redraw; a full channel already holds a signal.
    pub(crate) fn changed(&self) {
        let _ = self.changes.borrow_mut().try_send(());
    }
}

struct Inner {
    shared: Rc<Shared>,
    /// Chromium's own view, a subview of `host`.
    view: Retained<NSView>,
    host: Retained<NSView>,
    monitor: RefCell<Option<Retained<AnyObject>>>,
    closed: Cell<bool>,
    hidden: Cell<bool>,
    drawn: Cell<bool>,
    frame: Cell<Option<Frame>>,
    /// Whether the user's last click in the window landed on the page (shared with the event monitor).
    clicked_inside: Rc<Cell<bool>>,
    /// Keeps the DevTools observer registered.
    _devtools: RefCell<Option<cef::Registration>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.close();
    }
}

impl Inner {
    fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        self.release_focus();
        if let Some(monitor) = self.monitor.borrow_mut().take() {
            // SAFETY: the monitor was returned by addLocalMonitorForEventsMatchingMask and not removed yet.
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        // Chromium tears the browser down and removes its view itself, a little later; touching the view after
        // asking it to close is what crashes. Hide it so nothing flashes meanwhile.
        self.view.setHidden(true);
        if let Some(browser) = self.shared.browser.borrow_mut().take()
            && let Some(host) = browser.host()
        {
            host.close_browser(1);
        }
    }

    /// Hand the keyboard back to GPUI's view if the page has it.
    fn release_focus(&self) {
        let Some(window) = self.view.window() else {
            return;
        };
        let inside = window
            .firstResponder()
            .and_then(|r| r.downcast::<NSView>().ok())
            .is_some_and(|r| r.isDescendantOf(&self.view));
        if inside {
            window.makeFirstResponder(Some(&self.host));
        }
    }
}

/// One live browser view. Cloning it gives another handle to the same view; it is closed by
/// [`WebView::close`] or when the last handle is dropped. Main thread only.
#[derive(Clone)]
pub struct WebView {
    inner: Rc<Inner>,
}

impl std::fmt::Debug for WebView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebView")
            .field("closed", &self.inner.closed.get())
            .field("hidden", &self.inner.hidden.get())
            .finish_non_exhaustive()
    }
}

/// The page the view shows until the first load, so the automation script is in place before any real page.
const BLANK: &str = "about:blank";

impl WebView {
    /// A new view in `host`'s window, hidden until it is placed. Returns the view and the receiver of its
    /// [`Changes`].
    pub fn new(host: &WindowHost) -> Result<(WebView, Changes)> {
        if !available() {
            return Err(BrowserError::Unavailable(
                "Chromium is not installed in this build".into(),
            ));
        }
        let (changes, receiver) = mpsc::channel(0);
        let shared = Rc::new(Shared {
            status: RefCell::new(PageStatus::default()),
            changes: RefCell::new(changes),
            cdp: cdp::Cdp::default(),
            browser: RefCell::new(None),
            view: RefCell::new(None),
            ready: Cell::new(false),
            waiting: RefCell::new(None),
        });
        let window_info = WindowInfo {
            parent_view: Retained::as_ptr(&host.view).cast_mut().cast(),
            bounds: Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            hidden: 1,
            runtime_style: RuntimeStyle::ALLOY,
            ..Default::default()
        };
        let mut client = client::make(Rc::clone(&shared));
        let browser = browser_host_create_browser_sync(
            Some(&window_info),
            Some(&mut client),
            Some(&CefString::from(BLANK)),
            Some(&BrowserSettings::default()),
            None,
            None,
        )
        .ok_or_else(|| BrowserError::Unavailable("Chromium could not make a browser".into()))?;
        let browser_host = browser
            .host()
            .ok_or_else(|| BrowserError::Unavailable("the browser has no host".into()))?;
        let handle = browser_host.window_handle();
        // SAFETY: CEF hands back the NSView it made for the browser; retaining it keeps it valid.
        let view = unsafe { Retained::retain(handle.cast::<NSView>()) }
            .ok_or_else(|| BrowserError::Unavailable("the browser has no view".into()))?;
        let registration = client::observe_devtools(&browser_host, Rc::clone(&shared));
        *shared.browser.borrow_mut() = Some(browser);
        view.setHidden(true);
        *shared.view.borrow_mut() = Some(view.clone());
        let clicked_inside = Rc::new(Cell::new(false));
        let inner = Rc::new(Inner {
            shared,
            view,
            host: host.view.clone(),
            monitor: RefCell::new(None),
            closed: Cell::new(false),
            hidden: Cell::new(true),
            drawn: Cell::new(false),
            frame: Cell::new(None),
            clicked_inside,
            _devtools: RefCell::new(registration),
        });
        *inner.monitor.borrow_mut() = focus_monitor(&inner);
        let view = WebView { inner };
        view.install_automation();
        Ok((view, receiver))
    }

    /// Whether the view was closed.
    fn is_closed(&self) -> bool {
        self.inner.closed.get()
    }

    /// Closes the browser and takes its view off the window.
    pub fn close(&self) {
        self.inner.close();
    }

    /// Puts the view over `bounds` (GPUI window coordinates) and shows it, for this frame. Call it from the
    /// prepaint of the element that holds the pane's page area, every frame that element is drawn.
    pub fn place(&self, bounds: Bounds<Pixels>) {
        if self.is_closed() {
            return;
        }
        self.inner.drawn.set(true);
        self.set_frame(bounds);
        self.set_hidden(false);
    }

    /// Ends a frame: hides the view unless [`WebView::place`] was called since the last end. Call it once per
    /// frame after every pane was prepainted.
    pub fn end_frame(&self) {
        if !self.inner.drawn.replace(false) {
            self.set_hidden(true);
        }
    }

    fn set_frame(&self, bounds: Bounds<Pixels>) {
        let host = &self.inner.host;
        let wanted = host_frame(
            Frame {
                x: bounds.origin.x.to_f64(),
                y: bounds.origin.y.to_f64(),
                width: bounds.size.width.to_f64(),
                height: bounds.size.height.to_f64(),
            },
            host.bounds().size.height,
            host.isFlipped(),
        );
        if self.inner.frame.get() == Some(wanted) {
            return;
        }
        self.inner.frame.set(Some(wanted));
        self.inner.view.setFrame(NSRect::new(
            NSPoint::new(wanted.x, wanted.y),
            NSSize::new(wanted.width, wanted.height),
        ));
        if let Some(host) = self
            .inner
            .shared
            .browser
            .borrow()
            .as_ref()
            .and_then(|b| b.host())
        {
            host.was_resized();
        }
    }

    fn set_hidden(&self, hidden: bool) {
        if self.is_closed() || self.inner.hidden.get() == hidden {
            return;
        }
        if hidden {
            self.inner.release_focus();
        }
        self.inner.hidden.set(hidden);
        self.inner.view.setHidden(hidden);
        if let Some(host) = self
            .inner
            .shared
            .browser
            .borrow()
            .as_ref()
            .and_then(|b| b.host())
        {
            host.was_hidden(i32::from(hidden));
        }
    }

    /// Hands the keyboard back to GPUI if the page has it.
    pub fn release_focus(&self) {
        if !self.is_closed() {
            self.inner.release_focus();
        }
    }

    /// Whether the user's last click in the window landed on this page, so the page should have the keyboard.
    pub fn user_clicked_inside(&self) -> bool {
        self.inner.clicked_inside.get()
    }

    fn browser(&self) -> Result<Browser> {
        self.inner
            .shared
            .browser
            .borrow()
            .clone()
            .ok_or_else(|| BrowserError::Unavailable("the browser pane was closed".to_owned()))
    }

    /// Starts loading `url`. Fails for a URL the user's browsing may not open.
    pub fn load(&self, url: &str) -> Result<()> {
        // Local files are the app's own previews of a file the user clicked.
        app_may_open(url)?;
        let browser = self.browser()?;
        if !self.inner.shared.ready.get() {
            *self.inner.shared.waiting.borrow_mut() = Some(url.to_owned());
            return Ok(());
        }
        let frame = browser
            .main_frame()
            .ok_or_else(|| BrowserError::Unavailable("the page has no frame".to_owned()))?;
        frame.load_url(Some(&CefString::from(url)));
        self.inner.shared.status.borrow_mut().error = None;
        Ok(())
    }

    /// Reloads the page. Returns `false` when there is nothing to reload.
    pub fn reload(&self) -> bool {
        match self.browser() {
            Ok(browser) => {
                browser.reload();
                true
            }
            Err(_) => false,
        }
    }

    /// Goes back in the view's history, if it can.
    pub fn go_back(&self) {
        if let Ok(browser) = self.browser() {
            browser.go_back();
        }
    }

    /// Goes forward in the view's history, if it can.
    pub fn go_forward(&self) {
        if let Ok(browser) = self.browser() {
            browser.go_forward();
        }
    }

    /// Stops the load in progress.
    pub fn stop(&self) {
        if let Ok(browser) = self.browser() {
            browser.stop_load();
        }
    }

    /// The page's URL, `None` before anything was loaded.
    pub fn url(&self) -> Option<String> {
        self.inner
            .shared
            .status
            .borrow()
            .url
            .clone()
            .filter(|u| !u.is_empty() && u != BLANK)
    }

    /// Whether a load is in progress.
    pub fn is_loading(&self) -> bool {
        !self.is_closed() && self.inner.shared.status.borrow().loading
    }

    /// What the view shows now.
    pub fn status(&self) -> PageStatus {
        let mut status = self.inner.shared.status.borrow().clone();
        status.url = self.url();
        status
    }
}

/// Command shortcuts the page keeps for itself: editing and selection. Every other Command shortcut belongs to
/// the app (split, new tab, close, switch tab, palette…), whether or not the page has the keyboard.
fn page_owns_shortcut(key: &str) -> bool {
    matches!(key, "c" | "v" | "x" | "a" | "z" | "Z")
        || key
            .chars()
            .next()
            .is_some_and(|c| ('\u{F700}'..='\u{F8FF}').contains(&c) || c == '\u{7f}')
}

/// A local event monitor with two jobs:
/// * a click (the page is a native view, so GPUI never sees clicks in it) is noted, and the workspace is told, so
///   it can focus the pane the click was in; a click outside hands the keyboard back to GPUI's view if the page
///   had it;
/// * a Command shortcut typed while the page has the keyboard goes to the app instead of being swallowed by the
///   page, except the editing shortcuts in [`page_owns_shortcut`].
fn focus_monitor(inner: &Rc<Inner>) -> Option<Retained<AnyObject>> {
    let view = inner.view.clone();
    let host = inner.host.clone();
    let shared = Rc::clone(&inner.shared);
    let clicked_inside = Rc::clone(&inner.clicked_inside);
    let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a valid event for the duration of the call.
        let ev = unsafe { event.as_ref() };
        if let Some(mtm) = MainThreadMarker::new()
            && let Some(window) = view.window()
            && ev.window(mtm).is_some_and(|w| w == window)
        {
            let page_has_keys = window
                .firstResponder()
                .and_then(|r| r.downcast::<NSView>().ok())
                .is_some_and(|r| r.isDescendantOf(&view));
            if ev.r#type() == NSEventType::KeyDown {
                let command = ev.modifierFlags().contains(NSEventModifierFlags::Command);
                let key = ev
                    .charactersIgnoringModifiers()
                    .map(|k| k.to_string())
                    .unwrap_or_default();
                if page_has_keys && command && !page_owns_shortcut(&key) {
                    window.makeFirstResponder(Some(&host));
                }
                return event.as_ptr();
            }
            let point = view.convertPoint_fromView(ev.locationInWindow(), None);
            let bounds = view.bounds();
            let inside = !view.isHidden()
                && point.x >= bounds.origin.x
                && point.y >= bounds.origin.y
                && point.x <= bounds.origin.x + bounds.size.width
                && point.y <= bounds.origin.y + bounds.size.height;
            clicked_inside.set(inside);
            if inside {
                shared.changed();
            } else if page_has_keys {
                window.makeFirstResponder(Some(&host));
            }
        }
        event.as_ptr()
    });
    // SAFETY: installing a monitor on the main thread; AppKit copies the block.
    unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(
            NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::KeyDown,
            &handler,
        )
    }
}
