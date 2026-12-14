//! Chrome, Arc, Brave, Edge, Vivaldi and Chromium: SQLite cookies, values encrypted with AES-128-CBC under a
//! key derived from a password in the macOS Keychain.

use std::path::{Path, PathBuf};
use std::process::Command;

use aes::Aes128;
use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use xctx_browser::Cookie;

use crate::{Error, open_copy};

/// `(name, folder under Application Support, Keychain item, Keychain account)`.
const BROWSERS: &[(&str, &str, &str, &str)] = &[
    (
        "Google Chrome",
        "Google/Chrome",
        "Chrome Safe Storage",
        "Chrome",
    ),
    ("Arc", "Arc/User Data", "Arc Safe Storage", "Arc"),
    (
        "Brave",
        "BraveSoftware/Brave-Browser",
        "Brave Safe Storage",
        "Brave",
    ),
    (
        "Microsoft Edge",
        "Microsoft Edge",
        "Microsoft Edge Safe Storage",
        "Microsoft Edge",
    ),
    ("Vivaldi", "Vivaldi", "Vivaldi Safe Storage", "Vivaldi"),
    ("Chromium", "Chromium", "Chromium Safe Storage", "Chromium"),
];

/// Where one browser's cookies are, and which Keychain item unlocks them.
#[derive(Debug, Clone)]
pub(crate) struct Store {
    db: PathBuf,
    service: &'static str,
    account: &'static str,
}

/// The cookie database of each installed Chromium-family browser's most recently used profile.
pub(crate) fn detect(home: &Path) -> Vec<(String, Store)> {
    let support = home.join("Library/Application Support");
    BROWSERS
        .iter()
        .filter_map(|&(name, dir, service, account)| {
            let base = support.join(dir);
            let profile = last_used_profile(&base);
            // Newer versions keep the file under `Network/`.
            let db = ["Network/Cookies", "Cookies"]
                .iter()
                .map(|rel| base.join(&profile).join(rel))
                .find(|path| path.is_file())?;
            Some((
                name.to_owned(),
                Store {
                    db,
                    service,
                    account,
                },
            ))
        })
        .collect()
}

/// The profile folder the browser used last (`Default`, `Profile 2`, …), from its `Local State`.
fn last_used_profile(base: &Path) -> String {
    std::fs::read_to_string(base.join("Local State"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|state| state["profile"]["last_used"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "Default".to_owned())
}

pub(crate) fn read(store: &Store) -> Result<Vec<Cookie>, Error> {
    let key = derive_key(&keychain_password(store.service, store.account)?);
    let copy = open_copy(&store.db)?;
    let conn = &copy.conn;
    // From version 24 the plaintext starts with a 32-byte hash of the host, which is not part of the value.
    let version: i64 = conn
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |row| {
            row.get::<_, String>(0)
        })
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut statement = conn.prepare(
        "SELECT host_key, name, value, encrypted_value, path, expires_utc, is_secure, is_httponly FROM cookies",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Vec<u8>>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, i64>(6)? != 0,
            row.get::<_, i64>(7)? != 0,
        ))
    })?;
    let mut cookies = Vec::new();
    for row in rows {
        let (domain, name, plain, encrypted, path, expires_utc, secure, http_only) = row?;
        let value = if encrypted.is_empty() {
            plain
        } else {
            // A value that will not decrypt is skipped rather than failing the whole browser.
            match decrypt(&key, &encrypted, version >= 24) {
                Some(value) => value,
                None => continue,
            }
        };
        cookies.push(Cookie {
            domain,
            name,
            value,
            path,
            secure,
            http_only,
            expires: chrome_time(expires_utc),
        });
    }
    Ok(cookies)
}

/// Microseconds since 1601 to Unix seconds; `0` marks a session cookie.
fn chrome_time(micros: i64) -> Option<i64> {
    (micros > 0).then(|| micros / 1_000_000 - 11_644_473_600)
}

/// The Keychain password for the browser. macOS asks the user before handing it over.
fn keychain_password(service: &str, account: &str) -> Result<String, Error> {
    let output = Command::new("security")
        .args(["find-generic-password", "-w", "-s", service, "-a", account])
        .output()?;
    if !output.status.success() {
        return Err(Error::Keychain);
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_owned())
}

fn derive_key(password: &str) -> [u8; 16] {
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), b"saltysalt", 1003, &mut key);
    key
}

/// `v10`/`v11` + AES-128-CBC with a fixed IV of 16 spaces, PKCS#7 padded.
fn decrypt(key: &[u8; 16], blob: &[u8], has_host_hash: bool) -> Option<String> {
    let body = blob
        .strip_prefix(b"v10")
        .or_else(|| blob.strip_prefix(b"v11"))?;
    let iv = [b' '; 16];
    let plain = cbc::Decryptor::<Aes128>::new(key.into(), &iv.into())
        .decrypt_padded_vec_mut::<Pkcs7>(body)
        .ok()?;
    let value = if has_host_hash {
        plain.get(32..)?
    } else {
        &plain[..]
    };
    String::from_utf8(value.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::{chrome_time, decrypt, derive_key};
    use aes::Aes128;
    use cbc::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};

    fn encrypt(key: &[u8; 16], plain: &[u8]) -> Vec<u8> {
        let iv = [b' '; 16];
        let mut out = b"v10".to_vec();
        out.extend(
            cbc::Encryptor::<Aes128>::new(key.into(), &iv.into())
                .encrypt_padded_vec_mut::<Pkcs7>(plain),
        );
        out
    }

    #[test]
    fn values_round_trip_with_and_without_the_host_hash() {
        let key = derive_key("a keychain password");
        assert_eq!(
            decrypt(&key, &encrypt(&key, b"token-123"), false).as_deref(),
            Some("token-123")
        );
        let mut hashed = vec![7u8; 32];
        hashed.extend_from_slice(b"token-123");
        assert_eq!(
            decrypt(&key, &encrypt(&key, &hashed), true).as_deref(),
            Some("token-123")
        );
    }

    #[test]
    fn wrong_keys_and_unknown_formats_are_skipped_not_guessed() {
        let key = derive_key("right");
        let wrong = derive_key("wrong");
        // A wrong key almost always fails the padding check; if it slips through it is not valid text.
        assert_ne!(
            decrypt(&wrong, &encrypt(&key, b"token-123"), false).as_deref(),
            Some("token-123")
        );
        assert!(decrypt(&key, b"v20whatever", false).is_none());
        assert!(decrypt(&key, b"", false).is_none());
    }

    #[test]
    fn chrome_timestamps_become_unix_seconds() {
        assert_eq!(chrome_time(0), None);
        assert_eq!(
            chrome_time((11_644_473_600 + 1_700_000_000) * 1_000_000),
            Some(1_700_000_000)
        );
    }
}
