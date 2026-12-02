//! Errors returned by terminal sessions.

use std::io;

/// Why a terminal operation failed.
#[derive(Debug, thiserror::Error)]
pub enum TermError {
    /// Opening a pseudo-terminal pair failed.
    #[error("could not open a pseudo-terminal: {0}")]
    OpenPty(#[source] io::Error),
    /// Configuring the pseudo-terminal failed.
    #[error("could not configure the pseudo-terminal: {0}")]
    ConfigurePty(#[source] io::Error),
    /// The program could not be started (not found, not executable, bad working directory).
    #[error("could not start `{program}`: {source}")]
    Spawn {
        /// The program that was asked for.
        program: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// A background thread could not be started.
    #[error("could not start a terminal thread: {0}")]
    Thread(#[source] io::Error),
    /// Setting up the PTY reader's poller failed.
    #[error("could not watch the pseudo-terminal: {0}")]
    Poll(#[source] io::Error),
    /// Telling the kernel the new window size failed.
    #[error("could not resize the terminal: {0}")]
    Resize(#[source] io::Error),
    /// The session's writer has stopped because the program exited or the session shut down.
    #[error("the terminal session has closed")]
    Closed,
}
