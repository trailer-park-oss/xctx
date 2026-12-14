//! The parts of xctx that need no window: the app's name, the data directory with atomic file writes, and the
//! command [`palette`]'s matching.

#![warn(missing_docs)]

pub mod error;
pub mod palette;
pub mod store;

pub use error::{Error, Result};

/// The app's name, as shown in the window title and menu bar.
pub const APP_NAME: &str = "xctx";
