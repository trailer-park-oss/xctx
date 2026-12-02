//! omp agent panes: `omp --mode rpc-ui` run as a child process in the pane's folder, drawn natively by
//! `xctx-omp-view`'s [`OmpView`] (transcript, tool cards, composer, queue, approvals) instead of omp's terminal UI.
//!
//! The child starts off the UI thread; its frames are carried to the UI loop by a thread of their own and applied
//! to the pane's [`SessionModel`], which the view then shows. What the user does in the view arrives as
//! [`OmpIntent`]s and goes to the child as commands.
//!
//! The same session can move to omp's own terminal UI and back ([`Workspace::switch_omp_view`]): the running omp
//! is stopped first (it holds the session), then the other one resumes it (`--resume <id>`, or `--continue`, the
//! folder's latest session, when the id is not known).
//!
//! `omp` is looked up on the user's login-shell `PATH` (an app started from Finder only has launchd's). Set
//! `XCTX_OMP` to run another program instead (and `XCTX_OMP_ARGS` for its arguments, split on whitespace), such
//! as `fake-omp --fixture FILE` to replay a recorded session.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AnyElement, AppContext, Context, Entity, IntoElement, ParentElement, StyleRefinement, Styled,
    Subscription, Window, div,
};
use serde_json::Value;
use xctx_layout::PaneId;
use xctx_omp::{
    Command, CommandKind, Frame, Incoming, LaunchSpec, OmpClient, SessionModel, Started,
};
use xctx_omp_view::{ModelChoice, OmpIntent, OmpView};
use xctx_ui::Theme;

use crate::workspace::{Pane, PaneBody, Workspace};

/// Overrides the program omp panes run.
pub(crate) const OMP_ENV: &str = "XCTX_OMP";
/// Arguments for the [`OMP_ENV`] program, split on whitespace.
pub(crate) const OMP_ARGS_ENV: &str = "XCTX_OMP_ARGS";

/// How long the login shell may take to print its `PATH`.
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(3);

/// Where an omp pane's child is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OmpStatus {
    /// Its child is starting or shaking hands.
    Starting,
    /// Its child runs.
    Running,
    /// It could not start, or exited on its own with an error.
    Failed(String),
}

/// An omp agent pane.
pub(crate) struct OmpPane {
    pub(crate) view: Entity<OmpView>,
    model: SessionModel,
    client: Option<OmpClient>,
    pub(crate) status: OmpStatus,
    next_command: u64,
    /// The pane moves to omp's terminal UI once this child has exited.
    handover: bool,
    _intents: Subscription,
}

impl OmpPane {
    /// The id of the session omp runs, once it said and the session has something in it (omp saves a session
    /// only once it has a message, so an empty one cannot be resumed).
    fn session_id(&self) -> Option<String> {
        self.model
            .session
            .id
            .clone()
            .filter(|_| !self.model.entries.is_empty())
    }

    fn command_id(&mut self) -> String {
        self.next_command += 1;
        format!("xctx-{}", self.next_command)
    }

    /// Send `command` to the child. Fails when it does not run.
    fn send(&self, command: &Command) -> Result<(), String> {
        self.client
            .as_ref()
            .ok_or_else(|| "omp is not running".to_owned())?
            .send(command)
            .map_err(|e| e.to_string())
    }

    /// Show the current session in the view.
    fn refresh_view(&self, cx: &mut gpui::App) {
        let session = Arc::new(self.model.clone());
        self.view
            .update(cx, |view, cx| view.set_session(session, cx));
    }
}

/// The program, arguments and `PATH` an omp pane runs with. Blocks on the login shell: run it off the UI thread.
fn launch_spec(cwd: &Path, extra_args: &[String]) -> LaunchSpec {
    let path = merge_paths(login_shell_path(), std::env::var_os("PATH"));
    let (program, args) = match std::env::var_os(OMP_ENV).filter(|p| !p.is_empty()) {
        Some(program) => {
            let args = std::env::var(OMP_ARGS_ENV)
                .unwrap_or_default()
                .split_whitespace()
                .map(OsString::from)
                .collect();
            (PathBuf::from(program), args)
        }
        None => (
            find_program("omp", path.as_deref()).unwrap_or_else(|| PathBuf::from("omp")),
            Vec::new(),
        ),
    };
    let mut spec = LaunchSpec::new(program, cwd);
    spec.args = args;
    spec.args.extend(extra_args.iter().map(OsString::from));
    if let Some(path) = path {
        spec.env.push((OsString::from("PATH"), path));
    }
    spec
}

