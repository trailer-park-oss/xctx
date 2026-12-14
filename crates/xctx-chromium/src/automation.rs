//! Reading and driving a page for an agent through the DevTools protocol: run the page's automation script,
//! send real mouse and key events, take screenshots, set cookies.
//!
//! Input here is trusted: it enters Chromium's input pipeline the way a person's does, so sites that ignore
//! scripted events (`isTrusted: false`) still respond.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;

use cef::ImplBrowserHost;
use serde_json::{Value, json};
use xctx_browser::{BrowserError, Cookie, Result};

use crate::WebView;

/// The script installed in every page (shared with the WebKit engine).
const SCRIPT: &str = include_str!("../../xctx-web-view/src/automation.js");

/// A screenshot of what the page shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Screenshot {
    /// PNG bytes.
    pub png: Vec<u8>,
    /// The image's size in pixels.
    pub pixels: (usize, usize),
    /// The page area's size in CSS pixels, the unit clicks are given in. Equal to `pixels`: screenshots are
    /// taken at one pixel per CSS pixel.
    pub css: (f64, f64),
}

type Pending = Pin<Box<dyn Future<Output = ()>>>;

thread_local! {
    /// Work started without anyone waiting for it (cookie import); [`crate::pump`] polls it along.
    static BACKGROUND: RefCell<Vec<Pending>> = const { RefCell::new(Vec::new()) };
}

/// Runs `work` to completion in the background, polled from [`crate::pump`].
pub(crate) fn spawn(work: impl Future<Output = ()> + 'static) {
    BACKGROUND.with(|tasks| tasks.borrow_mut().push(Box::pin(work)));
}

/// Polls the background work once.
pub(crate) fn poll_background() {
    let waker = futures::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    let mut tasks = BACKGROUND.with(|t| std::mem::take(&mut *t.borrow_mut()));
    tasks.retain_mut(|task| task.as_mut().poll(&mut cx).is_pending());
    BACKGROUND.with(|t| t.borrow_mut().extend(tasks));
}

fn script_error(message: impl Into<String>) -> BrowserError {
    BrowserError::Script(message.into())
}

impl WebView {
    /// Sends a DevTools command and answers with its result.
    pub(crate) fn cdp(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value>> + use<> {
        let shared = &self.inner.shared;
        let (id, answer) = shared.cdp.register();
        let sent = self
            .browser()
            .ok()
            .and_then(|browser| cef::ImplBrowser::host(&browser))
            .is_some_and(|host| {
                let message = json!({ "id": id, "method": method, "params": params }).to_string();
                host.send_dev_tools_message(Some(message.as_bytes())) == 1
            });
        if !sent {
            shared.cdp.cancel(id);
        }
        async move { answer.await.map_err(script_error) }
    }

    /// Puts the automation script in every page this view loads from now on.
    pub(crate) fn install_automation(&self) {
        let report = |what: &'static str, request: Pin<Box<dyn Future<Output = Result<Value>>>>| {
            spawn(async move {
                if let Err(e) = request.await {
                    eprintln!("xctx-chromium: could not {what}: {e}");
                }
            });
        };
        report(
            "enable the page",
            Box::pin(self.cdp("Page.enable", json!({}))),
        );
        let (view, request) = (
            self.clone(),
            self.cdp(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": SCRIPT }),
            ),
        );
        spawn(async move {
            if let Err(e) = request.await {
                eprintln!("xctx-chromium: could not install the automation script: {e}");
            }
            // Pages load only now, so the first one gets the script like every later one.
            view.inner.shared.ready.set(true);
            let waiting = view.inner.shared.waiting.borrow_mut().take();
            if let Some(url) = waiting {
                let _ = view.load(&url);
            }
        });
    }

    /// Evaluates `expression` and answers with its value; failures carry the page's own message.
    async fn evaluate_raw(&self, expression: String) -> Result<Value> {
        let r = self
            .cdp(
                "Runtime.evaluate",
                json!({ "expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": true }),
            )
            .await?;
        if let Some(details) = r.get("exceptionDetails") {
            let text = details["exception"]["description"]
                .as_str()
                .or_else(|| details["exception"]["value"].as_str())
                .or_else(|| details["text"].as_str())
                .unwrap_or("the script failed");
            return Err(script_error(text.lines().next().unwrap_or(text)));
        }
        Ok(r["result"]["value"].clone())
    }

