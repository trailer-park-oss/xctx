//! The one error type every fallible `xctx-core` operation returns.

use std::io;
use std::path::PathBuf;

/// A failure the app can show to the user. Each variant carries enough context to say what went wrong and where.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Reading or writing a file or directory failed.
    #[error("{path}: {source}")]
    Io {
        /// The file or directory involved.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },

    /// Neither `XCTX_DATA_DIR` nor `HOME` is set, so there is nowhere to keep the app's data.
    #[error("neither XCTX_DATA_DIR nor HOME is set")]
    NoDataDir,
}

/// The result type of every fallible `xctx-core` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Wrap an I/O error with the path it concerns.
pub(crate) fn io_error(path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> Error {
    let path = path.into();
    move |source| Error::Io { path, source }
}
