//! The browser pane's page rules, without a window: which pages the user's navigation may open
//! ([`user_may_open`]) in the live browser (`xctx-web-view`, a `WKWebView` in the browser pane), and the errors
//! the pane shows. Plain data and strings, tested without WebKit.

#![warn(missing_docs)]

pub mod cookie;
pub mod error;
pub mod policy;

pub use cookie::Cookie;
pub use error::{BrowserError, Result};
pub use policy::{app_may_open, is_local_file_url, user_may_open};