    /// Runs the page script's action `name`.
    async fn js(&self, name: &str, args: &Value) -> Result<Value> {
        let expression = format!(
            "window.__xctx ? window.__xctx.call({}, {}) : Promise.reject(new Error('the page is not ready'))",
            json!(name),
            args
        );
        let value = match self.evaluate_raw(expression.clone()).await {
            // A page the script never reached (loaded before it was registered): put it in, and ask again.
            Err(BrowserError::Script(m)) if m.contains("the page is not ready") => {
                self.evaluate_raw(SCRIPT.to_owned()).await?;
                self.evaluate_raw(expression).await?
            }
            other => other?,
        };
        Ok(match value {
            Value::String(text) => serde_json::from_str(&text).unwrap_or(Value::String(text)),
            other => other,
        })
    }

    /// Calls the page action `name` (the same set the WebKit engine offers) with `args`.
    pub fn call(&self, name: &str, args: &Value) -> impl Future<Output = Result<Value>> + use<> {
        let (view, name, args) = (self.clone(), name.to_owned(), args.clone());
        async move {
            match name.as_str() {
                "click" => view.click(&args).await,
                "hover" => view.hover(&args).await,
                "type" => view.type_text(&args).await,
                "press" => view.press(&args).await,
                _ => view.js(&name, &args).await,
            }
        }
    }

    /// Evaluates `source` in the page: an expression or, failing that, statements that `return` a value.
    pub fn evaluate(&self, source: &str) -> impl Future<Output = Result<Value>> + use<> {
        let (view, source) = (self.clone(), source.to_owned());
        async move {
            let wrap = |body: String| format!("(async () => {{ {body} }})()");
            let value = match view
                .evaluate_raw(wrap(format!("return (\n{source}\n);")))
                .await
            {
                Err(BrowserError::Script(m)) if m.contains("SyntaxError") => {
                    view.evaluate_raw(wrap(source)).await?
                }
                other => other?,
            };
            Ok(value)
        }
    }

    async fn mouse(&self, kind: &str, x: f64, y: f64, clicks: u32) -> Result<()> {
        let pressed = kind == "mousePressed";
        self.cdp(
            "Input.dispatchMouseEvent",
            json!({
                "type": kind, "x": x, "y": y, "button": if kind == "mouseMoved" { "none" } else { "left" },
                "clickCount": clicks, "buttons": i32::from(pressed),
            }),
        )
        .await
        .map(drop)
    }

    /// Where the click or hover lands: an element's centre, or the given point, and what is there.
    async fn target(&self, args: &Value) -> Result<(f64, f64, Value)> {
        let located = self
            .js(
                "locate",
                &json!({ "uid": args["uid"], "x": args["x"], "y": args["y"] }),
            )
            .await?;
        let x = located["x"]
            .as_f64()
            .ok_or_else(|| script_error("could not find where the element is"))?;
        let y = located["y"]
            .as_f64()
            .ok_or_else(|| script_error("could not find where the element is"))?;
        Ok((x, y, located))
    }

    async fn click(&self, args: &Value) -> Result<Value> {
        let (x, y, located) = self.target(args).await?;
        self.mouse("mouseMoved", x, y, 0).await?;
        for n in 1..=if args["double"] == true { 2 } else { 1 } {
            self.mouse("mousePressed", x, y, n).await?;
            self.mouse("mouseReleased", x, y, n).await?;
        }
        Ok(
            json!({ "clicked": located["clicked"], "obstructedBy": located["obstructedBy"], "url": self.url() }),
        )
    }

    async fn hover(&self, args: &Value) -> Result<Value> {
        let (x, y, located) = self.target(args).await?;
        self.mouse("mouseMoved", x, y, 0).await?;
        Ok(json!({ "hovered": located["clicked"] }))
    }

