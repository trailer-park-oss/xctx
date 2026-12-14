//! The helper process Chromium starts for rendering, the GPU, plugins and alerts. The app bundle holds five
//! copies of this program, one in each `xctx Helper*.app`.

use cef::{args::Args, *};

fn main() {
    let args = Args::new();

    // Chromium's macOS sandbox is entered before anything else in a helper.
    let _sandbox = {
        let mut sandbox = cef::sandbox::Sandbox::new();
        sandbox.initialize(args.as_main_args());
        sandbox
    };
    let loader = library_loader::LibraryLoader::new(
        &std::env::current_exe().expect("the helper's path"),
        true,
    );
    assert!(loader.load(), "the Chromium framework could not be loaded");
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    execute_process(
        Some(args.as_main_args()),
        None::<&mut App>,
        std::ptr::null_mut(),
    );
    std::mem::forget(loader);
}
