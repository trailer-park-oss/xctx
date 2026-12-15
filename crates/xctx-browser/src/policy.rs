//! Which pages the user's browsing in the pane may open.

use url::Url;

use crate::error::{BrowserError, Result};

/// The schemes the user's own navigation in the live browser may load: web pages, and the documents a page
/// makes itself.
const USER_SCHEMES: &[&str] = &["http", "https", "about", "data", "blob"];

/// Whether the user's own navigation in the live browser (typed, clicked, or started by the page) may load
/// `url`: any `http` or `https` page, and `about:`, `data:` and `blob:` documents. Other schemes (`file:`,
/// custom app schemes) are refused with why.
pub fn user_may_open(url: &str) -> Result<()> {
    let parsed = Url::parse(url.trim()).map_err(|e| BrowserError::InvalidUrl {
        url: url.to_owned(),
        reason: e.to_string(),
    })?;
    if USER_SCHEMES.contains(&parsed.scheme()) {
        Ok(())
    } else {
        Err(BrowserError::UnsupportedScheme(parsed.scheme().to_owned()))
    }
}

/// Whether `url` is a `file:` URL on this Mac (no host, or `localhost`).
pub fn is_local_file_url(url: &str) -> bool {
    Url::parse(url.trim()).is_ok_and(|parsed| {
        parsed.scheme() == "file"
            && matches!(parsed.host_str(), None | Some("") | Some("localhost"))
    })
}

/// Whether the app itself (not a page, nor the user's typing) may open `url` in the browser pane: anything
/// [`user_may_open`] allows, and local `file:` URLs, which the app opens to preview a file the user clicked.
pub fn app_may_open(url: &str) -> Result<()> {
    if is_local_file_url(url) {
        return Ok(());
    }
    user_may_open(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_may_open_local_files_but_not_remote_ones() {
        assert_eq!(app_may_open("file:///Users/me/shot.png"), Ok(()));
        assert_eq!(app_may_open("file://localhost/tmp/a%20b.svg"), Ok(()));
        assert_eq!(app_may_open("https://example.com/"), Ok(()));
        assert!(app_may_open("file://server/share/x.png").is_err());
        assert!(app_may_open("javascript:alert(1)").is_err());
        assert!(!is_local_file_url("https://example.com/"));
    }

    #[test]
    fn the_user_may_browse_any_web_page_but_not_other_schemes() {
        for url in [
            "https://www.google.com/",
            "http://example.com:8080/x",
            "http://localhost:3001/",
            "about:blank",
            "data:text/html,hi",
            "blob:http://localhost:3000/1234",
        ] {
            assert_eq!(user_may_open(url), Ok(()), "{url}");
        }
        assert_eq!(
            user_may_open("file:///etc/passwd"),
            Err(BrowserError::UnsupportedScheme("file".into()))
        );
        assert!(user_may_open("javascript:alert(1)").is_err());
        assert!(user_may_open("zoommtg://join").is_err());
        assert!(matches!(
            user_may_open("not a url"),
            Err(BrowserError::InvalidUrl { .. })
        ));
    }
}
