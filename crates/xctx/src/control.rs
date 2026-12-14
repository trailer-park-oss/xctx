//! The app's control socket: how programs running in its terminals (the coding agent, scripts, an MCP server)
//! ask the app to do things, such as driving a page in the browser pane.
//!
//! One JSON request per line, `{"id": 1, "method": "navigate", "params": {…}}`, answered by one line,
//! `{"id": 1, "result": …}` or `{"id": 1, "error": "…"}`. The socket lives in a folder only the user can enter,
//! is itself user-only, and every connection's peer must be the same user. Its path is handed to each terminal
//! in `XCTX_CONTROL`; a program outside the app has no way to find it.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use futures::channel::{mpsc, oneshot};
use serde_json::{Value, json};

/// One request, with where its answer goes.
pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) params: Value,
    pub(crate) reply: oneshot::Sender<Result<Value, String>>,
}

/// Opens the control socket and answers on connection threads, handing each request to the app's main thread
/// through the returned receiver. Returns the socket's path.
pub(crate) fn start() -> std::io::Result<(PathBuf, mpsc::UnboundedReceiver<Request>)> {
    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    let dir = PathBuf::from(format!("/tmp/xctx-{uid}"));
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    remove_dead_sockets(&dir);
    let path = dir.join(format!("{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let (sender, receiver) = mpsc::unbounded();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if !same_user(&stream) {
                continue;
            }
            let sender = sender.clone();
            std::thread::spawn(move || serve(stream, sender));
        }
    });
    Ok((path, receiver))
}

/// Sockets left behind by instances of the app that are no longer running.
fn remove_dead_sockets(dir: &std::path::Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".sock"))
            .and_then(|p| p.parse::<i32>().ok())
        else {
            continue;
        };
        // SAFETY: signal 0 only checks that the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if !alive {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether the process on the other end of `stream` runs as this user.
fn same_user(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: `getpeereid` fills the two integers for a connected socket.
    let ok = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0;
    // SAFETY: `getuid` has no preconditions.
    ok && uid == unsafe { libc::getuid() }
}

/// Reads requests from one connection and writes their answers, one at a time.
fn serve(stream: UnixStream, sender: mpsc::UnboundedSender<Request>) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(request) => answer(&request, &sender),
            Err(e) => json!({ "id": null, "error": format!("not valid JSON: {e}") }),
        };
        if writeln!(writer, "{reply}").is_err() {
            return;
        }
    }
}

fn answer(request: &Value, sender: &mpsc::UnboundedSender<Request>) -> Value {
    let id = request["id"].clone();
    let Some(method) = request["method"].as_str() else {
        return json!({ "id": id, "error": "the request has no `method`" });
    };
    let (reply, answer) = oneshot::channel();
    let sent = sender.unbounded_send(Request {
        method: method.to_owned(),
        params: request["params"].clone(),
        reply,
    });
    if sent.is_err() {
        return json!({ "id": id, "error": "the app is shutting down" });
    }
    match futures::executor::block_on(answer) {
        Ok(Ok(result)) => json!({ "id": id, "result": result }),
        Ok(Err(error)) => json!({ "id": id, "error": error }),
        Err(_) => json!({ "id": id, "error": "the app dropped the request" }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_request_gets_the_apps_answer_and_a_bad_one_gets_an_error() {
        let (path, mut requests) = start().expect("socket");
        let app = std::thread::spawn(move || {
            // Stand in for the app's main thread: answer two requests.
            for _ in 0..2 {
                let request =
                    futures::executor::block_on(futures::StreamExt::next(&mut requests)).unwrap();
                let answer = if request.method == "fail" {
                    Err("nope".to_owned())
                } else {
                    Ok(json!({ "echo": request.params }))
                };
                let _ = request.reply.send(answer);
            }
        });
        let mut stream = UnixStream::connect(&path).unwrap();
        writeln!(stream, r#"{{"id":1,"method":"ping","params":{{"a":1}}}}"#).unwrap();
        writeln!(stream, r#"{{"id":2,"method":"fail"}}"#).unwrap();
        writeln!(stream, "garbage").unwrap();
        writeln!(stream, r#"{{"id":3}}"#).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        let lines: Vec<Value> = out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines[0],
            json!({ "id": 1, "result": { "echo": { "a": 1 } } })
        );
        assert_eq!(lines[1], json!({ "id": 2, "error": "nope" }));
        assert!(
            lines[2]["error"]
                .as_str()
                .unwrap()
                .contains("not valid JSON")
        );
        assert!(lines[3]["error"].as_str().unwrap().contains("no `method`"));
        app.join().unwrap();
        let _ = std::fs::remove_file(path);
    }
}
