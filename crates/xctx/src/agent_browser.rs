//! The coding agent's browser: pages the agent opens in browser panes and drives over the control socket
//! (`navigate`, `snapshot`, `click`, `screenshot`, …).
//!
//! The agent drives only pages it opened itself. Panes the user opened, and whatever they browse in them, are
//! never listed, read or clicked from here. Pages the agent opens share the app's browser data store, so they
//! are signed in wherever the user is signed in; they open beside the pane the user is working in, and the
//! user's focus stays where it was.

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use crate::engine::WebView;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::future::{Either, select};
use gpui::{BackgroundExecutor, Context, Window};
use serde_json::{Value, json};
use xctx_layout::{PaneId, SplitAxis};

use crate::control::Request;
use crate::workspace::{PaneBody, PaneKindChoice, Workspace};

/// The agent's pages, oldest first; the last is the one a call without a `page` means.
#[derive(Default)]
pub(crate) struct AgentPages(Vec<PaneId>);

type Answer = Result<Value, String>;
type Pending = Pin<Box<dyn Future<Output = Answer>>>;

enum Outcome {
    Now(Answer),
    Later(Pending),
}

/// The longest any call may take before the agent is told it timed out.
const CALL_LIMIT: Duration = Duration::from_secs(30);

/// How long after an action to wait for a page it started loading.
const SETTLE_LIMIT: Duration = Duration::from_secs(15);

/// Actions that run in the page through its automation script, and which of them may navigate.
const PAGE_ACTIONS: &[(&str, bool)] = &[
    ("snapshot", false),
    ("click", true),
    ("hover", false),
    ("fill", false),
    ("type", false),
    ("press", true),
    ("scroll", false),
    ("wait", false),
    ("console", false),
    ("network", false),
];

impl Workspace {
    /// Answers one control request on the main thread, starting whatever page work it needs.
    pub(crate) fn handle_control(
        &mut self,
        request: Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Request {
            method,
            params,
            reply,
        } = request;
        let exec = cx.background_executor().clone();
        match self.control_dispatch(&method, &params, &exec, window, cx) {
            Outcome::Now(answer) => {
                let _ = reply.send(answer);
            }
            Outcome::Later(future) => {
                cx.spawn(async move |_, _| {
                    let _ = reply.send(future.await);
                })
                .detach();
            }
        }
    }

