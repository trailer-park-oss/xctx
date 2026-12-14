//! The DevTools protocol over Chromium's in-process channel: requests get an id, and the answer that comes
//! back with that id completes the request's future. Events (page loads, console output) are not used.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;

use futures::channel::oneshot;
use serde_json::Value;

type Answer = Result<Value, String>;

/// Requests waiting for their answer.
#[derive(Default)]
pub(crate) struct Cdp {
    next: Cell<i32>,
    pending: RefCell<HashMap<i32, oneshot::Sender<Answer>>>,
}

impl Cdp {
    /// A request's id and the future that answers it. Send `{"id", "method", "params"}` with that id.
    pub(crate) fn register(&self) -> (i32, impl Future<Output = Answer> + use<>) {
        let id = self.next.get() + 1;
        self.next.set(id);
        let (sender, receiver) = oneshot::channel();
        self.pending.borrow_mut().insert(id, sender);
        (id, async move {
            receiver
                .await
                .unwrap_or_else(|_| Err("the page went away".to_owned()))
        })
    }

    /// Forgets a request that could not be sent.
    pub(crate) fn cancel(&self, id: i32) {
        self.pending.borrow_mut().remove(&id);
    }

    /// Delivers the answer to request `id`.
    pub(crate) fn answer(&self, id: i32, success: bool, body: &[u8]) {
        let Some(sender) = self.pending.borrow_mut().remove(&id) else {
            return;
        };
        let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let _ = sender.send(if success {
            Ok(value)
        } else {
            Err(value["message"]
                .as_str()
                .unwrap_or("the browser refused the request")
                .to_owned())
        });
    }
}
