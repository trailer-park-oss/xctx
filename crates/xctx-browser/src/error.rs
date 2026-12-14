//! The error type of the browser pane.

/// Everything that can go wrong opening a page in the live browser. Every variant's message is written to be
/// shown to the user as it is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BrowserError {
    /// The URL could not be parsed.
    #[error("{url:?} is not a valid URL: {reason}")]
    InvalidUrl {
        /// The URL as given.
        url: String,
        /// Why it was rejected.
        reason: String,
    },

    /// The URL's scheme is not one the user's browsing may load.
    #[error("only http and https pages can be opened, not {0}:")]
    UnsupportedScheme(String),

    /// The page could not be loaded.
    #[error("{url} could not be loaded: {reason}")]
    Navigation {
        /// The URL.
        url: String,
        /// WebKit's error text, for example `Could not connect to the server.`
        reason: String,
    },

    /// A script run in the page failed, or the page could not be read; the message is the page's own.
    #[error("{0}")]
    Script(String),

    /// The live browser could not be made, or it was closed (its pane was closed).
    #[error("the browser is not available: {0}")]
    Unavailable(String),
}

/// The result type of the browser pane's fallible operations.
pub type Result<T, E = BrowserError> = std::result::Result<T, E>;
