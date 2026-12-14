//! Firefox: plain SQLite in the profile folder.

use std::path::{Path, PathBuf};

use xctx_browser::Cookie;

use crate::{Error, open_copy};

/// The cookie database of the most recently used profile.
pub(crate) fn detect(home: &Path) -> Option<PathBuf> {
    let profiles = home.join("Library/Application Support/Firefox/Profiles");
    std::fs::read_dir(profiles)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join("cookies.sqlite"))
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .max()
        .map(|(_, path)| path)
}

pub(crate) fn read(db: &Path) -> Result<Vec<Cookie>, Error> {
    let copy = open_copy(db)?;
    let mut statement = copy
        .conn
        .prepare("SELECT host, name, value, path, expiry, isSecure, isHttpOnly FROM moz_cookies")?;
    let rows = statement.query_map([], |row| {
        let expiry: i64 = row.get(4)?;
        Ok(Cookie {
            domain: row.get(0)?,
            name: row.get(1)?,
            value: row.get(2)?,
            path: row.get(3)?,
            // Newer versions store milliseconds.
            expires: (expiry > 0).then_some(if expiry > 100_000_000_000 {
                expiry / 1000
            } else {
                expiry
            }),
            secure: row.get::<_, i64>(5)? != 0,
            http_only: row.get::<_, i64>(6)? != 0,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}