    async fn type_text(&self, args: &Value) -> Result<Value> {
        if args["uid"].is_string() {
            self.js("focus", &json!({ "uid": args["uid"] })).await?;
        }
        let text = args["text"]
            .as_str()
            .ok_or_else(|| script_error("type needs `text`"))?;
        self.cdp("Input.insertText", json!({ "text": text }))
            .await?;
        let active = self.evaluate_raw("document.activeElement ? ({tag: document.activeElement.tagName.toLowerCase(), role: document.activeElement.getAttribute('role') || 'textbox', name: document.activeElement.getAttribute('aria-label') || document.activeElement.placeholder || ''}) : null".into()).await.unwrap_or(Value::Null);
        Ok(json!({ "typedInto": active }))
    }

    async fn press(&self, args: &Value) -> Result<Value> {
        if args["uid"].is_string() {
            self.js("focus", &json!({ "uid": args["uid"] })).await?;
        }
        let key = args["key"]
            .as_str()
            .ok_or_else(|| script_error("press needs `key`"))?;
        for event in key_events(key) {
            self.cdp("Input.dispatchKeyEvent", event).await?;
        }
        Ok(json!({ "pressed": key, "url": self.url() }))
    }

    /// A screenshot of the page area, as PNG, at one pixel per CSS pixel.
    pub fn screenshot(&self) -> impl Future<Output = Result<Screenshot>> + use<> {
        let view = self.clone();
        async move {
            let size = view
                .evaluate_raw("[innerWidth, innerHeight, devicePixelRatio]".into())
                .await?;
            let width = size[0].as_f64().filter(|w| *w > 0.0).unwrap_or(800.0);
            let height = size[1].as_f64().filter(|h| *h > 0.0).unwrap_or(600.0);
            // The capture is scaled by the display's density; undoing it gives one pixel per CSS pixel.
            let density = size[2].as_f64().filter(|d| *d > 0.0).unwrap_or(1.0);
            let shot = view
                .cdp(
                    "Page.captureScreenshot",
                    json!({ "format": "png", "clip": { "x": 0, "y": 0, "width": width, "height": height, "scale": 1.0 / density } }),
                )
                .await?;
            let data = shot["data"]
                .as_str()
                .ok_or_else(|| script_error("the browser sent no image"))?;
            let png = decode_base64(data)?;
            // What the file really holds, from its header, so the caller is never told a size it does not have.
            let pixels =
                png_size(&png).unwrap_or((width.round() as usize, height.round() as usize));
            Ok(Screenshot {
                png,
                pixels,
                css: (width, height),
            })
        }
    }

    /// Sets `cookies` in the browser's store. `now` is Unix seconds, the base for session cookies' expiry.
    pub fn set_cookies(
        &self,
        cookies: &[Cookie],
        now: i64,
    ) -> impl Future<Output = Result<usize>> + use<> {
        // A session cookie from another browser is kept a week, so the user's sign-ins survive a restart.
        const SESSION_KEEP_SECS: i64 = 7 * 24 * 3600;
        let list: Vec<Value> = cookies
            .iter()
            .map(|c| {
                json!({
                    "name": c.name, "value": c.value, "domain": c.domain, "path": c.path,
                    "secure": c.secure, "httpOnly": c.http_only,
                    "expires": c.expires.unwrap_or(now + SESSION_KEEP_SECS),
                })
            })
            .collect();
        let count = list.len();
        let request = self.cdp("Network.setCookies", json!({ "cookies": list }));
        async move { request.await.map(|_| count) }
    }
}

