//! A live `WKWebView` inside a GPUI window: the browser pane shows it and the user browses in it.
//!
//! The view is a subview of GPUI's native `NSView` ([`WindowHost`]), so it draws above GPUI's Metal layer: the
//! app places it over the pane every frame it draws the pane ([`WebView::place`]) and hides it on every frame it
//! does not ([`WebView::end_frame`]). Web Inspector is on (right-click → Inspect Element, macOS 13.3 and
//! later). Every view shares the app's persistent website data store, so a site the user signed in to stays
//! signed in across panes and launches, and cookies imported from another browser
//! ([`WindowHost::load_cookies`]) apply to all of them.
//!
//! A navigation delegate lets the user go to any web page ([`xctx_browser::user_may_open`]; other schemes are
//! refused, and why is kept as the view's error) and records why a load failed. Everything runs on the main
//! thread and nothing blocks. Changes the pane should redraw for are signalled on the [`Changes`] receiver made
//! with the view.

#![warn(missing_docs)]

mod automation;
mod cookies;
mod geometry;

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;

use block2::{DynBlock, RcBlock};
use futures::channel::mpsc;
use gpui::{Bounds, Pixels};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSView};
use objc2_foundation::{NSError, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest};
use objc2_web_kit::{
    WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use xctx_browser::{BrowserError, Result, is_local_file_url, user_may_open};

use geometry::{Frame, host_frame};

/// `NSURLErrorCancelled`: a load stopped because another one replaced it.
const URL_ERROR_CANCELLED: isize = -999;

/// A signal, sent (coalesced) whenever what a view shows changed: a load started, committed, finished or
/// failed. Redraw the pane when one arrives.
pub type Changes = mpsc::Receiver<()>;

/// GPUI's native view of a window, which the browser views are added to. Keep one per window; it is cheap to
/// clone.
#[derive(Clone)]
pub struct WindowHost {
    view: Retained<NSView>,
    mtm: MainThreadMarker,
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
        let mtm = MainThreadMarker::new().ok_or_else(|| unavailable("not on the main thread"))?;
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|e| BrowserError::Unavailable(format!("no window handle: {e}")))?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Err(unavailable("the window is not an AppKit window"));
        };
        // SAFETY: the handle's `ns_view` is the window's live NSView; retaining it keeps it valid for as long
        // as the host is kept.
        let view = unsafe { Retained::retain(appkit.ns_view.as_ptr().cast::<NSView>()) }
            .ok_or_else(|| unavailable("the window has no view"))?;
        Ok(WindowHost { view, mtm })
    }
}

/// What a view shows now, read from WebKit.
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

/// What the delegate keeps, shared with the view.
struct State {
    /// Why the last load failed or was refused, until the next one starts.
    error: Option<String>,
    /// Whether the app opened a local file in the view ([`WebView::load`] on a `file:` URL), so WebKit's
    /// navigation to it is let through. A page never gets there itself.
    local_file: bool,
    changes: mpsc::Sender<()>,
}

impl State {
    fn changed(&mut self) {
        // A full channel already holds a signal: the receiver redraws once for both.
        let _ = self.changes.try_send(());
    }
}

