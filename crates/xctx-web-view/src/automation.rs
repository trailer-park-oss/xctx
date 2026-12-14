//! Reading and driving a page for an agent: run code in it, call the automation script xctx installs in every
//! page, and take a screenshot. Everything here answers asynchronously (WebKit calls back on the main thread), so
//! each method returns a future to await from a GPUI foreground task.

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

use block2::RcBlock;
use futures::channel::oneshot;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
use objc2_foundation::{NSDictionary, NSError, NSString};
use objc2_web_kit::{
    WKContentWorld, WKSnapshotConfiguration, WKUserScript, WKUserScriptInjectionTime,
    WKWebViewConfiguration,
};
use serde_json::{Value, json};
use xctx_browser::{BrowserError, Result};

use crate::WebView;

/// The script installed at document start of every page.
const SCRIPT: &str = include_str!("automation.js");

/// Adds the automation script to every page `configuration` loads.
pub(crate) fn install(configuration: &WKWebViewConfiguration, mtm: MainThreadMarker) {
    // SAFETY: WebKit calls on the main thread (`mtm`) with objects made here.
    unsafe {
        let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
            WKUserScript::alloc(mtm),
            &NSString::from_str(SCRIPT),
            WKUserScriptInjectionTime::AtDocumentStart,
            true,
        );
        configuration.userContentController().addUserScript(&script);
    }
}

/// A screenshot of what the page shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Screenshot {
    /// PNG bytes.
    pub png: Vec<u8>,
    /// The image's size in pixels.
    pub pixels: (usize, usize),
    /// The page area's size in CSS pixels, the unit clicks are given in.
    pub css: (f64, f64),
}

fn script_error(error: &NSError) -> BrowserError {
    // A JavaScript exception carries its message in the error's user info.
    let message = error
        .userInfo()
        .objectForKey(&NSString::from_str("WKJavaScriptExceptionMessage"))
        .and_then(|m| m.downcast::<NSString>().ok())
        .map(|m| m.to_string());
    BrowserError::Script(message.unwrap_or_else(|| error.localizedDescription().to_string()))
}