    fn control_dispatch(
        &mut self,
        method: &str,
        params: &Value,
        exec: &BackgroundExecutor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Outcome {
        match method {
            "pages" => Outcome::Now(Ok(self.agent_page_list())),
            "new_page" => self.agent_new_page(params, exec, window, cx),
            "close_page" => Outcome::Now(self.agent_close_page(params, window, cx)),
            "select_page" => Outcome::Now(self.agent_select_page(params, window, cx)),
            _ => self.agent_page_call(method, params, exec),
        }
    }

    /// The agent's pages that are still open.
    fn live_agent_pages(&mut self) -> Vec<PaneId> {
        let alive: Vec<PaneId> = self
            .agent_pages
            .0
            .iter()
            .copied()
            .filter(|id| self.browser_view(*id).is_some())
            .collect();
        self.agent_pages.0 = alive.clone();
        alive
    }

    fn browser_view(&self, pane: PaneId) -> Option<WebView> {
        match &self.pane(pane)?.body {
            PaneBody::Browser(browser) => Some(browser.view.clone()),
            _ => None,
        }
    }

    fn page_info(&self, pane: PaneId) -> Value {
        let status = self.browser_view(pane).map(|v| v.status());
        json!({
            "page": pane.0,
            "url": status.as_ref().and_then(|s| s.url.clone()),
            "title": status.as_ref().and_then(|s| s.title.clone()),
            "loading": status.as_ref().is_some_and(|s| s.loading),
            "selected": self.agent_pages.0.last() == Some(&pane),
        })
    }

    fn agent_page_list(&mut self) -> Value {
        let pages = self.live_agent_pages();
        json!({ "pages": pages.into_iter().map(|id| self.page_info(id)).collect::<Vec<_>>() })
    }

    /// The page a call means: `page` if given, else the newest. Only the agent's own pages qualify.
    fn agent_target(&mut self, params: &Value) -> Result<(PaneId, WebView), String> {
        let pages = self.live_agent_pages();
        let id = match params["page"].as_u64() {
            Some(n) => PaneId(n),
            None => *pages
                .last()
                .ok_or("no page is open: call new_page with a url first")?,
        };
        if !pages.contains(&id) {
            return Err(format!(
                "page {} is not one you opened; list them with pages",
                id.0
            ));
        }
        let view = self.browser_view(id).ok_or("that page was closed")?;
        Ok((id, view))
    }

    fn agent_new_page(
        &mut self,
        params: &Value,
        exec: &BackgroundExecutor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Outcome {
        // "Open the browser" with no address shows the start page.
        let url = params["url"]
            .as_str()
            .filter(|u| !u.is_empty())
            .map_or_else(|| crate::browser::START_PAGE.to_owned(), str::to_owned);
        if let Err(e) = xctx_browser::user_may_open(&url) {
            return Outcome::Now(Err(e.to_string()));
        }
        // The new pane takes the focus; give it back so the user keeps typing where they were.
        let previous = self.active_tab().map(|tab| tab.tree.focused());
        let Some(id) = self.split_with(
            PaneKindChoice::Browser(Some(url)),
            SplitAxis::Horizontal,
            window,
            cx,
        ) else {
            return Outcome::Now(Err(
                "could not open a page: there is no tab to put it in".to_owned()
            ));
        };
        if params["focus"].as_bool() != Some(true)
            && let Some(previous) = previous
        {
            self.focus_pane(previous, window, cx);
        }
        self.agent_pages.0.push(id);
        let Some(view) = self.browser_view(id) else {
            return Outcome::Now(Err("the page could not be created".to_owned()));
        };
        let info = self.page_info(id);
        let exec = exec.clone();
        Outcome::Later(Box::pin(async move {
            settle(&view, &exec).await;
            Ok(merge(json!({}), info_after(&view, info)))
        }))
    }

    fn agent_close_page(
        &mut self,
        params: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Answer {
        let (id, _) = self.agent_target(params)?;
        self.agent_pages.0.retain(|p| *p != id);
        self.close_pane_in(id, window, cx);
        Ok(json!({ "closed": id.0 }))
    }

    fn agent_select_page(
        &mut self,
        params: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Answer {
        let (id, _) = self.agent_target(params)?;
        if let Some(index) = self.locate(id) {
            let tab = self.tabs()[index].id();
            self.show_tab(tab, window, cx);
        }
        self.focus_pane(id, window, cx);
        self.agent_pages.0.retain(|p| *p != id);
        self.agent_pages.0.push(id);
        Ok(self.page_info(id))
    }

    /// `navigate`, `evaluate`, `screenshot`, and the actions that run in the page's automation script.
    fn agent_page_call(
        &mut self,
        method: &str,
        params: &Value,
        exec: &BackgroundExecutor,
    ) -> Outcome {
        let known = matches!(method, "navigate" | "evaluate" | "screenshot")
            || PAGE_ACTIONS.iter().any(|(name, _)| *name == method);
        if !known {
            return Outcome::Now(Err(format!("unknown method `{method}`")));
        }
        let (id, view) = match self.agent_target(params) {
            Ok(target) => target,
            Err(e) => return Outcome::Now(Err(e)),
        };
        let (method, params, exec) = (method.to_owned(), params.clone(), exec.clone());
        Outcome::Later(Box::pin(async move {
            let may_navigate = PAGE_ACTIONS
                .iter()
                .any(|(name, nav)| *name == method && *nav);
            let result = match method.as_str() {
                "navigate" => navigate(&view, &params).map(|()| json!({})),
                "evaluate" => {
                    let source = params["script"]
                        .as_str()
                        .ok_or("evaluate needs a `script`")?;
                    limited(view.evaluate(source), &exec, CALL_LIMIT)
                        .await
                        .map(|v| json!({ "result": v }))
                }
                "screenshot" => {
                    let shot = limited(view.screenshot(), &exec, CALL_LIMIT).await?;
                    // At one pixel per CSS pixel, so a point in the picture is the point to click.
                    let (png, pixels) =
                        exec.spawn(downscale(shot.png, shot.pixels, shot.css)).await;
                    Ok(json!({
                        "png_base64": STANDARD.encode(&png),
                        "pixels": [pixels.0, pixels.1],
                        "css": [shot.css.0, shot.css.1],
                    }))
                }
                other => {
                    // `wait` blocks inside the page, up to the time the caller allowed.
                    let allowed = if other == "wait" {
                        Duration::from_millis(
                            params["timeout"].as_u64().unwrap_or(10_000).min(60_000),
                        ) + Duration::from_secs(5)
                    } else {
                        CALL_LIMIT
                    };
                    if may_navigate {
                        call_or_navigation(&view, other, &params, &exec, allowed).await
                    } else {
                        limited(view.call(other, &params), &exec, allowed).await
                    }
                }
            }?;
            if may_navigate || method == "navigate" {
                settle(&view, &exec).await;
            }
            let page = json!({ "page": id.0, "url": view.url(), "title": view.status().title });
            Ok(merge(result, page))
        }))
    }
}

/// `png` scaled to `css` pixels wide with macOS's own `sips`; the original if that fails.
async fn downscale(
    png: Vec<u8>,
    pixels: (usize, usize),
    css: (f64, f64),
) -> (Vec<u8>, (usize, usize)) {
    let width = css.0.round() as usize;
    if width == 0 || width >= pixels.0 {
        return (png, pixels);
    }
    let dir = std::env::temp_dir().join(format!("xctx-shot-{}", std::process::id()));
    let scaled = (|| -> std::io::Result<Option<Vec<u8>>> {
        std::fs::create_dir_all(&dir)?;
        let (input, output) = (dir.join("in.png"), dir.join("out.png"));
        std::fs::write(&input, &png)?;
        let status = std::process::Command::new("/usr/bin/sips")
            .args(["--resampleWidth", &width.to_string()])
            .arg(&input)
            .arg("--out")
            .arg(&output)
            .output()?
            .status;
        status.success().then(|| std::fs::read(&output)).transpose()
    })();
    let _ = std::fs::remove_dir_all(&dir);
    match scaled {
        Ok(Some(small)) => {
            let height = (pixels.1 as f64 * width as f64 / pixels.0 as f64).round() as usize;
            (small, (width, height))
        }
        _ => (png, pixels),
    }
}

/// Starts the navigation `params` ask for: a `url`, or `action` `back`, `forward` or `reload`.
fn navigate(view: &WebView, params: &Value) -> Result<(), String> {
    match (params["url"].as_str(), params["action"].as_str()) {
        (Some(url), _) => view.load(url).map_err(|e| e.to_string()),
        (None, Some("back")) => {
            view.go_back();
            Ok(())
        }
        (None, Some("forward")) => {
            view.go_forward();
            Ok(())
        }
        (None, Some("reload")) => view
            .reload()
            .then_some(())
            .ok_or_else(|| "nothing to reload".to_owned()),
        _ => Err("navigate needs a `url`, or an `action` of back, forward or reload".to_owned()),
    }
}

/// Gives a started load a moment to begin, then waits for it to finish (or [`SETTLE_LIMIT`]).
async fn settle(view: &WebView, exec: &BackgroundExecutor) {
    exec.timer(Duration::from_millis(200)).await;
    let end = Instant::now() + SETTLE_LIMIT;
    while view.is_loading() && Instant::now() < end {
        exec.timer(Duration::from_millis(100)).await;
    }
}

/// The page action `name`, or `{"navigated": true}` if the action made the page navigate before it could answer:
/// a navigation destroys the page's script context, and the answer never comes.
async fn call_or_navigation(
    view: &WebView,
    name: &str,
    params: &Value,
    exec: &BackgroundExecutor,
    limit: Duration,
) -> Answer {
    let started_at = view.url();
    let mut call = Box::pin(view.call(name, params));
    let end = Instant::now() + limit;
    loop {
        match select(&mut call, Box::pin(exec.timer(Duration::from_millis(100)))).await {
            Either::Left((answer, _)) => return answer.map_err(|e| e.to_string()),
            Either::Right(_) if view.is_loading() || view.url() != started_at => {
                return Ok(json!({ "navigated": true }));
            }
            Either::Right(_) if Instant::now() >= end => {
                return Err(format!("timed out after {}s", limit.as_secs()));
            }
            Either::Right(_) => {}
        }
    }
}

/// `future`'s answer, or a timeout error after `limit`.
async fn limited<T, E: ToString>(
    future: impl Future<Output = Result<T, E>>,
    exec: &BackgroundExecutor,
    limit: Duration,
) -> Result<T, String> {
    match select(Box::pin(future), Box::pin(exec.timer(limit))).await {
        Either::Left((answer, _)) => answer.map_err(|e| e.to_string()),
        Either::Right(_) => Err(format!("timed out after {}s", limit.as_secs())),
    }
}

/// `extra`'s fields added to `base` (when both are objects; otherwise `base` alone).
fn merge(mut base: Value, extra: Value) -> Value {
    if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            base.insert(key.clone(), value.clone());
        }
    }
    base
}

/// `info` with the page's address and title as they are now, after it loaded.
fn info_after(view: &WebView, info: Value) -> Value {
    merge(
        info,
        json!({ "url": view.url(), "title": view.status().title, "loading": view.is_loading() }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merging_adds_fields_and_keeps_non_objects() {
        assert_eq!(
            merge(json!({ "a": 1 }), json!({ "b": 2, "a": 3 })),
            json!({ "a": 3, "b": 2 })
        );
        assert_eq!(merge(json!([1]), json!({ "b": 2 })), json!([1]));
    }
}