struct DelegateIvars {
    state: Rc<RefCell<State>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the delegate implements no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "XctxWebViewDelegate"]
    #[ivars = DelegateIvars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_action(
            &self,
            web_view: &WKWebView,
            action: &WKNavigationAction,
            decision: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: plain property reads of the action WebKit passed in.
            let (request, target) = unsafe { (action.request(), action.targetFrame()) };
            let url = request_url(&request);
            // SAFETY: as above.
            let main_frame = target.as_ref().is_none_or(|t| unsafe { t.isMainFrame() });
            if !main_frame {
                decision.call((WKNavigationActionPolicy::Allow,));
                return;
            }
            let app_file = is_local_file_url(&url) && self.ivars().state.borrow().local_file;
            if let Err(why) = user_may_open(&url)
                && !app_file
            {
                let mut state = self.ivars().state.borrow_mut();
                state.error = Some(format!("{url} was not opened: {why}"));
                state.changed();
                decision.call((WKNavigationActionPolicy::Cancel,));
                return;
            }
            if target.is_none() {
                // A link or script asking for a new window opens in this view instead.
                decision.call((WKNavigationActionPolicy::Cancel,));
                // SAFETY: loading a request in the view the delegate belongs to, on the main thread.
                let _ = unsafe { web_view.loadRequest(&request) };
                return;
            }
            decision.call((WKNavigationActionPolicy::Allow,));
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        fn did_start(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            let mut state = self.ivars().state.borrow_mut();
            state.error = None;
            state.changed();
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        fn did_commit(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.ivars().state.borrow_mut().changed();
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _web_view: &WKWebView, _navigation: Option<&WKNavigation>) {
            self.ivars().state.borrow_mut().changed();
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            self.failed(web_view, error);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn did_fail(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            self.failed(web_view, error);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn did_terminate(&self, _web_view: &WKWebView) {
            let mut state = self.ivars().state.borrow_mut();
            state.error = Some("the page's process stopped; reload it".to_owned());
            state.changed();
        }
    }
);

impl Delegate {
    fn new(mtm: MainThreadMarker, state: Rc<RefCell<State>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { state });
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }

    fn failed(&self, web_view: &WKWebView, error: &NSError) {
        let mut state = self.ivars().state.borrow_mut();
        if error.code() == URL_ERROR_CANCELLED && error.domain().to_string() == "NSURLErrorDomain" {
            // Replaced by another load (a redirect by script, a click, Stop): wait for that one.
            // SAFETY: a property read on the main thread.
            if !unsafe { web_view.isLoading() } {
                state.changed();
            }
            return;
        }
        let url = failing_url(error)
            .or_else(|| {
                // SAFETY: a property read on the main thread.
                unsafe { web_view.URL() }.map(|u| url_string(&u))
            })
            .unwrap_or_default();
        let reason = error.localizedDescription().to_string();
        state.error = Some(BrowserError::Navigation { url, reason }.to_string());
        state.changed();
    }
}

