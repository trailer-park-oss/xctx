//! Reads the cookies of the browsers installed on this Mac, so the browser pane can start signed in
//! to the sites the user already uses.
//!
//! Chromium-family browsers (Chrome, Arc, Brave, Edge, Vivaldi) keep cookies in SQLite, encrypted with a key
//! macOS holds in the Keychain; asking for it makes macOS prompt the user. Firefox stores them in plain SQLite.
//! Safari uses its own binary format in a protected folder, which needs Full Disk Access.
//!
//! Only cookies are read, never passwords, history or bookmarks. Values are credentials: nothing here logs or
//! prints them.

#![warn(missing_docs)]

mod chromium;
mod firefox;
mod safari;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub use xctx_browser::Cookie;

/// Why a browser's cookies could not be read.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// macOS blocked the read until the app is given Full Disk Access.
    #[error("needs Full Disk Access (System Settings → Privacy & Security)")]
    DiskAccess,
    /// The Keychain item that protects the cookies was not shared.
    #[error("Keychain access was not allowed")]
    Keychain,
    /// The cookie store is not in a format this understands.
    #[error("unrecognised cookie file ({0})")]
    Format(&'static str),
    /// A file could not be read.
    #[error("could not read its cookies: {0}")]
    Io(String),
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::PermissionDenied => Self::DiskAccess,
            _ => Self::Io(error.to_string()),
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// A browser's cookie store found on this Mac.
#[derive(Debug, Clone)]
pub struct Source {
    /// The browser's name, for messages.
    pub name: String,
    kind: Kind,
}

#[derive(Debug, Clone)]
enum Kind {
    Chromium(chromium::Store),
    Firefox(PathBuf),
    Safari(PathBuf),
}

/// The browsers with cookies under `home`.
pub fn detect(home: &Path) -> Vec<Source> {
    let mut found: Vec<Source> = chromium::detect(home)
        .into_iter()
        .map(|(name, store)| Source {
            name,
            kind: Kind::Chromium(store),
        })
        .collect();
    if let Some(path) = firefox::detect(home) {
        found.push(Source {
            name: "Firefox".into(),
            kind: Kind::Firefox(path),
        });
    }
    if let Some(path) = safari::detect(home) {
        found.push(Source {
            name: "Safari".into(),
            kind: Kind::Safari(path),
        });
    }
    found
}

/// Every cookie in `source`. May make macOS ask the user for Keychain access.
pub fn read(source: &Source) -> Result<Vec<Cookie>, Error> {
    match &source.kind {
        Kind::Chromium(store) => chromium::read(store),
        Kind::Firefox(path) => firefox::read(path),
        Kind::Safari(path) => safari::read(path),
    }
}

/// What importing from every browser found.
#[derive(Debug, Default)]
pub struct Report {
    /// The cookies to load: unexpired, one per domain, name and path.
    pub cookies: Vec<Cookie>,
    /// Each browser that was read, with how many unexpired cookies it had.
    pub imported: Vec<(String, usize)>,
    /// Each browser that could not be read, with the reason.
    pub skipped: Vec<(String, String)>,
}

/// Read every browser under `home`. `now` is Unix seconds; cookies already expired are dropped, and when
/// two browsers hold the same cookie the one that lasts longer wins.
pub fn import_all(home: &Path, now: i64) -> Report {
    let mut report = Report::default();
    let mut best: HashMap<(String, String, String), Cookie> = HashMap::new();
    for source in detect(home) {
        match read(&source) {
            Ok(cookies) => {
                let live: Vec<Cookie> =
                    cookies.into_iter().filter(|c| !c.expired_at(now)).collect();
                report.imported.push((source.name.clone(), live.len()));
                for cookie in live {
                    let key = (
                        cookie.domain.clone(),
                        cookie.name.clone(),
                        cookie.path.clone(),
                    );
                    // A session cookie (no expiry) loses to any dated one.
                    let lasts = |c: &Cookie| c.expires.unwrap_or(i64::MIN);
                    if best.get(&key).is_none_or(|old| lasts(&cookie) > lasts(old)) {
                        best.insert(key, cookie);
                    }
                }
            }
            Err(error) => report.skipped.push((source.name, error.to_string())),
        }
    }
    report.cookies = best.into_values().collect();
    report
}

/// A temporary copy of a SQLite database and its write-ahead log, opened read-only: the browser may be
/// running and hold the original locked.
pub(crate) struct DbCopy {
    pub(crate) conn: rusqlite::Connection,
    _dir: tempfile::TempDir,
}

pub(crate) fn open_copy(db: &Path) -> Result<DbCopy, Error> {
    let dir = tempfile::tempdir()?;
    let name = db.file_name().ok_or(Error::Format("no file name"))?;
    let target = dir.path().join(name);
    std::fs::copy(db, &target)?;
    for suffix in ["-wal", "-shm"] {
        let mut from = db.as_os_str().to_owned();
        from.push(suffix);
        let mut to = target.as_os_str().to_owned();
        to.push(suffix);
        let _ = std::fs::copy(from, to);
    }
    let conn = rusqlite::Connection::open_with_flags(
        &target,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    Ok(DbCopy { conn, _dir: dir })
}
