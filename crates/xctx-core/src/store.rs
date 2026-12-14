//! Where the app keeps its data on disk, and the atomic write every file there goes through, so a crash never
//! leaves a half-written file.

use std::ffi::OsString;
#[cfg(test)]
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result, io_error};

/// The environment variable that moves the data directory, for tests and for running a second copy of the app.
pub const DATA_DIR_ENV: &str = "XCTX_DATA_DIR";

/// The data directory: `$XCTX_DATA_DIR` when set and non-empty, else `~/Library/Application Support/xctx`.
pub fn data_dir() -> Result<PathBuf> {
    resolve_data_dir(std::env::var_os(DATA_DIR_ENV), std::env::var_os("HOME"))
}

/// [`data_dir`] from explicit values of `XCTX_DATA_DIR` and `HOME`, so it can be decided without reading the
/// process environment.
pub fn resolve_data_dir(
    xctx_data_dir: Option<OsString>,
    home: Option<OsString>,
) -> Result<PathBuf> {
    if let Some(dir) = xctx_data_dir.filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = home.filter(|h| !h.is_empty()).ok_or(Error::NoDataDir)?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("xctx"))
}

/// Write `bytes` to `path` through a temporary file in the same directory and a rename, so readers see either the
/// old file or the new one. The parent directory must exist.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(io_error(parent))?;
    file.write_all(bytes).map_err(io_error(file.path()))?;
    file.as_file().sync_all().map_err(io_error(file.path()))?;
    file.persist(path).map_err(|e| io_error(path)(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_prefers_xctx_data_dir_then_home() {
        assert_eq!(
            resolve_data_dir(Some("/tmp/x".into()), Some("/Users/me".into())).ok(),
            Some(PathBuf::from("/tmp/x"))
        );
        assert_eq!(
            resolve_data_dir(Some("".into()), Some("/Users/me".into())).ok(),
            Some(PathBuf::from("/Users/me/Library/Application Support/xctx"))
        );
        assert!(matches!(
            resolve_data_dir(None, None),
            Err(Error::NoDataDir)
        ));
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_temp_files() -> Result<()> {
        let dir = tempfile::tempdir().map_err(io_error("tempdir"))?;
        let path = dir.path().join("a.json");
        write_atomic(&path, b"one")?;
        write_atomic(&path, b"two")?;
        assert_eq!(fs::read(&path).map_err(io_error(&path))?, b"two");
        let entries = fs::read_dir(dir.path())
            .map_err(io_error(dir.path()))?
            .count();
        assert_eq!(entries, 1);
        Ok(())
    }
}
