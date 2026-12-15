//! xctx-harness, the coding agent bundled in `shell/bin/harness`, run in xctx's terminal: it must start with no
//! credentials, draw its prompt, answer a command and quit on Ctrl-D. Skipped when the harness has not been built
//! (`mise run harness`). Its data goes to a temporary home, never the user's.

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use xctx_term::{TerminalConfig, TerminalSession};

const TIMEOUT: Duration = Duration::from_secs(20);

fn wait_for_text(session: &TerminalSession, predicate: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let text = session.snapshot().text();
        if predicate(&text) {
            return text;
        }
        assert!(Instant::now() < deadline, "timed out; screen was:\n{text}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn bundled_harness_runs_without_credentials() {
    let harness = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shell/bin/harness");
    if !harness.is_file() {
        eprintln!("skipped: {} is not built", harness.display());
        return;
    }
    let home = tempfile::tempdir().expect("temp home");
    let work = tempfile::tempdir().expect("temp work dir");
    let config = TerminalConfig::new(harness.to_string_lossy())
        .args(["--no-sync"])
        .cwd(work.path())
        .env("HOME", home.path().to_string_lossy())
        .env(
            "HYPOMNEMA_DATA_DIR",
            home.path().join("hypo").to_string_lossy(),
        )
        .env("XDG_DATA_HOME", home.path().join("data").to_string_lossy())
        .env(
            "XDG_CONFIG_HOME",
            home.path().join("config").to_string_lossy(),
        )
        .env("ANTHROPIC_API_KEY", "")
        .size(100, 30);
    let (tx, _events) = mpsc::channel();
    let session = TerminalSession::spawn(config, move |event| {
        let _ = tx.send(event);
    })
    .expect("spawn harness");

    // With no credentials it still opens, and says how to sign in from the chat. (xctx draws the prompt itself,
    // as a native composer, so there is no `❯` on the grid.)
    wait_for_text(&session, |text| text.contains("/login"));
    session.write(b"/help\r").expect("type /help");
    wait_for_text(&session, |text| {
        text.contains("Commands") && text.contains("Keys")
    });
    session.write(b"\x04").expect("Ctrl-D");
    assert!(
        session.wait_for_exit(TIMEOUT),
        "harness did not quit on Ctrl-D; screen was:\n{}",
        session.snapshot().text()
    );
}