/// The user's shell, from `$SHELL`; zsh, macOS's default, when it is not set.
fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/zsh".to_owned())
}

/// The `PATH` the user's login shell sets up (where Homebrew, mise and the like add theirs); `None` when it
/// cannot be read in [`LOGIN_SHELL_TIMEOUT`].
fn login_shell_path() -> Option<OsString> {
    let mut child = Process::new(user_shell())
        .args(["-l", "-c", "printf %s \"$PATH\""])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + LOGIN_SHELL_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let out = out.trim();
    (!out.is_empty()).then(|| OsString::from(out))
}

/// `first` then the entries of `second` it lacks.
fn merge_paths(first: Option<OsString>, second: Option<OsString>) -> Option<OsString> {
    let mut entries: Vec<PathBuf> = Vec::new();
    for path in [first, second].into_iter().flatten() {
        for entry in std::env::split_paths(&path) {
            if !entry.as_os_str().is_empty() && !entries.contains(&entry) {
                entries.push(entry);
            }
        }
    }
    if entries.is_empty() {
        return None;
    }
    std::env::join_paths(entries).ok()
}

/// The first executable file named `name` on `path`.
fn find_program(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path?)
        .map(|dir| dir.join(name))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// The program and arguments that run omp's terminal UI with `args` through the login shell, which sets up the
/// `PATH` omp is found on: `$SHELL -l -c "exec omp ..."` (the [`OMP_ENV`] program instead of `omp` when set).
pub(crate) fn terminal_command(args: &[String]) -> (String, Vec<String>) {
    let shell = user_shell();
    let program = std::env::var(OMP_ENV)
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "omp".to_owned());
    let mut line = format!("exec {}", shell_quote(&program));
    for arg in args {
        line.push(' ');
        line.push_str(&shell_quote(arg));
    }
    (shell, vec!["-l".to_owned(), "-c".to_owned(), line])
}