/// The DevTools key events for pressing `key` (`Enter`, `Tab`, `Meta+a`, `Shift+ArrowDown`, …).
fn key_events(key: &str) -> Vec<Value> {
    let mut parts: Vec<&str> = key.split('+').collect();
    let main = parts.pop().unwrap_or("");
    let modifiers = parts.iter().fold(0, |bits, m| {
        bits | match *m {
            "Alt" | "Option" => 1,
            "Control" | "Ctrl" => 2,
            "Meta" | "Cmd" | "Command" => 4,
            "Shift" => 8,
            _ => 0,
        }
    });
    // (key, code, windows virtual key code, text)
    let (name, code, vk, text): (String, String, i32, Option<String>) = match main {
        "Enter" => ("Enter".into(), "Enter".into(), 13, Some("\r".into())),
        "Tab" => ("Tab".into(), "Tab".into(), 9, None),
        "Escape" | "Esc" => ("Escape".into(), "Escape".into(), 27, None),
        "Backspace" => ("Backspace".into(), "Backspace".into(), 8, None),
        "Delete" => ("Delete".into(), "Delete".into(), 46, None),
        "ArrowLeft" => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
        "ArrowUp" => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
        "ArrowRight" => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
        "ArrowDown" => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
        "Home" => ("Home".into(), "Home".into(), 36, None),
        "End" => ("End".into(), "End".into(), 35, None),
        "PageUp" => ("PageUp".into(), "PageUp".into(), 33, None),
        "PageDown" => ("PageDown".into(), "PageDown".into(), 34, None),
        "Space" | " " => (" ".into(), "Space".into(), 32, Some(" ".into())),
        single if single.chars().count() == 1 => {
            let c = single.chars().next().unwrap_or(' ');
            let upper = c.to_ascii_uppercase();
            let typed = (modifiers & 6 == 0).then(|| single.to_owned());
            (
                single.to_owned(),
                if c.is_ascii_alphabetic() {
                    format!("Key{upper}")
                } else {
                    String::new()
                },
                upper as i32,
                typed,
            )
        }
        other => (other.to_owned(), other.to_owned(), 0, None),
    };
    // On macOS an editing shortcut is a command, not a key's text.
    let command = (modifiers & 4 != 0)
        .then(|| match main.to_ascii_lowercase().as_str() {
            "a" => Some("selectAll"),
            "c" => Some("copy"),
            "v" => Some("paste"),
            "x" => Some("cut"),
            "z" => Some(if modifiers & 8 != 0 { "redo" } else { "undo" }),
            _ => None,
        })
        .flatten();
    let base = |kind: &str| {
        let mut event = json!({
            "type": kind, "modifiers": modifiers, "key": name, "code": code,
            "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk,
        });
        if let Some(command) = command {
            event["commands"] = json!([command]);
        }
        event
    };
    let mut events = vec![base("rawKeyDown")];
    if let Some(text) = text {
        let mut typed = base("char");
        typed["text"] = json!(text);
        typed["unmodifiedText"] = json!(text);
        events.push(typed);
    }
    events.push(base("keyUp"));
    events
}

/// The width and height in a PNG's header.
fn png_size(png: &[u8]) -> Option<(usize, usize)> {
    let read = |at: usize| Some(u32::from_be_bytes(png.get(at..at + 4)?.try_into().ok()?) as usize);
    (png.get(..8)? == b"\x89PNG\r\n\x1a\n").then_some((read(16)?, read(20)?))
}

fn decode_base64(data: &str) -> Result<Vec<u8>> {
    // Standard base64 as DevTools sends it; decoded by hand to avoid a dependency for one call.
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    let (mut bits, mut have) = (0u32, 0u32);
    for byte in data.bytes() {
        let v = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return Err(script_error("the screenshot was not valid base64")),
        };
        bits = (bits << 6) | u32::from(v);
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
            bits &= (1 << have) - 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_and_shortcuts_become_devtools_events() {
        let enter = key_events("Enter");
        assert_eq!(
            enter
                .iter()
                .map(|e| e["type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["rawKeyDown", "char", "keyUp"]
        );
        assert_eq!(enter[1]["text"], "\r");
        let select_all = key_events("Meta+a");
        assert_eq!(select_all.len(), 2, "a command shortcut types no text");
        assert_eq!(select_all[0]["commands"], json!(["selectAll"]));
        assert_eq!(select_all[0]["modifiers"], 4);
        assert_eq!(key_events("Shift+ArrowDown")[0]["modifiers"], 8);
        assert_eq!(key_events("a")[1]["text"], "a");
    }

    #[test]
    fn a_png_header_gives_its_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&635u32.to_be_bytes());
        png.extend_from_slice(&749u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((635, 749)));
        assert_eq!(png_size(b"nope"), None);
    }

    #[test]
    fn base64_screenshots_decode() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64("aGk=").unwrap(), b"hi");
        assert!(decode_base64("!!").is_err());
    }
}