fn url_string(url: &NSURL) -> String {
    url.absoluteString()
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn request_url(request: &NSURLRequest) -> String {
    request.URL().map(|u| url_string(&u)).unwrap_or_default()
}

/// The URL a load failed on, from the error's user info (`NSErrorFailingURLKey`, an `NSURL`, or the
/// string form).
fn failing_url(error: &NSError) -> Option<String> {
    let info = error.userInfo();
    if let Some(url) = info.objectForKey(&NSString::from_str("NSErrorFailingURLKey"))
        && let Some(url) = url.downcast_ref::<NSURL>()
    {
        return Some(url_string(url));
    }
    let value = info.objectForKey(&NSString::from_str("NSErrorFailingURLStringKey"))?;
    value.downcast_ref::<NSString>().map(|s| s.to_string())
}

struct Inner {
    view: Retained<WKWebView>,
    host: Retained<NSView>,
    /// WebKit holds its navigation delegate weakly: this keeps it alive for as long as the view.
    _delegate: Retained<Delegate>,
    state: Rc<RefCell<State>>,
    monitor: RefCell<Option<Retained<AnyObject>>>,
    closed: Cell<bool>,
    hidden: Cell<bool>,
    drawn: Cell<bool>,
    frame: Cell<Option<Frame>>,
    /// Whether the user's last click in the window landed on the page (shared with the focus monitor).
    clicked_inside: Rc<Cell<bool>>,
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
        // SAFETY: AppKit and WebKit calls on the main thread (the view is MainThreadOnly).
        unsafe {
            self.view.stopLoading();
            self.view.setNavigationDelegate(None);
        }
        self.view.removeFromSuperview();
    }

    /// Hand the keyboard back to GPUI's view if the web view has it.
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

/// One live browser view. Cloning it gives another handle to the same view; it is closed (taken off the
/// window, its loads stopped) by [`WebView::close`] or when the last handle is dropped. Main thread only.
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

impl WebView {
    /// A new view in `host`'s window, hidden until it is placed, with Web Inspector on, the shared
    /// persistent data store and the navigation delegate. Returns the view and the
    /// receiver of its [`Changes`].
    pub fn new(host: &WindowHost) -> Result<(WebView, Changes)> {
        let mtm = host.mtm;
        let (changes, receiver) = mpsc::channel(0);
        let state = Rc::new(RefCell::new(State {
            error: None,
            local_file: false,
            changes,
        }));
        let delegate = Delegate::new(mtm, Rc::clone(&state));
        // SAFETY: WebKit and AppKit calls on the main thread (`mtm`), with objects made here.
        let view = unsafe {
            let configuration = WKWebViewConfiguration::new(mtm);
            configuration.setWebsiteDataStore(&WKWebsiteDataStore::defaultDataStore(mtm));
            automation::install(&configuration, mtm);
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0));
            let view = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(mtm),
                frame,
                &configuration,
            );
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view.setAllowsBackForwardNavigationGestures(true);
            // Web Inspector (right-click → Inspect Element) needs macOS 13.3 or later.
            if view.respondsToSelector(sel!(setInspectable:)) {
                view.setInspectable(true);
            }
            view
        };
        view.setHidden(true);
        host.view.addSubview(&view);
        let inner = Rc::new(Inner {
            view,
            host: host.view.clone(),
            _delegate: delegate,
            state,
            monitor: RefCell::new(None),
            closed: Cell::new(false),
            hidden: Cell::new(true),
            drawn: Cell::new(false),
            frame: Cell::new(None),
            clicked_inside: Rc::new(Cell::new(false)),
        });
        *inner.monitor.borrow_mut() = focus_monitor(&inner);
        Ok((WebView { inner }, receiver))
    }

    /// Whether the view was closed.
    fn is_closed(&self) -> bool {
        self.inner.closed.get()
    }

    /// Takes the view off its window and stops it. Every handle sees it closed; waiting futures fail.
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
    /// frame after every pane was prepainted (from the paint of an element drawn after them).
    pub fn end_frame(&self) {
        if !self.inner.drawn.replace(false) {
            self.set_hidden(true);
        }
    }

    /// Moves the view over `bounds`, given in GPUI window coordinates (logical pixels, top-left origin).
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
    }

    /// Shows or hides the view. Hiding it hands the keyboard back to GPUI if the page had it.
    fn set_hidden(&self, hidden: bool) {
        if self.is_closed() || self.inner.hidden.get() == hidden {
            return;
        }
        if hidden {
            self.inner.release_focus();
        }
        self.inner.hidden.set(hidden);
        self.inner.view.setHidden(hidden);
    }

    /// Hands the keyboard back to GPUI if the page has it, such as after a page focused one of its own inputs
    /// while it loaded. Does nothing when the page does not have the keyboard.
    pub fn release_focus(&self) {
        if !self.is_closed() {
            self.inner.release_focus();
        }
    }

    /// Whether the user's last click in the window landed on this page, so the page should have the keyboard.
    /// A page that focuses its own input without a click (an autofocused search box) should not keep it: hand it
    /// back with [`WebView::release_focus`].
    pub fn user_clicked_inside(&self) -> bool {
        self.inner.clicked_inside.get()
    }

    /// Starts loading `url`. Fails for a URL that is not valid or that the user's browsing may not open
    /// ([`xctx_browser::user_may_open`]); a local `file:` URL, which only the app asks for, is read with access to
    /// its folder.
    pub fn load(&self, url: &str) -> Result<()> {
        self.check_open()?;
        let invalid = || BrowserError::InvalidUrl {
            url: url.to_owned(),
            reason: "WebKit cannot read it".to_owned(),
        };
        // A local file the app shows (a preview of an image the user clicked): WebKit reads it, and the files
        // beside it, only through `loadFileURL`.
        if is_local_file_url(url) {
            let ns_url = NSURL::URLWithString(&NSString::from_str(url)).ok_or_else(invalid)?;
            let folder = ns_url
                .URLByDeletingLastPathComponent()
                .ok_or_else(invalid)?;
            self.inner.state.borrow_mut().local_file = true;
            // SAFETY: a WebKit call on the main thread.
            let _ = unsafe {
                self.inner
                    .view
                    .loadFileURL_allowingReadAccessToURL(&ns_url, &folder)
            };
            return Ok(());
        }
        user_may_open(url)?;
        self.inner.state.borrow_mut().local_file = false;
        let ns_url = NSURL::URLWithString(&NSString::from_str(url)).ok_or_else(invalid)?;
        let request = NSURLRequest::requestWithURL(&ns_url);
        // SAFETY: a WebKit call on the main thread.
        let _ = unsafe { self.inner.view.loadRequest(&request) };
        Ok(())
    }

    /// Reloads the page. Returns `false` when there is nothing to reload.
    pub fn reload(&self) -> bool {
        // SAFETY: WebKit calls on the main thread.
        !self.is_closed() && unsafe { self.inner.view.reload() }.is_some()
    }

    /// Goes back in the view's history, if it can.
    pub fn go_back(&self) {
        if !self.is_closed() {
            // SAFETY: a WebKit call on the main thread.
            let _ = unsafe { self.inner.view.goBack() };
        }
    }

    /// Goes forward in the view's history, if it can.
    pub fn go_forward(&self) {
        if !self.is_closed() {
            // SAFETY: a WebKit call on the main thread.
            let _ = unsafe { self.inner.view.goForward() };
        }
    }

    /// Stops the load in progress.
    pub fn stop(&self) {
        if !self.is_closed() {
            // SAFETY: a WebKit call on the main thread.
            unsafe { self.inner.view.stopLoading() };
        }
    }

    /// The page's URL, `None` before anything was loaded.
    pub fn url(&self) -> Option<String> {
        // SAFETY: a WebKit property read on the main thread.
        unsafe { self.inner.view.URL() }
            .map(|u| url_string(&u))
            .filter(|u| !u.is_empty())
    }

    /// Whether a load is in progress.
    pub fn is_loading(&self) -> bool {
        // SAFETY: a WebKit property read on the main thread.
        !self.is_closed() && unsafe { self.inner.view.isLoading() }
    }

    /// What the view shows now.
    pub fn status(&self) -> PageStatus {
        let view = &self.inner.view;
        // SAFETY: WebKit property reads on the main thread.
        unsafe {
            PageStatus {
                url: self.url(),
                title: view
                    .title()
                    .map(|t| t.to_string())
                    .filter(|t| !t.trim().is_empty()),
                loading: self.is_loading(),
                progress: view.estimatedProgress(),
                can_go_back: view.canGoBack(),
                can_go_forward: view.canGoForward(),
                error: self.inner.state.borrow().error.clone(),
            }
        }
    }

    fn check_open(&self) -> Result<()> {
        if self.is_closed() {
            Err(BrowserError::Unavailable(
                "the browser pane was closed".to_owned(),
            ))
        } else {
            Ok(())
        }
    }
}