impl WebView {
    /// Runs `body` (a JavaScript function body that may `await` and `return`) in the page and answers with what
    /// it returned, as JSON text. `arguments` become variables the body can read.
    fn run_body(
        &self,
        body: &str,
        arguments: &[(&str, &str)],
    ) -> impl Future<Output = Result<String>> + use<> {
        let (sender, receiver) = oneshot::channel::<Result<String>>();
        let closed = self.is_closed();
        if !closed {
            let sender = Rc::new(RefCell::new(Some(sender)));
            let block = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
                let answer = if let Some(error) = unsafe { error.as_ref() } {
                    Err(script_error(error))
                } else {
                    // SAFETY: WebKit passes the script's return value, here always a string.
                    let text = unsafe { result.as_ref() }
                        .and_then(|r| r.downcast_ref::<NSString>())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "null".to_owned());
                    Ok(text)
                };
                if let Some(sender) = sender.borrow_mut().take() {
                    let _ = sender.send(answer);
                }
            });
            let mtm = MainThreadMarker::new().expect("page scripts run on the main thread");
            // SAFETY: WebKit calls on the main thread; the dictionary holds strings only.
            unsafe {
                let keys: Vec<Retained<NSString>> = arguments
                    .iter()
                    .map(|(k, _)| NSString::from_str(k))
                    .collect();
                let key_refs: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
                let values: Vec<Retained<AnyObject>> = arguments
                    .iter()
                    .map(|(_, v)| Retained::cast_unchecked(NSString::from_str(v)))
                    .collect();
                let dictionary = NSDictionary::from_retained_objects(&key_refs, &values);
                self.inner
                    .view
                    .callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                        &NSString::from_str(body),
                        Some(&dictionary),
                        None,
                        &WKContentWorld::pageWorld(mtm),
                        Some(&block),
                    );
            }
        } else {
            let _ = sender.send(Err(BrowserError::Unavailable(
                "the browser pane was closed".to_owned(),
            )));
        }
        async move {
            receiver
                .await
                .unwrap_or_else(|_| Err(BrowserError::Unavailable("the page went away".to_owned())))
        }
    }

    /// Calls the automation script's `name` action with `args` and answers with its result.
    pub fn call(&self, name: &str, args: &Value) -> impl Future<Output = Result<Value>> + use<> {
        let body = "if (!window.__xctx) throw new Error('the page is not ready (it has no document yet)'); \
                    return await window.__xctx.call(name, JSON.parse(args));";
        let run = self.run_body(body, &[("name", name), ("args", &args.to_string())]);
        async move { parse(run.await?) }
    }

    /// Evaluates `source` in the page: an expression (`document.title`) or, failing that, statements that
    /// `return` a value. Answers with the value as JSON.
    pub fn evaluate(&self, source: &str) -> impl Future<Output = Result<Value>> + use<> {
        let wrap = |inner: String| {
            format!(
                "const v = await (async () => {{ {inner} }})(); \
                 return window.__xctx ? window.__xctx.serialize(v) : JSON.stringify(v ?? null);"
            )
        };
        let as_expression = self.run_body(&wrap(format!("return (\n{source}\n);")), &[]);
        let as_statements = self.run_body_lazy(wrap(source.to_owned()));
        async move {
            match as_expression.await {
                // Not an expression: it may be statements that return a value.
                Err(BrowserError::Script(m))
                    if m.contains("SyntaxError") || m.contains("Unexpected") =>
                {
                    parse(as_statements().await?)
                }
                other => parse(other?),
            }
        }
    }

    /// A second attempt at `body`, started only if it is awaited, so a script is not run twice by default.
    fn run_body_lazy(
        &self,
        body: String,
    ) -> impl FnOnce() -> std::pin::Pin<Box<dyn Future<Output = Result<String>>>> + use<> {
        let view = self.clone();
        move || Box::pin(view.run_body(&body, &[]))
    }

    /// A screenshot of the page area, as PNG.
    pub fn screenshot(&self) -> impl Future<Output = Result<Screenshot>> + use<> {
        let (sender, receiver) = oneshot::channel::<Result<Screenshot>>();
        let css = {
            let bounds = self.inner.view.bounds();
            (bounds.size.width, bounds.size.height)
        };
        if self.is_closed() {
            let _ = sender.send(Err(BrowserError::Unavailable(
                "the browser pane was closed".to_owned(),
            )));
        } else {
            let sender = Rc::new(RefCell::new(Some(sender)));
            let block = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
                let answer = match (unsafe { image.as_ref() }, unsafe { error.as_ref() }) {
                    (Some(image), _) => png(image, css),
                    (None, Some(error)) => Err(script_error(error)),
                    (None, None) => Err(BrowserError::Unavailable("no image".to_owned())),
                };
                if let Some(sender) = sender.borrow_mut().take() {
                    let _ = sender.send(answer);
                }
            });
            let mtm = MainThreadMarker::new().expect("screenshots run on the main thread");
            // SAFETY: a WebKit call on the main thread.
            unsafe {
                let configuration = WKSnapshotConfiguration::new(mtm);
                self.inner
                    .view
                    .takeSnapshotWithConfiguration_completionHandler(Some(&configuration), &block);
            }
        }
        async move {
            receiver
                .await
                .unwrap_or_else(|_| Err(BrowserError::Unavailable("the page went away".to_owned())))
        }
    }
}

fn png(image: &NSImage, css: (f64, f64)) -> Result<Screenshot> {
    let unavailable =
        |what: &str| BrowserError::Unavailable(format!("could not encode the screenshot: {what}"));
    // SAFETY: AppKit calls on the main thread with the image WebKit just handed over.
    unsafe {
        let tiff = image
            .TIFFRepresentation()
            .ok_or_else(|| unavailable("no image data"))?;
        let rep = NSBitmapImageRep::imageRepWithData(&tiff)
            .ok_or_else(|| unavailable("unreadable image"))?;
        let data = rep
            .representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
            .ok_or_else(|| unavailable("PNG encoding failed"))?;
        Ok(Screenshot {
            png: data.to_vec(),
            pixels: (rep.pixelsWide() as usize, rep.pixelsHigh() as usize),
            css,
        })
    }
}

fn parse(text: String) -> Result<Value> {
    serde_json::from_str(&text).or_else(|_| Ok(json!(text)))
}
