//! Loading cookies from another browser into the store the browser panes share.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSDate, NSDictionary, NSHTTPCookie, NSString};
use objc2_web_kit::WKWebsiteDataStore;
use xctx_browser::Cookie;

use crate::WindowHost;

/// How long a session cookie from another browser is kept. A browser keeps those until it quits (and often
/// restores them), but this app would otherwise drop the user's sign-ins at every launch.
const SESSION_KEEP_SECS: i64 = 7 * 24 * 3600;

impl WindowHost {
    /// Load `cookies` into the store every browser pane uses; pages loaded afterwards send them. `now` is
    /// Unix seconds, the base for session cookies' expiry. Returns how many the system accepted.
    pub fn load_cookies(&self, cookies: &[Cookie], now: i64) -> usize {
        // SAFETY: WebKit calls on the main thread (`self.mtm`) with objects made here.
        let store = unsafe { WKWebsiteDataStore::defaultDataStore(self.mtm).httpCookieStore() };
        let mut accepted = 0;
        for cookie in cookies {
            if let Some(native) = native_cookie(cookie, now) {
                // SAFETY: as above; no completion handler, the store applies it in order.
                unsafe { store.setCookie_completionHandler(&native, None) };
                accepted += 1;
            }
        }
        accepted
    }
}

/// The system's cookie for `cookie`, or `None` if it rejects the properties.
fn native_cookie(cookie: &Cookie, now: i64) -> Option<Retained<NSHTTPCookie>> {
    let expires = cookie.expires.unwrap_or(now + SESSION_KEEP_SECS) as f64;
    let mut pairs: Vec<(&str, Retained<AnyObject>)> = vec![
        ("Name", any(NSString::from_str(&cookie.name))),
        ("Value", any(NSString::from_str(&cookie.value))),
        ("Domain", any(NSString::from_str(&cookie.domain))),
        ("Path", any(NSString::from_str(&cookie.path))),
        (
            "Expires",
            any(NSDate::dateWithTimeIntervalSince1970(expires)),
        ),
    ];
    if cookie.secure {
        pairs.push(("Secure", any(NSString::from_str("TRUE"))));
    }
    if cookie.http_only {
        pairs.push(("HttpOnly", any(NSString::from_str("TRUE"))));
    }
    let keys: Vec<Retained<NSString>> = pairs.iter().map(|(k, _)| NSString::from_str(k)).collect();
    let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let values: Vec<Retained<AnyObject>> = pairs.into_iter().map(|(_, v)| v).collect();
    let properties = NSDictionary::from_retained_objects(&key_refs, &values);
    // SAFETY: the keys are the documented `NSHTTPCookie` property names and every value is a string or date.
    unsafe { NSHTTPCookie::cookieWithProperties(&properties) }
}

/// An object as a plain `AnyObject`, for a dictionary of mixed value types.
fn any<T: objc2::Message>(object: Retained<T>) -> Retained<AnyObject> {
    // SAFETY: every Objective-C object is an `AnyObject`; ownership moves unchanged.
    unsafe { Retained::cast_unchecked(object) }
}