/// Command shortcuts the page keeps for itself: editing and selection. Every other Command shortcut belongs to
/// the app (split, new tab, close, switch tab, palette…), whether or not the page has the keyboard.
fn page_owns_shortcut(key: &str) -> bool {
    matches!(key, "c" | "v" | "x" | "a" | "z" | "Z")
        // Arrows, Delete and the like arrive as private-use characters.
        || key.chars().next().is_some_and(|c| ('\u{F700}'..='\u{F8FF}').contains(&c) || c == '\u{7f}')
}

/// A local event monitor with two jobs:
/// * a click (the page is a native view, so GPUI never sees clicks in it) is noted, and the workspace is told, so
///   it can focus the pane the click was in; a click outside hands the keyboard back to GPUI's view if the page
///   had it (GPUI's view does not take first responder on its own);
/// * a Command shortcut typed while the page has the keyboard goes to the app instead of being swallowed by the
///   page, except the editing shortcuts in [`page_owns_shortcut`].
fn focus_monitor(inner: &Rc<Inner>) -> Option<Retained<AnyObject>> {
    let view = inner.view.clone();
    let host = inner.host.clone();
    let state = Rc::clone(&inner.state);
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
                // Wake the pane so it can take the focus the click gave the page.
                state.borrow_mut().changed();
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

#[cfg(test)]
mod tests {
    use super::page_owns_shortcut;

    #[test]
    fn the_page_keeps_editing_shortcuts_and_the_app_gets_the_rest() {
        for key in ["c", "v", "x", "a", "z", "Z", "\u{F702}", "\u{7f}"] {
            assert!(page_owns_shortcut(key), "{key:?}");
        }
        for key in ["d", "D", "t", "w", "k", "r", "l", "1", "9", "\\"] {
            assert!(!page_owns_shortcut(key), "{key:?}");
        }
    }
}
