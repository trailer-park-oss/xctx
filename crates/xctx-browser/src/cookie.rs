//! A browser cookie as the importer reads it and the web view loads it. Plain data.

use std::fmt;

/// One cookie from another browser, ready to load into the browser pane's store.
#[derive(Clone, PartialEq, Eq)]
pub struct Cookie {
    /// The host it belongs to, as stored: `github.com`, or `.github.com` for all subdomains.
    pub domain: String,
    /// Its name.
    pub name: String,
    /// Its value; a session token or similar, so it is never shown or logged.
    pub value: String,
    /// The path it applies to.
    pub path: String,
    /// Only sent over HTTPS.
    pub secure: bool,
    /// Hidden from page scripts.
    pub http_only: bool,
    /// Seconds since the Unix epoch when it expires; `None` for a session cookie.
    pub expires: Option<i64>,
}

impl Cookie {
    /// Whether it has already expired at `now` (Unix seconds).
    pub fn expired_at(&self, now: i64) -> bool {
        self.expires.is_some_and(|at| at <= now)
    }

    /// What identifies it: a cookie with the same key replaces another.
    pub fn key(&self) -> (&str, &str, &str) {
        (&self.domain, &self.name, &self.path)
    }
}

// The value is a credential, so `Debug` leaves it out.
impl fmt::Debug for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cookie")
            .field("domain", &self.domain)
            .field("name", &self.name)
            .field("path", &self.path)
            .field("value", &"<hidden>")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::Cookie;

    fn cookie(expires: Option<i64>) -> Cookie {
        Cookie {
            domain: ".example.com".into(),
            name: "sid".into(),
            value: "secret-token".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            expires,
        }
    }

    #[test]
    fn expiry_and_debug_output() {
        assert!(cookie(Some(100)).expired_at(100));
        assert!(!cookie(Some(101)).expired_at(100));
        assert!(!cookie(None).expired_at(i64::MAX));
        assert!(!format!("{:?}", cookie(None)).contains("secret-token"));
    }
}