/// `text` quoted for a POSIX shell: as it is when it is plain, else in single quotes.
fn shell_quote(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// The arguments that resume session `id` in omp, or the folder's latest session when it is not known.
pub(crate) fn resume_args(id: Option<&str>) -> Vec<String> {
    match id {
        Some(id) => vec!["--resume".to_owned(), id.to_owned()],
        None => vec!["--continue".to_owned()],
    }
}

/// Wait up to `timeout` for the job in front of `session`'s shell to end. Blocks: run it off the UI thread.
fn wait_for_prompt(session: &xctx_term::TerminalSession, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if session.foreground_program().is_none() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// What a failed start says, with what to do about a missing omp.
fn start_failure(spec: &LaunchSpec, error: &xctx_omp::OmpError) -> String {
    let program = spec.program.display();
    match error {
        xctx_omp::OmpError::Spawn { source, .. }
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            format!(
                "could not find {program}: install omp (github.com/can1357/oh-my-pi) or set {OMP_ENV}"
            )
        }
        other => format!("could not start {program}: {other}"),
    }
}

/// Why a child that exited on its own stopped: its code and the last line of its error output.
fn exit_reason(code: Option<i32>, stderr: &str) -> String {
    let code = code.map_or_else(
        || "was stopped by a signal".to_owned(),
        |c| format!("exited ({c})"),
    );
    match stderr.lines().rev().find(|line| !line.trim().is_empty()) {
        Some(line) => format!("omp {code}: {}", line.trim()),
        None => format!("omp {code}"),
    }
}

impl Workspace {
    /// A new omp pane `pane` working in `cwd`; its child starts in the background.
    /// `args` are added to omp's (to resume a session).
    pub(crate) fn spawn_omp(
        &mut self,
        pane: PaneId,
        cwd: PathBuf,
        args: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Pane {
        let workspace = cx.entity().downgrade();
        let view = cx.new(|cx| {
            let mut view = OmpView::new(Arc::new(SessionModel::new()), cx);
            view.set_location(&cwd.to_string_lossy(), cx);
            let files = workspace.clone();
            // Web links open in the tab's browser pane; mail links in the mail app.
            view.set_link_handler(Rc::new(move |url, window, cx| {
                if url.starts_with("http://") || url.starts_with("https://") {
                    let url = url.to_owned();
                    let _ = workspace.update(cx, |this, cx| this.open_in_browser(&url, window, cx));
                } else if url.starts_with("mailto:") {
                    cx.open_url(url);
                }
            }));
            let root = cwd.clone();
            view.set_open_file_handler(Rc::new(move |path, _, cx| {
                // `path` may end in `:line`; open the file itself with its default app.
                let file = path.split(':').next().unwrap_or(path);
                let file = root.join(file);
                let _ = files.update(cx, |this, cx| this.open_path(file, cx));
            }));
            view
        });
        let intents = cx.subscribe(&view, move |this, _, intent: &OmpIntent, cx| {
            this.omp_intent(pane, intent, cx);
        });
        self.boot_omp(pane, cwd.clone(), args, window, cx);
        Pane::new(
            PaneBody::Omp(Box::new(OmpPane {
                view,
                model: SessionModel::new(),
                client: None,
                status: OmpStatus::Starting,
                next_command: 0,
                handover: false,
                _intents: intents,
            })),
            Some(cwd),
        )
    }

    fn omp_pane_mut(&mut self, pane: PaneId) -> Option<&mut OmpPane> {
        match &mut self.pane_mut(pane)?.body {
            PaneBody::Omp(omp) => Some(omp),
            _ => None,
        }
    }

    /// Start the child of omp pane `pane` off the UI thread, then carry its frames into the pane until it exits
    /// or the pane closes.
    fn boot_omp(
        &mut self,
        pane: PaneId,
        cwd: PathBuf,
        args: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let started = executor
                .spawn(async move {
                    let spec = launch_spec(&cwd, &args);
                    let started = OmpClient::start(&spec);
                    (spec, started)
                })
                .await;
            let frames = this.update(cx, |this, cx| this.omp_attach(pane, started, cx));
            let Ok(Some(frames)) = frames else {
                return;
            };
            let (tx, mut rx) = mpsc::unbounded();
            // The client's frames arrive on a blocking channel; a thread of its own carries them over until the
            // child is gone or nothing reads them any more.
            let forwarded = std::thread::Builder::new()
                .name("xctx-omp-frames".into())
                .spawn(move || {
                    while let Ok(incoming) = frames.recv() {
                        if tx.unbounded_send(incoming).is_err() {
                            return;
                        }
                    }
                });
            if forwarded.is_err() {
                let _ = this.update(cx, |this, cx| {
                    this.error("could not read omp's output: no thread to read it on", cx);
                });
                return;
            }
            while let Some(first) = rx.next().await {
                let mut gone = false;
                // Everything that arrived by now is applied in one go, so the pane redraws once per wake.
                let applied = this.update_in(cx, |this, window, cx| {
                    let mut next = Some(first);
                    while let Some(incoming) = next.take() {
                        gone = matches!(incoming, Incoming::Exited { .. });
                        this.omp_incoming(pane, incoming, window, cx);
                        if gone {
                            break;
                        }
                        next = rx.try_recv().ok();
                    }
                    if let Some(omp) = this.omp_pane_mut(pane) {
                        omp.refresh_view(cx);
                    }
                });
                if gone || applied.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// Take over a started child (or its failure to start); returns the channel its frames arrive on.
    fn omp_attach(
        &mut self,
        pane: PaneId,
        (spec, started): (LaunchSpec, xctx_omp::Result<Started>),
        cx: &mut Context<Self>,
    ) -> Option<Receiver<Incoming>> {
        // The pane may have closed while omp started; dropping the client stops it.
        let omp = self.omp_pane_mut(pane)?;
        match started {
            Ok(started) => {
                omp.client = Some(started.client);
                omp.status = OmpStatus::Running;
                for frame in started.startup {
                    apply_frame(omp, frame, cx);
                }
                omp.refresh_view(cx);
                cx.notify();
                Some(started.frames)
            }
            Err(e) => {
                let message = start_failure(&spec, &e);
                // The pane's status line and the status bar say why; the view's exit banner is for a child that ran.
                omp.status = OmpStatus::Failed(message.clone());
                self.error(message, cx);
                cx.notify();
                None
            }
        }
    }

    /// Apply one thing from the child of omp pane `pane`. A clean exit (`/exit`) closes the pane, as a shell's
    /// does; any other exit stays on screen with its reason. Frames only change the pane's model, which its view
    /// shows once the batch is applied, so only an exit (which changes the pane's status line) redraws the
    /// workspace.
    fn omp_incoming(
        &mut self,
        pane: PaneId,
        incoming: Incoming,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(omp) = self.omp_pane_mut(pane) else {
            return;
        };
        match incoming {
            Incoming::Frame(frame) => apply_frame(omp, frame, cx),
            Incoming::Malformed(detail) => {
                let view = omp.view.clone();
                view.update(cx, |view, cx| view.malformed_frame(&detail, cx));
            }
            Incoming::Exited { code, stderr } => {
                omp.client = None;
                // Its requests died with it.
                omp.model.pending_ui.clear();
                if omp.handover {
                    let session = omp.session_id();
                    self.open_omp_terminal_in(pane, session, window, cx);
                    return;
                }
                if code == Some(0) {
                    self.close_pane_in(pane, window, cx);
                    return;
                }
                let reason = exit_reason(code, &stderr);
                omp.status = OmpStatus::Failed(reason.clone());
                let view = omp.view.clone();
                view.update(cx, |view, cx| view.client_exited(code, &stderr, cx));
                self.error(reason, cx);
                cx.notify();
            }
        }
    }

    /// Move omp pane `pane` between xctx's native view and omp's own terminal UI, on the same session.
    pub(crate) fn switch_omp_view(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(found) = self.pane_mut(pane) else {
            return;
        };
        let (started_as_omp, typed_omp) = (found.runs_omp, found.shows_omp_terminal());
        match &mut found.body {
            PaneBody::Omp(omp) => match &mut omp.client {
                // The child holds the session: stop it, and open the terminal UI once it exited.
                Some(client) => {
                    omp.handover = true;
                    omp.status = OmpStatus::Starting;
                    client.close_input();
                    cx.notify();
                }
                None => {
                    let session = omp.session_id();
                    self.open_omp_terminal_in(pane, session, window, cx);
                }
            },
            // omp typed at a shell's prompt: stop it, then open its session in the native view in the shell's place.
            PaneBody::Terminal(view) if !started_as_omp && typed_omp => {
                let session = Arc::clone(view.read(cx).session());
                let cwd = session.working_directory().or_else(|| found.cwd.clone());
                session.signal_foreground(libc::SIGTERM);
                let executor = cx.background_executor().clone();
                cx.spawn_in(window, async move |this, cx| {
                    let stopped = executor
                        .spawn(async move { wait_for_prompt(&session, Duration::from_secs(5)) })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        if !stopped {
                            this.error("omp did not stop; quit it in its pane first", cx);
                            return;
                        }
                        this.open_native_omp_in_place(pane, cwd, window, cx);
                    });
                })
                .detach();
            }
            PaneBody::Terminal(view) if started_as_omp => {
                // Take the pane off the terminal's events (its exit must not close the pane), stop omp, then
                // resume its latest session in the native view.
                let session = Arc::clone(view.read(cx).session());
                found.detach_events();
                let cwd = found.cwd.clone();
                let executor = cx.background_executor().clone();
                cx.spawn_in(window, async move |this, cx| {
                    executor
                        .spawn(async move {
                            session.shutdown_and_wait(Duration::from_secs(5));
                        })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        let cwd = cwd.unwrap_or_else(|| PathBuf::from("/"));
                        let native = this.spawn_omp(pane, cwd, resume_args(None), window, cx);
                        this.replace_pane(pane, native, window, cx);
                    });
                })
                .detach();
            }
            _ => {}
        }
    }

    /// Put the native omp view in place of shell pane `pane` (the shell, whose omp was stopped, ends with it), continuing the latest session of `cwd`.
    fn open_native_omp_in_place(
        &mut self,
        pane: PaneId,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = cwd.unwrap_or_else(|| PathBuf::from("/"));
        let native = self.spawn_omp(pane, cwd, resume_args(None), window, cx);
        self.replace_pane(pane, native, window, cx);
    }

    /// Replace omp pane `pane` with omp's terminal UI resuming `session` (the folder's latest when `None`).
    fn open_omp_terminal_in(
        &mut self,
        pane: PaneId,
        session: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.pane_mut(pane).and_then(|p| p.cwd.clone());
        // A session with nothing in it was never saved: start a fresh one.
        let args = session.map_or_else(Vec::new, |id| resume_args(Some(&id)));
        if let Some(terminal) = self.spawn_omp_terminal(pane, cwd, &args, window, cx) {
            self.replace_pane(pane, terminal, window, cx);
        }
    }

    /// Send what the user did in the view of omp pane `pane` to its child.
    fn omp_intent(&mut self, pane: PaneId, intent: &OmpIntent, cx: &mut Context<Self>) {
        let Some(omp) = self.omp_pane_mut(pane) else {
            return;
        };
        let command = intent.command();
        let result = match intent {
            // An answer carries the request's id; the request no longer waits once it is sent.
            OmpIntent::Answer { .. } => omp.send(&command).map(|()| {
                if let Some(id) = command.as_value().get("id").and_then(Value::as_str) {
                    omp.model.resolve_ui(id);
                }
            }),
            _ => {
                let id = omp.command_id();
                omp.send(&command.with_id(id))
            }
        };
        // The view shows the change; the workspace draws nothing of it.
        omp.refresh_view(cx);
        if let Err(e) = result {
            self.error(format!("could not send to omp: {e}"), cx);
        }
    }

    /// The content of omp pane `omp`: a status line while it starts or after it failed, over the view.
    pub(crate) fn render_omp(&self, omp: &OmpPane, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let status = match &omp.status {
            OmpStatus::Starting => Some(("starting omp…".to_owned(), theme.text_subtle)),
            OmpStatus::Failed(reason) => Some((reason.clone(), theme.danger)),
            OmpStatus::Running => None,
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .children(status.map(|(text, color)| {
                div()
                    .flex_none()
                    .px(Theme::SPACE_3)
                    .py(Theme::SPACE_1)
                    .text_size(Theme::TEXT_SM)
                    .text_color(color)
                    .child(text)
            }))
            // Cached: the view redraws when it notifies (a new session, its own state), not every time the
            // workspace does.
            .child(
                div().flex_1().min_h_0().child(
                    omp.view
                        .clone()
                        .cached(StyleRefinement::default().size_full()),
                ),
            )
            .into_any_element()
    }
}

/// Apply `frame` to the pane's model, and do what it asks: send its follow-up commands, open login pages, offer
/// the model picker's choices.
fn apply_frame(omp: &mut OmpPane, frame: Frame, cx: &mut gpui::App) {
    if let Frame::Response(response) = &frame
        && response.kind() == CommandKind::GetModelPicker
        && response.success
    {
        let choices = ModelChoice::from_picker(&response.data);
        omp.view
            .update(cx, |view, cx| view.set_model_choices(choices, cx));
    }
    for effect in omp.model.apply(frame) {
        match effect {
            // A child that stopped reading is reported by its exit.
            xctx_omp::Effect::Send(command) => {
                let _ = omp.send(&command);
            }
            xctx_omp::Effect::OpenUrl(url) => cx.open_url(&url),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_merge_without_duplicates() {
        let merged = merge_paths(
            Some(OsString::from("/opt/homebrew/bin:/usr/bin")),
            Some(OsString::from("/usr/bin:/bin")),
        );
        assert_eq!(
            merged,
            Some(OsString::from("/opt/homebrew/bin:/usr/bin:/bin"))
        );
        assert_eq!(merge_paths(None, None), None);
    }

    #[test]
    fn programs_are_found_on_the_path() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let program = dir.path().join("omp");
        std::fs::write(&program, "#!/bin/sh\n")?;
        let path = OsString::from(format!("/nonexistent:{}", dir.path().display()));
        assert_eq!(find_program("omp", Some(&path)), None);
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))?;
        assert_eq!(find_program("omp", Some(&path)), Some(program));
        Ok(())
    }

    #[test]
    fn the_terminal_ui_runs_through_the_login_shell() {
        let (_, args) = terminal_command(&resume_args(Some("ab12")));
        assert_eq!(args[0], "-l");
        assert!(args[2].ends_with(" --resume ab12"), "{}", args[2]);
        assert!(terminal_command(&resume_args(None)).1[2].ends_with(" --continue"));
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("/opt/bin/omp"), "/opt/bin/omp");
    }

    #[test]
    fn an_exit_says_why() {
        assert_eq!(exit_reason(Some(1), "boom\n\n"), "omp exited (1): boom");
        assert_eq!(exit_reason(None, ""), "omp was stopped by a signal");
    }
}
