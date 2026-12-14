//! Which browser engine the browser pane uses: Chromium with the `chromium` feature, WebKit otherwise. Both
//! offer the same view API.

#[cfg(feature = "chromium")]
pub(crate) use xctx_chromium::{WebView, WindowHost};
#[cfg(all(feature = "webkit", not(feature = "chromium")))]
pub(crate) use xctx_web_view::{WebView, WindowHost};

#[cfg(not(any(feature = "webkit", feature = "chromium")))]
compile_error!("enable a browser engine: the `webkit` or `chromium` feature");
