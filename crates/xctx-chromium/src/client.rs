//! What Chromium tells the app about a page: where it is, what it is called, whether it is loading, and
//! answers to DevTools requests. Each handler writes into [`Shared`] and wakes the pane.

use std::rc::Rc;

use cef::*;

use crate::Shared;

wrap_display_handler! {
    struct Display {
        shared: Rc<Shared>,
    }

    impl DisplayHandler {
        fn on_address_change(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, url: Option<&CefString>) {
            if let Some(url) = url {
                self.shared.status.borrow_mut().url = Some(url.to_string());
                self.shared.changed();
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            self.shared.status.borrow_mut().title = title.map(|t| t.to_string()).filter(|t| !t.trim().is_empty());
            self.shared.changed();
        }

        fn on_loading_progress_change(&self, _browser: Option<&mut Browser>, progress: f64) {
            self.shared.status.borrow_mut().progress = progress;
            self.shared.changed();
        }
    }
}

wrap_load_handler! {
    struct Load {
        shared: Rc<Shared>,
    }

    impl LoadHandler {
        fn on_loading_state_change(&self, _browser: Option<&mut Browser>, is_loading: i32, can_go_back: i32, can_go_forward: i32) {
            let mut status = self.shared.status.borrow_mut();
            status.loading = is_loading != 0;
            status.can_go_back = can_go_back != 0;
            status.can_go_forward = can_go_forward != 0;
            if is_loading != 0 {
                status.error = None;
            }
            drop(status);
            self.shared.changed();
        }

        fn on_load_error(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, error_code: Errorcode, error_text: Option<&CefString>, failed_url: Option<&CefString>) {
            // A load the user (or a newer load) cancelled is not an error to show.
            if frame.is_some_and(|f| f.is_main() == 0) || error_code == Errorcode::ABORTED {
                return;
            }
            let reason = error_text.map(|t| t.to_string()).unwrap_or_default();
            let url = failed_url.map(|u| u.to_string()).unwrap_or_default();
            self.shared.status.borrow_mut().error = Some(format!("{url} could not be loaded: {reason}"));
            self.shared.changed();
        }
    }
}

wrap_life_span_handler! {
    struct LifeSpan {
        shared: Rc<Shared>,
    }

    impl LifeSpanHandler {
        /// The browser is ready to close. Chromium would close the window the browser sits in, which is the
        /// app's own, so the close is handled here: the browser's view leaves the window, and that finishes it.
        fn do_close(&self, _browser: Option<&mut Browser>) -> i32 {
            if let Some(view) = self.shared.view.borrow_mut().take() {
                view.removeFromSuperview();
            }
            1
        }

        /// A page that opens a window (target=_blank, window.open) opens in the same view: the pane is one page.
        fn on_before_popup(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: i32,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: cef::WindowOpenDisposition,
            _user_gesture: i32,
            _popup_features: Option<&cef::PopupFeatures>,
            _window_info: Option<&mut cef::WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut cef::BrowserSettings>,
            _extra_info: Option<&mut Option<cef::DictionaryValue>>,
            _no_javascript_access: Option<&mut i32>,
        ) -> i32 {
            if let (Some(browser), Some(url)) = (browser, target_url)
                && let Some(frame) = browser.main_frame()
            {
                frame.load_url(Some(url));
            }
            1
        }
    }
}

wrap_client! {
    struct XctxClient {
        shared: Rc<Shared>,
    }

    impl Client {
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(Display::new(Rc::clone(&self.shared)))
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(Load::new(Rc::clone(&self.shared)))
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(LifeSpan::new(Rc::clone(&self.shared)))
        }
    }
}

/// A client for a new browser, reporting into `shared`.
pub(crate) fn make(shared: Rc<Shared>) -> Client {
    XctxClient::new(shared)
}

wrap_dev_tools_message_observer! {
    struct Observer {
        shared: Rc<Shared>,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(&self, _browser: Option<&mut Browser>, message_id: i32, success: i32, result: Option<&[u8]>) {
            self.shared.cdp.answer(message_id, success != 0, result.unwrap_or_default());
        }
    }
}

/// Starts listening to DevTools answers for `host`'s browser. Keep the result alive as long as the browser.
pub(crate) fn observe_devtools(host: &BrowserHost, shared: Rc<Shared>) -> Option<Registration> {
    let mut observer = Observer::new(shared);
    host.add_dev_tools_message_observer(Some(&mut observer))
}
