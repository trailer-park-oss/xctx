//! Starting Chromium inside an app whose `NSApplication` and event loop belong to GPUI.
//!
//! Chromium on macOS asks three things of the host: its framework is loaded from the app bundle; its
//! `NSApplication` answers `isHandlingSendEvent` / `setHandlingSendEvent:` (and sets the flag around
//! `sendEvent:`, so Chromium knows when it is inside event dispatch); and someone calls
//! `CefDoMessageLoopWork` regularly, here from a GPUI task ([`pump`]), since GPUI runs the loop.

use std::cell::Cell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use cef::*;
use cef::{args::Args, library_loader::LibraryLoader};
use objc2::ffi;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::sel;
use xctx_browser::{BrowserError, Result};

static LOADED: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);

/// Loads the Chromium framework from the app bundle. Call first thing in `main`, before anything else touches
/// Chromium. `false` when the app is not running from a bundle that holds the framework (a bare
/// `cargo run` binary): the caller should fall back to another engine.
pub fn load_framework() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    // The framework sits beside the executable in a bundle: `Contents/MacOS/xctx` and
    // `Contents/Frameworks/Chromium Embedded Framework.framework`. A bare `cargo run` binary has none.
    let framework = exe.parent().map(|dir| {
        dir.join("../Frameworks/Chromium Embedded Framework.framework/Chromium Embedded Framework")
    });
    if !framework.is_some_and(|f| f.exists()) {
        return false;
    }
    let loader = LibraryLoader::new(&exe, false);
    if !loader.load() {
        return false;
    }
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    // The framework stays loaded for the life of the process.
    std::mem::forget(loader);
    LOADED.store(true, Ordering::SeqCst);
    true
}

/// Whether [`load_framework`] succeeded.
pub fn available() -> bool {
    LOADED.load(Ordering::SeqCst)
}

thread_local! {
    static HANDLING_SEND_EVENT: Cell<bool> = const { Cell::new(false) };
}

extern "C" fn is_handling_send_event(_this: &AnyObject, _sel: Sel) -> Bool {
    Bool::new(HANDLING_SEND_EVENT.with(Cell::get))
}

extern "C" fn set_handling_send_event(_this: &AnyObject, _sel: Sel, value: Bool) {
    HANDLING_SEND_EVENT.with(|flag| flag.set(value.as_bool()));
}

/// The original `sendEvent:` of GPUI's application class, which ours wraps.
static ORIGINAL_SEND_EVENT: std::sync::OnceLock<Imp> = std::sync::OnceLock::new();

extern "C" fn send_event(this: &AnyObject, sel: Sel, event: *mut AnyObject) {
    let was = HANDLING_SEND_EVENT.with(Cell::get);
    HANDLING_SEND_EVENT.with(|flag| flag.set(true));
    if let Some(original) = ORIGINAL_SEND_EVENT.get() {
        // SAFETY: the stored implementation is `sendEvent:`'s, called with its own receiver and argument.
        let original: extern "C" fn(&AnyObject, Sel, *mut AnyObject) =
            unsafe { std::mem::transmute(*original) };
        original(this, sel, event);
    }
    HANDLING_SEND_EVENT.with(|flag| flag.set(was));
}

/// Teaches the running application's class the methods Chromium needs. GPUI registers its own
/// `NSApplication` subclass, so they are added to it at runtime.
fn adopt_application_protocol() -> Result<()> {
    let class: &AnyClass = AnyClass::get(c"GPUIApplication")
        .or_else(|| AnyClass::get(c"NSApplication"))
        .ok_or_else(|| BrowserError::Unavailable("the application class was not found".into()))?;
    let class_ptr = (class as *const AnyClass).cast_mut();
    // SAFETY: plain Objective-C runtime calls on a registered class: new selectors get implementations whose
    // types match their signatures, and `sendEvent:` is replaced by one that calls the original.
    unsafe {
        let add = |name: Sel, imp: Imp, types: &std::ffi::CStr| {
            ffi::class_addMethod(class_ptr, name, imp, types.as_ptr());
        };
        add(
            sel!(isHandlingSendEvent),
            std::mem::transmute::<extern "C" fn(&AnyObject, Sel) -> Bool, Imp>(
                is_handling_send_event,
            ),
            c"c@:",
        );
        add(
            sel!(setHandlingSendEvent:),
            std::mem::transmute::<extern "C" fn(&AnyObject, Sel, Bool), Imp>(
                set_handling_send_event,
            ),
            c"v@:c",
        );
        let method = ffi::class_getInstanceMethod(class_ptr, sel!(sendEvent:));
        if !method.is_null() {
            let original = ffi::method_setImplementation(
                method.cast_mut(),
                std::mem::transmute::<extern "C" fn(&AnyObject, Sel, *mut AnyObject), Imp>(
                    send_event,
                ),
            );
            if let Some(original) = original {
                let _ = ORIGINAL_SEND_EVENT.set(original);
            }
        }
    }
    Ok(())
}

static CONTEXT_READY: AtomicBool = AtomicBool::new(false);

wrap_browser_process_handler! {
    struct XctxBrowserProcess;

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            CONTEXT_READY.store(true, Ordering::SeqCst);
        }
    }
}

wrap_app! {
    struct XctxApp;

    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(XctxBrowserProcess::new())
        }

        fn on_before_command_line_processing(&self, _process_type: Option<&CefString>, command_line: Option<&mut cef::CommandLine>) {
            let Some(command_line) = command_line else { return };
            // Chromium would otherwise ask the user for Keychain access to encrypt its cookies.
            if std::env::var_os("XCTX_CHROMIUM_MOCK_KEYCHAIN").is_some() {
                command_line.append_switch(Some(&CefString::from("use-mock-keychain")));
            }
            command_line.append_switch(Some(&CefString::from("disable-features=Translate")));
        }
    }
}

/// Where the browser keeps its profile (cookies, local storage, cache).
fn profile_dir() -> PathBuf {
    let base = std::env::var_os("XCTX_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join("Library/Application Support/xctx"))
        });
    base.unwrap_or_else(std::env::temp_dir).join("chromium")
}

/// Starts Chromium in this process. Call once from the main thread, after GPUI has made its application (from
/// the launch callback). Does nothing when Chromium is not available.
pub fn start() -> Result<()> {
    if !available() || STARTED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    adopt_application_protocol()?;
    let args = Args::new();
    let mut app = XctxApp::new();
    // A helper is a separate program, so this is always the browser process.
    let _ = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    let profile = profile_dir();
    let _ = std::fs::create_dir_all(&profile);
    let settings = Settings {
        external_message_pump: 1,
        no_sandbox: 0,
        root_cache_path: CefString::from(profile.to_string_lossy().as_ref()),
        ..Default::default()
    };
    let ok = initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    if ok != 1 {
        STARTED.store(false, Ordering::SeqCst);
        return Err(BrowserError::Unavailable("Chromium failed to start".into()));
    }
    // Browsers can be made once the context is ready, which takes a few turns of the message loop.
    let started = std::time::Instant::now();
    while !CONTEXT_READY.load(Ordering::SeqCst) {
        cef::do_message_loop_work();
        if started.elapsed() > std::time::Duration::from_secs(10) {
            return Err(BrowserError::Unavailable(
                "Chromium did not finish starting".into(),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Ok(())
}

/// Lets Chromium run its pending work. Call every few milliseconds from the main thread.
pub fn pump() {
    if STARTED.load(Ordering::SeqCst) {
        cef::do_message_loop_work();
        crate::automation::poll_background();
    }
}

#[allow(dead_code)]
fn _keep(_: *mut c_void) {}
