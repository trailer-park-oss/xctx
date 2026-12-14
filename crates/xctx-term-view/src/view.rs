//! The GPUI view that draws a terminal session and feeds it input.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{collections::HashMap, hash::Hash, hash::Hasher};

use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{
    AnimationExt as _, AnyElement, App, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase,
    Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, Hitbox, HitboxBehavior, Hsla,
    Image, ImageFormat, KeyBinding, KeyDownEvent, ModifiersChangedEvent, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, NoAction, Pixels, Point, Render, RenderImage, Rgba, ScrollDelta,
    ScrollEvent, ShapedLine, StrikethroughStyle, Subscription, Task, TextAlign, TextRun,
    TouchPhase, UnderlineStyle, WeakEntity, Window, canvas, div, fill, outline, point, prelude::*,
    px, size,
};
use xctx_term::input::{
    self, MouseButton as TermMouseButton, MouseEvent as TermMouseEvent, MouseEventKind,
};
use xctx_term::{
    CellFlags, CursorShape, GridSnapshot, LinkSpan, MouseReporting, SelectionMode, Side, TermError,
    TermSize, TerminalConfig, TerminalEvent, TerminalLink, TerminalLinkKind, TerminalModes,
    TerminalSession, ViewportPoint,
};
use xctx_ui::motion::{OVERLAY_DURATION, enter_animation};
use xctx_ui::{Icon, IconName, IconSize, MotionSettings, Theme, offset_px, opacity_for};

use crate::grid::{
    CellMetrics, TextSegment, UnderlineKind, background_runs, scrollback_thumb, selection_ranges,
    text_segments,
};
use crate::keys::key_event_for_keystroke;
use crate::popup::CompletionPopup;
use crate::theme::{DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MIN_FONT_SIZE, TerminalFont, TerminalTheme};

/// What a [`TerminalView`] tells its parent. Subscribe with `cx.subscribe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalViewEvent {
    /// The program set the window title; an empty string when it reset the title.
    TitleChanged(String),
    /// The program rang the bell.
    Bell,
    /// The program exited, with its exit code; `None` when it was killed by a signal or the
    /// status could not be collected. The view stays open and keeps showing the last screen.
    Exited(Option<i32>),
    /// The view gained keyboard focus.
    Focused,
    /// The user Cmd+clicked a URL, OSC 8 hyperlink, or file path in the terminal.
    OpenLink {
        /// The raw matched token or URI.
        target: String,
        /// How the link should be interpreted.
        kind: TerminalLinkKind,
        /// The terminal's live current working directory when clicked, if known.
        working_dir: Option<PathBuf>,
    },
}

/// A button press reported to the program, whose motion and release are reported too.
#[derive(Debug, Clone, Copy)]
struct ReportedPress {
    button: TermMouseButton,
    last_point: ViewportPoint,
}

/// Width of the bar and underline cursors.
const CURSOR_LINE_WIDTH: Pixels = px(2.0);

/// Width of the scrollback indicator thumb and its gap from the right edge.
const THUMB_WIDTH: Pixels = px(4.0);
const THUMB_INSET: Pixels = px(2.0);
const THUMB_MIN_HEIGHT: Pixels = px(16.0);

/// The key context of a focused terminal view.
const KEY_CONTEXT: &str = "Terminal";

/// Registers the key bindings the terminal view needs; call it once at startup, after any window-level bindings.
///
/// Tab and Shift-Tab are bound to nothing in the terminal's key context. A window-level binding for them, such as
/// the focus movement gpui-component's root adds, would otherwise take the key before the terminal sees it, and
/// the shell would never get the Tab it completes on.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", NoAction, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", NoAction, Some(KEY_CONTEXT)),
    ]);
}

/// A terminal pane: draws an [`xctx_term::TerminalSession`] and sends it keys, mouse, paste,
/// focus changes and resizes.
///
/// The PTY is resized to whatever whole number of cells fits the view's bounds each time they
/// change. Mouse input goes to the program when it asked for mouse reports (hold Shift to
/// select instead); otherwise dragging selects, double-click selects a word, triple-click a
/// line, and the wheel scrolls the scrollback. Cmd+C copies the selection and Cmd+V pastes;
/// other Command chords are left for the app's key bindings.
pub struct TerminalView {
    session: Arc<TerminalSession>,
    pub(crate) focus_handle: FocusHandle,
    font: TerminalFont,
    theme: TerminalTheme,
    /// Cleared when a wakeup is handled, so the session sends the next one.
    wakeup_pending: Arc<AtomicBool>,
    /// Cell size used for the last frame.
    metrics: Option<CellMetrics>,
    /// Bounds of the grid in the last frame.
    bounds: Option<Bounds<Pixels>>,
    /// The size last sent to the session.
    grid_size: TermSize,
    /// The snapshot drawn last, reused until the session's generation or the grid size
    /// changes (see [`snapshot_is_current`]). Every change to what the snapshot holds (output,
    /// resize, scrolling, selection) bumps the session's generation; theme, font, focus and
    /// hover are applied when the frame is laid out, so they need no new snapshot.
    snapshot: Option<GridSnapshot>,
    /// SVGs rasterized once for the image painter. Decoding during paint is asynchronous and
    /// cannot complete while each frame creates a fresh image source.
    graphic_images: HashMap<u64, Option<Arc<RenderImage>>>,
    /// Whether a left-button selection drag is in progress. The selection starts on mouse-down,
    /// so it stays anchored to the text under the pointer while output scrolls the screen.
    selection_dragging: bool,
    reported_press: Option<ReportedPress>,
    /// The cell of the last hover motion report, so each cell is reported once.
    last_hover_point: Option<ViewportPoint>,
    /// The cell currently under the pointer (when hovered), for Cmd+hover link underlines.
    pointer_cell: Option<ViewportPoint>,
    /// The clickable link currently highlighted while Cmd is held over a path or URL.
    hovered_link: Option<TerminalLink>,
    /// Fraction of a line scrolled but not applied yet.
    scroll_remainder: f32,
    /// The completion list the shell offered for the word under the cursor, while it is shown.
    completion: Option<CompletionPopup>,
    /// Counts the popups shown, to tell one from the next.
    completion_generation: u64,
    /// Native harness UI state (`OSC 7772`): floating status dock and collapsible thinking/tool cards.
    harness_status: Option<xctx_term::HarnessStatus>,
    harness_composer: xctx_term::HarnessComposer,
    harness_picker: Option<xctx_term::HarnessPicker>,
    /// Wheel travel not yet turned into a picker step.
    harness_picker_scroll: f32,
    harness_cards: Vec<xctx_term::HarnessCard>,
    open_harness_card: Option<String>,
    /// Preserved top transcript line across an inline collapsible toggle while scrolled up.
    pending_scroll_top: Option<usize>,
    _event_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TerminalViewEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TerminalView {
    /// Starts `config.program` on a new PTY and returns a view of it.
    ///
    /// The theme's default foreground and background are copied into `config` so programs
    /// that query them see the colours the view draws with. `config.cols` and `config.rows`
    /// are only the size until the view is first laid out.
    pub fn spawn(
        mut config: TerminalConfig,
        mut font: TerminalFont,
        theme: TerminalTheme,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, TermError> {
        font.resolve_for_window(window);
        theme.apply_to_config(&mut config);
        let metrics = cell_metrics(&font, window);
        let (cell_width, cell_height) = metrics.cell_size_pixels();
        config.size = config.size.with_cell_size(cell_width, cell_height);
        let grid_size = config.size;

        let (sender, receiver) = futures::channel::mpsc::unbounded();
        let wakeup_pending = Arc::new(AtomicBool::new(false));
        let session_wakeup_pending = Arc::clone(&wakeup_pending);
        let session = TerminalSession::spawn(config, move |event| {
            // Coalesce wakeups: one is enough until the view has handled it.
            if matches!(event, TerminalEvent::Wakeup)
                && session_wakeup_pending.swap(true, Ordering::AcqRel)
            {
                return;
            }
            let _ = sender.unbounded_send(event);
        })?;

        Ok(cx.new(|cx| {
            Self::new(
                Arc::new(session),
                receiver,
                wakeup_pending,
                font,
                theme,
                grid_size,
                window,
                cx,
            )
        }))
    }

    /// Replace the colours this terminal draws with and repaint.
    pub fn set_theme(&mut self, theme: TerminalTheme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        session: Arc<TerminalSession>,
        mut events: UnboundedReceiver<TerminalEvent>,
        wakeup_pending: Arc<AtomicBool>,
        font: TerminalFont,
        theme: TerminalTheme,
        grid_size: TermSize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            cx.on_focus_in(&focus_handle, window, |view, _window, cx| {
                view.focus_changed(true, cx);
            }),
            cx.on_focus_out(&focus_handle, window, |view, _event, _window, cx| {
                view.focus_changed(false, cx);
            }),
        ];

        let event_task = cx.spawn(async move |view: WeakEntity<Self>, cx| {
            while let Some(event) = events.next().await {
                let mut batch = vec![event];
                while let Ok(event) = events.try_recv() {
                    batch.push(event);
                }
                let handled = view.update(cx, |view, cx| {
                    for event in batch {
                        view.handle_terminal_event(event, cx);
                    }
                });
                if handled.is_err() {
                    break;
                }
            }
        });

        Self {
            session,
            focus_handle,
            font,
            theme,
            wakeup_pending,
            metrics: None,
            bounds: None,
            grid_size,
            snapshot: None,
            graphic_images: HashMap::new(),
            selection_dragging: false,
            reported_press: None,
            last_hover_point: None,
            pointer_cell: None,
            hovered_link: None,
            scroll_remainder: 0.0,
            completion: None,
            completion_generation: 0,
            harness_status: None,
            harness_composer: xctx_term::HarnessComposer::default(),
            harness_picker: None,
            harness_picker_scroll: 0.0,
            harness_cards: Vec::new(),
            open_harness_card: None,
            pending_scroll_top: None,
            _event_task: event_task,
            _subscriptions: subscriptions,
        }
    }

    /// Adjusts the font size by `delta` px (clamped to [`MIN_FONT_SIZE`]..=[`MAX_FONT_SIZE`]).
    pub fn adjust_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        let next = (self.font.size + delta).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if (next - self.font.size).abs() > f32::EPSILON {
            self.font.size = next;
            cx.notify();
        }
    }

    /// Resets the terminal font size to [`DEFAULT_FONT_SIZE`].
    pub fn reset_font_size(&mut self, cx: &mut Context<Self>) {
        if (self.font.size - DEFAULT_FONT_SIZE).abs() > f32::EPSILON {
            self.font.size = DEFAULT_FONT_SIZE;
            cx.notify();
        }
    }

    /// Current terminal font size in pixels.
    pub fn font_size(&self) -> f32 {
        self.font.size
    }

    /// The session this view draws, for its pid, title, exit status or to write to it.
    pub fn session(&self) -> &Arc<TerminalSession> {
        &self.session
    }

    /// Copies the selected text to the clipboard. Returns whether there was a selection to
    /// copy.
    pub fn copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        match self.session.selected_text() {
            Some(text) if !text.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                true
            }
            _ => false,
        }
    }

    /// Pastes the clipboard's text into the program, bracketed when the program asked for
    /// bracketed paste. Does nothing when the clipboard holds no text.
    pub fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        match text {
            Some(text) if !text.is_empty() => {
                let modes = self.session.modes();
                self.write_input(&input::encode_paste(&text, modes.bracketed_paste), cx);
            }
            _ if self.harness_status.is_some() => {
                // Non-text clipboard item (e.g. screenshot/image) while harness is active:
                // forward Ctrl-V so harness reads the macOS pasteboard image directly.
                self.write_input(b"\x16", cx);
            }
            _ => {}
        }
    }

    /// Types dropped files into the program as shell-quoted paths (see
    /// [`shell_quote_paths`]), going through the paste route, and focuses the view.
    fn on_external_paths_drop(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        let text = shell_quote_paths(paths.paths());
        if text.is_empty() {
            return;
        }
        let modes = self.session.modes();
        self.write_input(&input::encode_paste(&text, modes.bracketed_paste), cx);
    }

    fn handle_terminal_event(&mut self, event: TerminalEvent, cx: &mut Context<Self>) {
        match event {
            TerminalEvent::Wakeup => {
                self.wakeup_pending.store(false, Ordering::Release);
                cx.notify();
            }
            TerminalEvent::TitleChanged(title) => {
                cx.emit(TerminalViewEvent::TitleChanged(title.unwrap_or_default()));
            }
            TerminalEvent::Bell => cx.emit(TerminalViewEvent::Bell),
            TerminalEvent::ClipboardStore(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            TerminalEvent::Completion(completion) => {
                self.completion_generation += 1;
                self.completion =
                    Some(CompletionPopup::new(completion, self.completion_generation));
                cx.notify();
            }
            TerminalEvent::HarnessUi(ui_event) => {
                match ui_event {
                    xctx_term::HarnessUiEvent::Status(status) => {
                        self.harness_status = Some(status);
                    }
                    xctx_term::HarnessUiEvent::Card(card) => {
                        if let Some(existing) =
                            self.harness_cards.iter_mut().find(|c| c.id == card.id)
                        {
                            *existing = card;
                        } else {
                            self.harness_cards.push(card);
                            if self.harness_cards.len() > 64 {
                                self.harness_cards.remove(0);
                            }
                        }
                    }
                    xctx_term::HarnessUiEvent::Composer(composer) => {
                        self.harness_composer = composer;
                        if let Some(top_line) = self.pending_scroll_top.take() {
                            let target_offset =
                                self.session.history_size().saturating_sub(top_line);
                            let current = self.session.display_offset();
                            let delta = target_offset as i32 - current as i32;
                            if delta != 0 {
                                self.session.scroll_lines(delta);
                            }
                        }
                    }
                    xctx_term::HarnessUiEvent::Picker(picker) => {
                        self.harness_picker = picker;
                    }
                    xctx_term::HarnessUiEvent::Clear => {
                        self.harness_status = None;
                        self.harness_composer = xctx_term::HarnessComposer::default();
                        self.harness_picker = None;
                        self.harness_cards.clear();
                        self.open_harness_card = None;
                    }
                }
                cx.notify();
            }
            TerminalEvent::Exited(status) => {
                self.completion = None;
                self.harness_status = None;
                self.harness_composer = xctx_term::HarnessComposer::default();
                self.harness_picker = None;
                self.harness_cards.clear();
                self.open_harness_card = None;
                cx.emit(TerminalViewEvent::Exited(status.and_then(|s| s.code())));
                cx.notify();
            }
        }
    }

    fn focus_changed(&mut self, focused: bool, cx: &mut Context<Self>) {
        if let Some(report) = input::encode_focus(focused, &self.session.modes()) {
            // A program that has exited no longer reads input; nothing to report then.
            let _ = self.session.write(&report);
        }
        if focused {
            cx.emit(TerminalViewEvent::Focused);
        } else if self.completion.take().is_some() {
            cx.notify();
        }
        cx.notify();
    }

    /// Sends typed or pasted input, returning the viewport to the live screen first.
    fn write_input(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if self.session.display_offset() > 0 {
            self.session.scroll_to_bottom();
            cx.notify();
        }
        // Writing fails only once the program has gone; the keystroke is dropped then.
        let _ = self.session.write(bytes);
    }

    fn write_report(&self, bytes: Option<Vec<u8>>) {
        if let Some(bytes) = bytes {
            let _ = self.session.write(&bytes);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if self.completion.is_some() && self.completion_key(event, cx) {
            return;
        }
        let modifiers = keystroke.modifiers;
        if modifiers.platform {
            if !modifiers.control && !modifiers.alt && !modifiers.shift {
                match keystroke.key.as_str() {
                    "c" => {
                        if self.copy_selection(cx) {
                            cx.stop_propagation();
                        }
                    }
                    "v" => {
                        self.paste_clipboard(cx);
                        cx.stop_propagation();
                    }
                    "a" => {
                        self.session.select_all();
                        cx.notify();
                        cx.stop_propagation();
                    }
                    // macOS line editing: Cmd+Backspace kills to line start (Ctrl+U),
                    // Cmd+Delete kills to line end (Ctrl+K), Cmd+Left/Right jump to line start/end.
                    key if macos_cmd_edit_bytes(key).is_some() => {
                        if let Some(bytes) = macos_cmd_edit_bytes(key) {
                            self.write_input(bytes, cx);
                            cx.stop_propagation();
                        }
                    }
                    "up" => {
                        self.session.scroll_to_top();
                        cx.notify();
                        cx.stop_propagation();
                    }
                    "down" => {
                        self.session.scroll_to_bottom();
                        cx.notify();
                        cx.stop_propagation();
                    }
                    "=" | "+" => {
                        self.adjust_font_size(1.0, cx);
                        cx.stop_propagation();
                    }
                    "-" => {
                        self.adjust_font_size(-1.0, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            } else if !modifiers.control && !modifiers.alt && modifiers.shift {
                match keystroke.key.as_str() {
                    // Cmd+Shift+K clears scrollback history and redraws the screen (Cmd+K opens the palette).
                    "k" => {
                        self.session.clear_history();
                        self.write_input(&[0x0c], cx);
                        cx.notify();
                        cx.stop_propagation();
                    }
                    // Cmd+Shift+0 (or Cmd++) resets / zooms font size without colliding with Cmd+0 (Home).
                    "0" | ")" => {
                        self.reset_font_size(cx);
                        cx.stop_propagation();
                    }
                    "=" | "+" => {
                        self.adjust_font_size(1.0, cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }
            return;
        }

        let modes = self.session.modes();

        // Standard terminal scrollback navigation (Shift+PageUp/PageDown/Home/End).
        if modifiers.shift
            && !modifiers.control
            && !modifiers.alt
            && modes.mouse_reporting == MouseReporting::Off
            && !modes.alternate_scroll
        {
            match keystroke.key.as_str() {
                "pageup" => {
                    self.session.scroll_page(1);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "pagedown" => {
                    self.session.scroll_page(-1);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "home" => {
                    self.session.scroll_to_top();
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                "end" => {
                    self.session.scroll_to_bottom();
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // macOS Option+Left / Option+Right / Option+Delete word navigation & editing in legacy mode:
        // send standard Meta-b / Meta-f / Meta-d so zsh/bash/fish/readline work out of the box.
        if modifiers.alt
            && !modifiers.control
            && !modifiers.shift
            && modes.kitty_keyboard.is_empty()
            && let Some(bytes) = macos_alt_word_bytes(keystroke.key.as_str())
        {
            cx.stop_propagation();
            self.write_input(bytes, cx);
            return;
        }

        let Some(key_event) =
            key_event_for_keystroke(keystroke, event.is_held, window.capslock().on)
        else {
            return;
        };
        let Some(bytes) = input::encode_key(&key_event, &modes) else {
            return;
        };
        cx.stop_propagation();
        self.write_input(&bytes, cx);
    }

    /// A key pressed while the completion popup is open. Up, Down, Tab and Shift-Tab move the highlight, Enter
    /// accepts it and Escape closes the popup; each is handled here and returns `true`. Any other key closes the
    /// popup and goes on to the shell as usual, so typing never gets in its way.
    fn completion_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let plain = !modifiers.control && !modifiers.alt && !modifiers.platform;
        let Some(popup) = self.completion.as_mut() else {
            return false;
        };
        match (keystroke.key.as_str(), modifiers.shift, plain) {
            ("down", false, true) | ("tab", false, true) => popup.move_selection(1),
            ("up", false, true) | ("tab", true, true) => popup.move_selection(-1),
            ("enter", false, true) => {
                let selected = popup.selected;
                self.accept_completion(selected, cx);
                cx.stop_propagation();
                return true;
            }
            ("escape", _, _) => self.completion = None,
            _ => {
                self.completion = None;
                cx.notify();
                return false;
            }
        }
        cx.stop_propagation();
        cx.notify();
        true
    }

    /// Replaces the word being completed with item `index` of the popup, by typing that into the shell, and closes
    /// the popup.
    fn accept_completion(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(popup) = self.completion.take() else {
            return;
        };
        if let Some(bytes) = popup.bytes_for(index) {
            self.write_input(&bytes, cx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_latest_harness_card(&mut self, cx: &mut Context<Self>) {
        self.write_input(b"\x0f", cx);
    }

    /// Send when idle; while the agent works, steer with typed text or stop with none.
    pub(crate) fn submit_harness_input(&mut self, cx: &mut Context<Self>) {
        let busy = self
            .harness_status
            .as_ref()
            .is_some_and(|s| !s.busy.is_empty());
        let empty = self.harness_composer.text.trim().is_empty();
        let modal = !self.harness_composer.modal_title.is_empty();
        self.write_input(
            if busy && empty && !modal {
                b"\x1b"
            } else {
                b"\r"
            },
            cx,
        );
    }

    pub(crate) fn open_harness_model_picker(&mut self, cx: &mut Context<Self>) {
        self.run_harness_picker_command(b"/model\r", cx);
    }

    pub(crate) fn open_harness_thinking_picker(&mut self, cx: &mut Context<Self>) {
        self.run_harness_picker_command(b"/think\r", cx);
    }

    fn run_harness_picker_command(&mut self, cmd: &[u8], cx: &mut Context<Self>) {
        if self.harness_picker.is_some() {
            self.write_input(b"\x1b", cx);
            return;
        }
        // Works mid-turn too: the harness opens these pickers while the agent runs and
        // applies the choice when the turn ends.
        if self.harness_composer.text.is_empty() && self.harness_composer.modal_title.is_empty() {
            self.write_input(cmd, cx);
        }
    }

    pub(crate) fn select_harness_picker_row(&mut self, visible_row: usize, cx: &mut Context<Self>) {
        let Some(picker) = &self.harness_picker else {
            return;
        };
        let current = picker
            .items
            .iter()
            .position(|item| item.selected)
            .unwrap_or(0);
        let delta = visible_row as isize - current as isize;
        let mut seq = Vec::with_capacity(delta.unsigned_abs() * 3 + 1);
        let arrow: &[u8] = if delta < 0 { b"\x1b[A" } else { b"\x1b[B" };
        for _ in 0..delta.unsigned_abs() {
            seq.extend_from_slice(arrow);
        }
        seq.push(b'\r');
        self.write_input(&seq, cx);
    }

    pub(crate) fn cancel_harness_picker(&mut self, cx: &mut Context<Self>) {
        self.write_input(b"\x1b", cx);
    }

    /// Close an open picker (a click landed outside it). Returns whether one was open.
    pub(crate) fn dismiss_harness_picker(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.harness_picker.is_some();
        if open {
            self.cancel_harness_picker(cx);
        }
        open
    }

    /// Wheel over a picker: the harness owns the list, so each notch becomes an arrow key.
    pub(crate) fn scroll_harness_picker(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if event.touch_phase == TouchPhase::Started {
            self.harness_picker_scroll = 0.0;
        }
        let rows = match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(pixels) => pixels.y / (window.line_height() * 1.2),
        };
        self.harness_picker_scroll += rows;
        let steps = self.harness_picker_scroll.trunc();
        self.harness_picker_scroll -= steps;
        if steps == 0.0 {
            return;
        }
        // Content follows the fingers: a positive delta scrolls up the list.
        let arrow: &[u8] = if steps > 0.0 { b"\x1b[A" } else { b"\x1b[B" };
        let seq = arrow.repeat(steps.abs() as usize);
        self.write_input(&seq, cx);
    }

    /// Set the reasoning level from the bar's effort track.
    pub(crate) fn set_harness_thinking(&mut self, level: &str, cx: &mut Context<Self>) {
        if !self.harness_composer.text.is_empty() {
            return;
        }
        let mut seq = Vec::new();
        if self.harness_picker.is_some() || !self.harness_composer.modal_title.is_empty() {
            seq.push(0x1b); // close whatever is open first
        }
        seq.extend_from_slice(format!("/think {level}\r").as_bytes());
        self.write_input(&seq, cx);
    }

    fn update_hovered_link(&mut self, modifiers: gpui::Modifiers, cx: &mut Context<Self>) {
        let next = if !self.selection_dragging {
            let link = self.pointer_cell.and_then(|pt| self.session.link_at(pt));
            match link {
                Some(l) if l.target == "xctx://toggle" || l.target.starts_with("xctx://card/") => {
                    Some(l)
                }
                Some(l) if modifiers.platform && !modifiers.control && !modifiers.alt => Some(l),
                _ => None,
            }
        } else {
            None
        };
        if next != self.hovered_link {
            self.hovered_link = next;
            cx.notify();
        }
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_hovered_link(event.modifiers, cx);
    }

    fn point_for(&self, position: Point<Pixels>) -> Option<(ViewportPoint, Side)> {
        let bounds = self.bounds?;
        let metrics = self.metrics?;
        Some(metrics.point_for_position(
            position,
            bounds.origin,
            usize::from(self.grid_size.cols()),
            usize::from(self.grid_size.rows()),
        ))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        if self.completion.take().is_some() {
            cx.notify();
        }
        // A click on the terminal while a harness picker is open only closes the picker.
        if self.dismiss_harness_picker(cx) {
            return;
        }
        let Some((point, side)) = self.point_for(event.position) else {
            return;
        };
        // Plain left-click on an xctx://card/<id> or xctx://toggle OSC 8 link toggles it inline in the harness.
        if event.button == gpui::MouseButton::Left
            && !event.modifiers.control
            && !event.modifiers.alt
            && !event.modifiers.shift
            && let Some(link) = self.session.link_at(point)
        {
            if let Some(id) = link.target.strip_prefix("xctx://card/") {
                let offset = self.session.display_offset();
                if offset > 0 {
                    let top_line = self.session.history_size().saturating_sub(offset);
                    self.pending_scroll_top = Some(top_line);
                }
                let seq = format!("\x1b[200~__xctx_toggle__:{id}\x1b[201~");
                let _ = self.session.write(seq.as_bytes());
                return;
            }
            if link.target == "xctx://toggle" {
                let _ = self.session.write(b"\x0f");
                return;
            }
        }
        // Cmd+Click opens a file path, URL, or OSC 8 hyperlink even if mouse reporting is on.
        if event.button == gpui::MouseButton::Left
            && event.modifiers.platform
            && !event.modifiers.control
            && !event.modifiers.alt
            && let Some(link) = self.session.link_at(point)
        {
            let working_dir = self.session.working_directory();
            cx.emit(TerminalViewEvent::OpenLink {
                target: link.target,
                kind: link.kind,
                working_dir,
            });
            return;
        }
        let modes = self.session.modes();
        if reports_mouse(&modes, event.modifiers) {
            let Some(button) = term_mouse_button(event.button) else {
                return;
            };
            let report = TermMouseEvent {
                kind: MouseEventKind::Press,
                button: Some(button),
                point,
                modifiers: term_modifiers(event.modifiers),
            };
            self.write_report(input::encode_mouse(&report, &modes));
            self.reported_press = Some(ReportedPress {
                button,
                last_point: point,
            });
            return;
        }

        if event.button != gpui::MouseButton::Left {
            return;
        }
        let mode = match event.click_count {
            0 | 1 => None,
            2 => Some(SelectionMode::Word),
            _ => Some(SelectionMode::Line),
        };
        match mode {
            Some(mode) => self.session.start_selection(mode, point, side),
            None if event.modifiers.shift && self.session.has_selection() => {
                self.session.update_selection(point, side);
            }
            // Empty until the pointer moves; cleared on release if it never does.
            None => self
                .session
                .start_selection(SelectionMode::Cell, point, side),
        }
        self.selection_dragging = true;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, hovered: bool, cx: &mut Context<Self>) {
        if !hovered {
            if self.pointer_cell.take().is_some() || self.hovered_link.take().is_some() {
                cx.notify();
            }
            if !self.selection_dragging && self.reported_press.is_none() {
                return;
            }
        }
        let Some((point, side)) = self.point_for(event.position) else {
            return;
        };
        if hovered {
            self.pointer_cell = Some(point);
            self.update_hovered_link(event.modifiers, cx);
        }
        if let Some(press) = self.reported_press.as_mut() {
            if press.last_point != point {
                press.last_point = point;
                let report = TermMouseEvent {
                    kind: MouseEventKind::Motion,
                    button: Some(press.button),
                    point,
                    modifiers: term_modifiers(event.modifiers),
                };
                self.write_report(input::encode_mouse(&report, &self.session.modes()));
            }
            return;
        }

        if self.selection_dragging {
            if event.pressed_button != Some(gpui::MouseButton::Left) {
                return;
            }
            // Dragging past the top or bottom edge scrolls the history under the selection.
            if let Some(bounds) = self.bounds {
                if event.position.y < bounds.top() {
                    self.session.scroll_lines(1);
                } else if event.position.y > bounds.bottom() {
                    self.session.scroll_lines(-1);
                }
            }
            self.session.update_selection(point, side);
            cx.notify();
            return;
        }

        // Every pane sees every move in the window; only the hovered one reports hovering.
        if !hovered || event.modifiers.shift || self.last_hover_point == Some(point) {
            return;
        }
        let modes = self.session.modes();
        if modes.mouse_reporting != MouseReporting::Motion {
            return;
        }
        self.last_hover_point = Some(point);
        let report = TermMouseEvent {
            kind: MouseEventKind::Motion,
            button: None,
            point,
            modifiers: term_modifiers(event.modifiers),
        };
        self.write_report(input::encode_mouse(&report, &modes));
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if event.button == gpui::MouseButton::Left && self.selection_dragging {
            self.selection_dragging = false;
            // A click without a drag leaves no selection behind.
            if !self.session.has_selection() {
                self.session.clear_selection();
                cx.notify();
            }
        }
        let Some(press) = self.reported_press else {
            return;
        };
        if term_mouse_button(event.button) != Some(press.button) {
            return;
        }
        self.reported_press = None;
        let point = self
            .point_for(event.position)
            .map_or(press.last_point, |(point, _)| point);
        let report = TermMouseEvent {
            kind: MouseEventKind::Release,
            button: Some(press.button),
            point,
            modifiers: term_modifiers(event.modifiers),
        };
        self.write_report(input::encode_mouse(&report, &self.session.modes()));
    }

    fn on_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let Some(metrics) = self.metrics else {
            return;
        };
        if event.touch_phase == TouchPhase::Started {
            self.scroll_remainder = 0.0;
        }
        let delta = match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(pixels) => pixels.y / metrics.line_height,
        };
        self.scroll_remainder += delta;
        let whole = self.scroll_remainder.trunc();
        self.scroll_remainder -= whole;
        let lines = whole as i32;
        if lines == 0 {
            return;
        }

        let modes = self.session.modes();
        if reports_mouse(&modes, event.modifiers) {
            let Some((point, _)) = self.point_for(event.position) else {
                return;
            };
            let button = if lines > 0 {
                TermMouseButton::WheelUp
            } else {
                TermMouseButton::WheelDown
            };
            let report = TermMouseEvent {
                kind: MouseEventKind::Press,
                button: Some(button),
                point,
                modifiers: term_modifiers(event.modifiers),
            };
            if let Some(bytes) = input::encode_mouse(&report, &modes) {
                let _ = self
                    .session
                    .write(&bytes.repeat(lines.unsigned_abs() as usize));
            }
            return;
        }
        if let Some(bytes) = input::encode_scroll_as_arrows(lines, &modes) {
            let _ = self.session.write(&bytes);
            return;
        }
        self.session.scroll_lines(lines);
        cx.notify();
    }

    /// Resizes the session to fit `bounds` if needed, then lays out the frame to paint.
    fn prepare_frame(
        &mut self,
        bounds: Bounds<Pixels>,
        metrics: CellMetrics,
        focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PreparedFrame {
        self.bounds = Some(bounds);
        self.metrics = Some(metrics);
        let grid_size = metrics.term_size(bounds.size.width, bounds.size.height);
        if grid_size != self.grid_size {
            // Fails only if the PTY has gone away; the grid is resized regardless.
            let _ = self.session.resize(grid_size);
            self.grid_size = grid_size;
            self.refresh_snapshot();
        }

        let session = &self.session;
        let snapshot = self.snapshot.get_or_insert_with(|| session.snapshot());
        for graphic in &snapshot.graphics {
            let key = graphic_key(&graphic.svg);
            self.graphic_images.entry(key).or_insert_with(|| {
                let image = Image::from_bytes(ImageFormat::Svg, graphic.svg.as_bytes().to_vec());
                image.to_image_data(cx.svg_renderer()).ok()
            });
        }
        let hovered_spans = self
            .hovered_link
            .as_ref()
            .map(|l| l.spans.as_slice())
            .unwrap_or(&[]);
        let frame = FrameLayout {
            bounds,
            metrics,
            font: &self.font,
            theme: &self.theme,
            hovered_spans,
        };
        frame.prepare(snapshot, &self.graphic_images, focused, window)
    }

    /// Takes a new snapshot if the cached one is out of date. One lock when it is current.
    fn refresh_snapshot(&mut self) {
        let generation = self.session.generation();
        if !snapshot_is_current(self.snapshot.as_ref(), generation, self.grid_size) {
            self.snapshot = Some(self.session.snapshot());
        }
    }
}

/// Whether `cached` still shows the session: it was taken at `generation` and has the grid
/// size of `size`. A snapshot taken before a resize that the emulator has not applied yet is
/// treated as stale too.
fn snapshot_is_current(cached: Option<&GridSnapshot>, generation: u64, size: TermSize) -> bool {
    cached.is_some_and(|snapshot| {
        snapshot.generation == generation
            && snapshot.cols == usize::from(size.cols())
            && snapshot.rows == usize::from(size.rows())
    })
}

/// Whether mouse events go to the program: it asked for them and Shift is not held.
fn reports_mouse(modes: &TerminalModes, modifiers: gpui::Modifiers) -> bool {
    modes.mouse_reporting != MouseReporting::Off && !modifiers.shift
}

fn term_mouse_button(button: gpui::MouseButton) -> Option<TermMouseButton> {
    match button {
        gpui::MouseButton::Left => Some(TermMouseButton::Left),
        gpui::MouseButton::Middle => Some(TermMouseButton::Middle),
        gpui::MouseButton::Right => Some(TermMouseButton::Right),
        gpui::MouseButton::Navigate(_) => None,
    }
}

fn term_modifiers(modifiers: gpui::Modifiers) -> input::Modifiers {
    input::Modifiers {
        shift: modifiers.shift,
        ctrl: modifiers.control,
        alt: modifiers.alt,
        super_key: modifiers.platform,
    }
}

/// The cell size for `font`: one advance of `'m'` wide, `size * line_height` tall rounded
/// to whole pixels.
fn cell_metrics(font: &TerminalFont, window: &Window) -> CellMetrics {
    let text_system = window.text_system();
    let font_size = font.size_px();
    let font_id = text_system.resolve_font(&font.gpui_font(false, false));
    let cell_width = text_system
        .advance(font_id, font_size, 'm')
        .map(|advance| advance.width)
        .unwrap_or(font_size * 0.6);
    let line_height = (font_size * font.line_height.max(1.0)).round();
    CellMetrics {
        cell_width,
        line_height,
    }
}

/// How the cursor's shape is drawn.
enum CursorPaint {
    Fill(Bounds<Pixels>),
    Outline(Bounds<Pixels>),
}

/// The cursor of one frame.
struct PreparedCursor {
    paint: CursorPaint,
    color: Hsla,
    /// The glyph under a filled block cursor, redrawn on top of it.
    text: Option<(Point<Pixels>, ShapedLine)>,
}

/// Everything shaped and measured in prepaint, ready to draw.
struct PreparedFrame {
    bounds: Bounds<Pixels>,
    background: Hsla,
    fills: Vec<(Bounds<Pixels>, Hsla)>,
    graphics: Vec<PreparedGraphic>,
    selection: Vec<Bounds<Pixels>>,
    selection_color: Hsla,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    hover_underlines: Vec<(Bounds<Pixels>, Hsla)>,
    cursor: Option<PreparedCursor>,
    thumb: Option<(Bounds<Pixels>, Hsla)>,
    line_height: Pixels,
}

struct PreparedGraphic {
    bounds: Bounds<Pixels>,
    image: Arc<RenderImage>,
}

fn graphic_key(svg: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    svg.hash(&mut hasher);
    hasher.finish()
}

/// The inputs to laying out one frame.
struct FrameLayout<'a> {
    bounds: Bounds<Pixels>,
    metrics: CellMetrics,
    font: &'a TerminalFont,
    theme: &'a TerminalTheme,
    hovered_spans: &'a [LinkSpan],
}

impl FrameLayout<'_> {
    fn cell_origin(&self, row: usize, col: usize) -> Point<Pixels> {
        self.bounds.origin
            + point(
                self.metrics.cell_width * col as f32,
                self.metrics.line_height * row as f32,
            )
    }

    fn cells_bounds(&self, row: usize, col: usize, len: usize) -> Bounds<Pixels> {
        Bounds::new(
            self.cell_origin(row, col),
            size(
                self.metrics.cell_width * len as f32,
                self.metrics.line_height,
            ),
        )
    }

    fn shape(&self, segment: &TextSegment, window: &mut Window) -> ShapedLine {
        let runs: Vec<TextRun> = segment
            .runs
            .iter()
            .map(|run| {
                let style = run.style;
                let color: Hsla = style.color.into();
                TextRun {
                    len: run.len,
                    font: self.font.gpui_font(style.bold, style.italic),
                    color,
                    background_color: None,
                    underline: style
                        .underline
                        .map(|(kind, underline_color)| UnderlineStyle {
                            thickness: px(1.0),
                            color: Some(underline_color.into()),
                            wavy: kind == UnderlineKind::Curly,
                        }),
                    strikethrough: style.strikethrough.then_some(StrikethroughStyle {
                        thickness: px(1.0),
                        color: Some(color),
                    }),
                }
            })
            .collect();
        let force_width = (!segment.wide).then_some(self.metrics.cell_width);
        window.text_system().shape_line(
            segment.text.clone().into(),
            self.font.size_px(),
            &runs,
            force_width,
        )
    }

    fn prepare(
        &self,
        snapshot: &GridSnapshot,
        graphic_images: &HashMap<u64, Option<Arc<RenderImage>>>,
        focused: bool,
        window: &mut Window,
    ) -> PreparedFrame {
        let theme = self.theme;
        let mut fills = Vec::new();
        let mut lines = Vec::new();
        for row in 0..snapshot.rows {
            let Some(cells) = snapshot.row(row) else {
                continue;
            };
            for run in background_runs(cells, theme) {
                fills.push((
                    self.cells_bounds(row, run.start_col, run.len),
                    run.color.into(),
                ));
            }
            for segment in text_segments(cells, theme) {
                let origin = self.cell_origin(row, segment.start_col);
                lines.push((origin, self.shape(&segment, window)));
            }
        }
        let graphics = snapshot
            .graphics
            .iter()
            .filter_map(|graphic| {
                Some(PreparedGraphic {
                    bounds: Bounds::new(
                        self.cell_origin(graphic.row, 0),
                        size(
                            self.metrics.cell_width * graphic.cols as f32,
                            self.metrics.line_height * graphic.rows as f32,
                        ),
                    ),
                    image: Arc::clone(graphic_images.get(&graphic_key(&graphic.svg))?.as_ref()?),
                })
            })
            .collect();

        let selection = snapshot
            .selection
            .map(|span| {
                selection_ranges(&span, snapshot.cols, snapshot.rows)
                    .into_iter()
                    .map(|(row, start, end)| self.cells_bounds(row, start, end - start))
                    .collect()
            })
            .unwrap_or_default();

        let cursor = self.prepare_cursor(snapshot, focused, window);

        let thumb = scrollback_thumb(
            snapshot.display_offset,
            snapshot.history_size,
            snapshot.rows,
            self.bounds.size.height,
            THUMB_MIN_HEIGHT,
        )
        .map(|(top, height)| {
            let origin = point(
                self.bounds.right() - THUMB_WIDTH - THUMB_INSET,
                self.bounds.top() + top,
            );
            (
                Bounds::new(origin, size(THUMB_WIDTH, height)),
                theme.scrollback_indicator.into(),
            )
        });

        let underline_color: Hsla = theme.ansi[4].into();
        let hover_underlines = self
            .hovered_spans
            .iter()
            .filter(|span| span.row < snapshot.rows && span.start_col <= span.end_col)
            .map(|span| {
                let end = span.end_col.min(snapshot.cols.saturating_sub(1));
                let len = end.saturating_sub(span.start_col) + 1;
                let cell_rect = self.cells_bounds(span.row, span.start_col, len);
                let line_rect = Bounds::new(
                    point(cell_rect.origin.x, cell_rect.bottom() - px(1.5)),
                    size(cell_rect.size.width, px(1.5)),
                );
                (line_rect, underline_color)
            })
            .collect();

        PreparedFrame {
            bounds: self.bounds,
            background: theme.background.into(),
            fills,
            graphics,
            selection,
            selection_color: theme.selection.into(),
            lines,
            hover_underlines,
            cursor,
            thumb,
            line_height: self.metrics.line_height,
        }
    }

    /// The cursor to draw: hidden while the program hides it or the view is scrolled back,
    /// an outline while unfocused, otherwise the shape the program asked for.
    fn prepare_cursor(
        &self,
        snapshot: &GridSnapshot,
        focused: bool,
        window: &mut Window,
    ) -> Option<PreparedCursor> {
        let cursor = snapshot.cursor;
        if !cursor.visible || snapshot.display_offset > 0 {
            return None;
        }
        let cell = snapshot.cell(cursor.row, cursor.col)?;
        let width = if cell.flags.contains(CellFlags::WIDE_CHAR) {
            2
        } else {
            1
        };
        let block = self.cells_bounds(cursor.row, cursor.col, width);
        let color: Hsla = self.theme.cursor.into();
        let shape_only = |paint| PreparedCursor {
            paint,
            color,
            text: None,
        };
        if !focused {
            return Some(shape_only(CursorPaint::Outline(block)));
        }
        let prepared = match cursor.shape {
            CursorShape::Block => {
                let mut text_cell = cell.clone();
                text_cell.fg =
                    xctx_term::Color::Rgb(crate::theme::rgb_from_rgba(self.theme.cursor_text));
                text_cell.flags.remove(CellFlags::INVERSE | CellFlags::DIM);
                let text = text_segments(std::slice::from_ref(&text_cell), self.theme)
                    .into_iter()
                    .next()
                    .map(|segment| (block.origin, self.shape(&segment, window)));
                PreparedCursor {
                    paint: CursorPaint::Fill(block),
                    color,
                    text,
                }
            }
            CursorShape::Underline => {
                let bar = Bounds::new(
                    point(block.left(), block.bottom() - CURSOR_LINE_WIDTH),
                    size(block.size.width, CURSOR_LINE_WIDTH),
                );
                shape_only(CursorPaint::Fill(bar))
            }
            CursorShape::Beam => {
                let bar = Bounds::new(block.origin, size(CURSOR_LINE_WIDTH, block.size.height));
                shape_only(CursorPaint::Fill(bar))
            }
            CursorShape::HollowBlock => shape_only(CursorPaint::Outline(block)),
        };
        Some(prepared)
    }
}

impl PreparedFrame {
    fn paint(self, window: &mut Window, cx: &mut App) {
        window.paint_quad(fill(self.bounds, self.background));
        for (bounds, color) in self.fills {
            window.paint_quad(fill(bounds, color));
        }
        for graphic in self.graphics {
            let _ = window.paint_image(
                graphic.bounds,
                graphic.bounds,
                Default::default(),
                graphic.image,
                0,
                false,
            );
        }
        for bounds in self.selection {
            window.paint_quad(fill(bounds, self.selection_color));
        }
        for (origin, line) in &self.lines {
            // A glyph that cannot be rasterized is skipped; the rest of the frame still draws.
            let _ = line.paint(*origin, self.line_height, TextAlign::Left, None, window, cx);
        }
        for (bounds, color) in self.hover_underlines {
            window.paint_quad(fill(bounds, color));
        }
        if let Some(cursor) = &self.cursor {
            match cursor.paint {
                CursorPaint::Fill(bounds) => window.paint_quad(fill(bounds, cursor.color)),
                CursorPaint::Outline(bounds) => {
                    window.paint_quad(outline(bounds, cursor.color, gpui::BorderStyle::Solid));
                }
            }
            if let Some((origin, line)) = &cursor.text {
                let _ = line.paint(*origin, self.line_height, TextAlign::Left, None, window, cx);
            }
        }
        if let Some((bounds, color)) = self.thumb {
            window.paint_quad(fill(bounds, color).corner_radii(THUMB_WIDTH / 2.0));
        }
    }
}

/// Registers the frame's mouse handlers, which forward to the view.
fn register_mouse_handlers(
    view: WeakEntity<TerminalView>,
    hitbox: Hitbox,
    pointer_link: bool,
    window: &mut Window,
) {
    let cursor = if pointer_link {
        CursorStyle::PointingHand
    } else {
        CursorStyle::IBeam
    };
    window.set_cursor_style(cursor, &hitbox);

    window.on_mouse_event({
        let view = view.clone();
        let hitbox = hitbox.clone();
        move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                let _ = view.update(cx, |view, cx| view.on_mouse_down(event, window, cx));
            }
        }
    });
    window.on_mouse_event({
        let view = view.clone();
        let hitbox = hitbox.clone();
        move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble {
                let hovered = hitbox.is_hovered(window);
                let _ = view.update(cx, |view, cx| view.on_mouse_move(event, hovered, cx));
            }
        }
    });
    window.on_mouse_event({
        let view = view.clone();
        move |event: &MouseUpEvent, phase, _window, cx| {
            if phase == DispatchPhase::Bubble {
                let _ = view.update(cx, |view, cx| view.on_mouse_up(event, cx));
            }
        }
    });
    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
        if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
            let _ = view.update(cx, |view, cx| view.on_scroll(event, cx));
        }
    });
}

/// Height of one row of the completion popup, in pixels.
const COMPLETION_ROW: f32 = 26.0;
/// Height of its footer line.
const COMPLETION_FOOTER: f32 = 22.0;
/// Space between the popup's edge and its rows.
const COMPLETION_PAD: f32 = 4.0;

impl TerminalView {
    /// The completion popup, under the word being completed or above it when there is no room below.
    fn render_completion(
        &self,
        metrics: CellMetrics,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popup = self.completion.as_ref()?;
        let cursor = self.snapshot.as_ref()?.cursor;
        let bounds = self.bounds?;
        if !cursor.visible {
            return None;
        }
        let theme = Theme::of(cx);
        let visible = popup.visible();

        let widest = popup
            .completion
            .items
            .iter()
            .map(|item| item.label.chars().count())
            .max()
            .unwrap_or(0);
        let width = (widest as f32 * 7.6 + 64.0).clamp(220.0, 440.0);
        let height =
            visible.len() as f32 * COMPLETION_ROW + COMPLETION_FOOTER + 2.0 * COMPLETION_PAD;
        let cell_width = f32::from(metrics.cell_width);
        let line_height = f32::from(metrics.line_height);
        let word_columns = popup.completion.word.chars().count();
        let left = (cursor.col.saturating_sub(word_columns) as f32 * cell_width)
            .min((f32::from(bounds.size.width) - width - 8.0).max(0.0));
        let below = (cursor.row as f32 + 1.0) * line_height + 4.0;
        let fits_below = below + height <= f32::from(bounds.size.height);
        let top = if fits_below {
            below
        } else {
            (cursor.row as f32 * line_height - height - 4.0).max(0.0)
        };
        let direction = if fits_below { 1.0 } else { -1.0 };

        let rows = visible.map(|index| {
            let item = &popup.completion.items[index];
            let selected = index == popup.selected;
            let (name, slash) = match item.label.strip_suffix('/') {
                Some(name) if item.folder => (name.to_owned(), "/"),
                _ => (item.label.clone(), ""),
            };
            let marker = if item.folder {
                Icon::new(IconName::Folder)
                    .size(IconSize::Sm)
                    .color(theme.accent)
                    .into_any_element()
            } else {
                div()
                    .size(px(4.0))
                    .mx(px(4.0))
                    .rounded(Theme::RADIUS_FULL)
                    .bg(theme.text_subtle)
                    .into_any_element()
            };
            div()
                .id(("completion-row", index))
                .flex()
                .items_center()
                .gap(Theme::SPACE_2)
                .h(px(COMPLETION_ROW))
                .px(Theme::SPACE_2)
                .rounded(Theme::RADIUS_MD)
                .cursor_pointer()
                .when(selected, |row| row.bg(theme.selection))
                .when(!selected, |row| row.hover(|row| row.bg(theme.raised)))
                .on_click(cx.listener(move |this, _, _, cx| this.accept_completion(index, cx)))
                .child(marker)
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .text_color(if selected {
                            theme.text
                        } else {
                            theme.text_muted
                        })
                        .child(div().truncate().child(name))
                        .child(div().flex_none().text_color(theme.text_subtle).child(slash)),
                )
        });

        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(COMPLETION_FOOTER))
            .px(Theme::SPACE_2)
            .text_size(Theme::TEXT_XS)
            .child(div().text_color(theme.meta).child(format!(
                "{} of {}",
                popup.selected + 1,
                popup.len()
            )))
            .child(div().text_color(theme.text_subtle).child("↑↓   ⏎   esc"));

        let popup_element = div()
            .id("completion-popup")
            .absolute()
            .left(px(left))
            .w(px(width))
            .p(px(COMPLETION_PAD))
            .flex()
            .flex_col()
            .rounded(Theme::RADIUS_LG)
            .bg(theme.overlay)
            .border_1()
            .border_color(theme.border_strong)
            .shadow_lg()
            .text_size(Theme::TEXT_SM)
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(rows)
            .child(footer);

        if MotionSettings::is_reduced(cx) {
            return Some(popup_element.top(px(top)).into_any_element());
        }
        // Rises into place from the side it opens toward; replays only for a new popup.
        Some(
            popup_element
                .with_animation(
                    ("completion-enter", popup.generation),
                    enter_animation(OVERLAY_DURATION),
                    move |el, delta| {
                        el.opacity(opacity_for(delta))
                            .top(px(top) + offset_px(8.0, delta) * direction)
                    },
                )
                .into_any_element(),
        )
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = cell_metrics(&self.font, window);
        let focused = self.focus_handle.is_focused(window);
        let view = cx.entity();
        let weak_view = cx.weak_entity();

        let highlight = self.theme.drop_highlight;
        let pointer_link = self.hovered_link.is_some();
        // Refreshed here rather than only in prepaint, so the "Bottom" pill below agrees with
        // the frame drawn. Prepaint takes another only if the grid is resized.
        self.refresh_snapshot();
        let scrolled_up = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.display_offset > 0);
        let pill_bg = Rgba {
            a: 0.92,
            ..self.theme.background
        };
        let pill_border = Rgba {
            a: 0.4,
            ..self.theme.foreground
        };
        let pill_fg = self.theme.foreground;
        let composer_dock = self.harness_status.as_ref().map(|status| {
            crate::harness_ui::render_composer_dock(
                status,
                &self.harness_composer,
                self.harness_picker.as_ref(),
                crate::harness_ui::DockView {
                    card_count: self.harness_cards.len(),
                    drawer_open: self.open_harness_card.is_some(),
                    focused,
                    // The pane's own width as of the last layout, not the window's: splits are narrower.
                    width: self.bounds.map_or_else(
                        || f32::from(window.viewport_size().width),
                        |b| f32::from(b.size.width),
                    ),
                },
                cx,
            )
        });
        div()
            .track_focus(&self.focus_handle)
            .key_context(KEY_CONTEXT)
            .size_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let frame = view.update(cx, |view, cx| {
                                    view.prepare_frame(bounds, metrics, focused, window, cx)
                                });
                                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                                (frame, hitbox)
                            },
                            move |_bounds, (frame, hitbox), window, cx| {
                                frame.paint(window, cx);
                                register_mouse_handlers(weak_view, hitbox, pointer_link, window);
                            },
                        )
                        .size_full(),
                    )
                    .children(self.render_completion(metrics, cx))
                    .when(scrolled_up, |el| {
                        el.child(
                            div()
                                .id("terminal-jump-bottom")
                                .absolute()
                                .right(px(12.0))
                                .bottom(px(10.0))
                                .px(px(9.0))
                                .py(px(3.0))
                                .rounded(px(999.0))
                                .bg(pill_bg)
                                .border_1()
                                .border_color(pill_border)
                                .text_size(px(11.0))
                                .text_color(pill_fg)
                                .cursor_pointer()
                                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation()
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.session.scroll_to_bottom();
                                    cx.notify();
                                }))
                                .child("↓ Bottom"),
                        )
                    })
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                                style.bg(highlight).border_2().border_color(Rgba {
                                    a: 1.0,
                                    ..highlight
                                })
                            })
                            .on_drop(cx.listener(Self::on_external_paths_drop)),
                    ),
            )
            .children(composer_dock)
    }
}

/// The text typed for dropped files: each path shell-quoted, joined with spaces, plus one
/// trailing space. Paths made only of `[A-Za-z0-9_@%+=:,./-]` stay raw; others are wrapped
/// in single quotes with embedded `'` written as `'\''`. Empty input gives an empty string.
pub fn shell_quote_paths(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        let path = path.to_string_lossy();
        let safe = !path.is_empty()
            && path
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
        if safe {
            out.push_str(&path);
        } else {
            out.push('\'');
            out.push_str(&path.replace('\'', r"'\''"));
            out.push('\'');
        }
        out.push(' ');
    }
    out
}

/// Bytes sent to the PTY for macOS Cmd-modified line editing shortcuts.
pub(crate) fn macos_cmd_edit_bytes(key: &str) -> Option<&'static [u8]> {
    match key {
        "backspace" => Some(&[0x15]),
        "delete" => Some(&[0x0b]),
        "left" => Some(&[0x01]),
        "right" => Some(&[0x05]),
        _ => None,
    }
}

/// Bytes sent to the PTY for macOS Option+arrow / Option+delete word shortcuts in legacy mode.
pub(crate) fn macos_alt_word_bytes(key: &str) -> Option<&'static [u8]> {
    match key {
        "left" => Some(b"\x1bb"),
        "right" => Some(b"\x1bf"),
        "delete" => Some(b"\x1bd"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote(paths: &[&str]) -> String {
        shell_quote_paths(&paths.iter().map(PathBuf::from).collect::<Vec<_>>())
    }

    #[test]
    fn safe_paths_stay_raw() {
        assert_eq!(
            quote(&["/usr/bin/env", "a_b@c%d+e=f:g,h.-"]),
            "/usr/bin/env a_b@c%d+e=f:g,h.- "
        );
    }

    #[test]
    fn spaces_are_quoted() {
        assert_eq!(quote(&["/tmp/My File.txt"]), "'/tmp/My File.txt' ");
    }

    #[test]
    fn single_quotes_are_escaped() {
        assert_eq!(quote(&["/tmp/it's"]), r"'/tmp/it'\''s' ");
    }

    #[test]
    fn unicode_is_quoted() {
        assert_eq!(quote(&["/tmp/café", "/a"]), "'/tmp/café' /a ");
    }

    #[test]
    fn snapshot_is_refreshed_on_new_generation_or_size() {
        let mut emulator = xctx_term::Emulator::new(&TerminalConfig::new("/bin/sh").size(20, 4));
        let size = TermSize::new(20, 4, 8, 16);
        let snapshot = emulator.snapshot();
        assert!(!snapshot_is_current(None, snapshot.generation, size));
        assert!(snapshot_is_current(
            Some(&snapshot),
            emulator.generation(),
            size
        ));
        // A new cell size alone draws the same grid.
        assert!(snapshot_is_current(
            Some(&snapshot),
            emulator.generation(),
            size.with_cell_size(9, 18)
        ));
        assert!(!snapshot_is_current(
            Some(&snapshot),
            emulator.generation(),
            size.with_grid(30, 4)
        ));

        emulator.advance(b"hi");
        assert!(!snapshot_is_current(
            Some(&snapshot),
            emulator.generation(),
            size
        ));
        let snapshot = emulator.snapshot();
        emulator.start_selection(SelectionMode::Cell, ViewportPoint::new(0, 0), Side::Left);
        assert!(!snapshot_is_current(
            Some(&snapshot),
            emulator.generation(),
            size
        ));
        let snapshot = emulator.snapshot();
        emulator.resize(size.with_grid(30, 6));
        assert!(!snapshot_is_current(
            Some(&snapshot),
            emulator.generation(),
            size.with_grid(30, 6)
        ));
    }

    #[test]
    fn no_paths_give_nothing() {
        assert_eq!(quote(&[]), "");
    }

    #[test]
    fn macos_terminal_shortcuts_map_to_expected_control_sequences() {
        assert_eq!(macos_cmd_edit_bytes("backspace"), Some(&[0x15][..]));
        assert_eq!(macos_cmd_edit_bytes("delete"), Some(&[0x0b][..]));
        assert_eq!(macos_cmd_edit_bytes("left"), Some(&[0x01][..]));
        assert_eq!(macos_cmd_edit_bytes("right"), Some(&[0x05][..]));
        assert_eq!(macos_alt_word_bytes("left"), Some(&b"\x1bb"[..]));
        assert_eq!(macos_alt_word_bytes("right"), Some(&b"\x1bf"[..]));
        assert_eq!(macos_alt_word_bytes("delete"), Some(&b"\x1bd"[..]));
    }

    gpui::actions!(
        test_root,
        [
            /// Stands in for the window root's focus-moving Tab action.
            RootTab
        ]
    );

    /// Hosts a terminal view as the root of a test window.
    struct Host(Entity<TerminalView>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // "Root" is the context gpui-component's window root binds Tab in, and the root handles the action,
            // which ends the key there.
            gpui::div()
                .key_context("Root")
                .on_action(|_: &RootTab, _, _| {})
                .size_full()
                .child(self.0.clone())
        }
    }

    /// Keys typed into a focused view reach the program as the bytes a terminal sends, Tab included: a shell
    /// completes on `\t`. `cat -t` shows a tab it receives as `^I`.
    #[gpui::test]
    fn tab_and_typed_text_reach_the_program(cx: &mut gpui::TestAppContext) {
        // A window-level Tab binding, like the one gpui-component's root adds, must not take Tab from the terminal.
        cx.update(|cx| {
            cx.bind_keys([KeyBinding::new("tab", RootTab, Some("Root"))]);
            bind_keys(cx);
        });
        // The program and the thread reading its output are real, so the test scheduler must let them run.
        cx.executor().allow_parking();
        let (host, cx) = cx.add_window_view(|window, cx| {
            let config = TerminalConfig::new("/bin/cat").args(["-t"]);
            let view = TerminalView::spawn(
                config,
                TerminalFont::default(),
                TerminalTheme::default(),
                window,
                cx,
            )
            .expect("start cat");
            let handle = view.read(cx).focus_handle.clone();
            window.focus(&handle, cx);
            Host(view)
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("a tab b enter");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let text = host.read_with(cx, |host, cx| host.0.read(cx).session().snapshot().text());
            if text.contains("a^Ib") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the program never received the tab; its screen was:\n{text}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// A shell program that shows the completion popup the way the real shell's Tab does, then echoes what it is
    /// sent. `cat -t` shows control characters as `^X`.
    fn popup_then_echo() -> TerminalConfig {
        let sequence = "\\033]7770;\\036d\\037Desktop/\\037Desktop/\\036d\\037Documents/\\037Documents/\\036f\\037notes.txt\\037notes.txt\\007";
        TerminalConfig::new("/bin/sh").args(["-c", &format!("printf '{sequence}'; exec cat -t")])
    }

    fn open_view(
        cx: &mut gpui::TestAppContext,
        config: TerminalConfig,
    ) -> (Entity<Host>, &mut gpui::VisualTestContext) {
        cx.update(|cx| {
            cx.bind_keys([KeyBinding::new("tab", RootTab, Some("Root"))]);
            bind_keys(cx);
        });
        cx.executor().allow_parking();
        cx.add_window_view(|window, cx| {
            let view = TerminalView::spawn(
                config,
                TerminalFont::default(),
                TerminalTheme::default(),
                window,
                cx,
            )
            .expect("start the program");
            let handle = view.read(cx).focus_handle.clone();
            window.focus(&handle, cx);
            Host(view)
        })
    }

    /// Runs until `done` holds, or fails with `what` after ten seconds.
    fn wait_until(
        cx: &mut gpui::VisualTestContext,
        what: &str,
        mut done: impl FnMut(&mut gpui::VisualTestContext) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn labels_of(host: &Entity<Host>, cx: &mut gpui::VisualTestContext) -> Vec<String> {
        host.read_with(cx, |host, cx| {
            host.0
                .read(cx)
                .completion
                .as_ref()
                .map_or_else(Vec::new, |popup| {
                    popup
                        .completion
                        .items
                        .iter()
                        .map(|item| item.label.clone())
                        .collect()
                })
        })
    }

    fn popup_selected(host: &Entity<Host>, cx: &mut gpui::VisualTestContext) -> Option<usize> {
        host.read_with(cx, |host, cx| {
            host.0
                .read(cx)
                .completion
                .as_ref()
                .map(|popup| popup.selected)
        })
    }

    #[gpui::test]
    fn the_popup_opens_moves_and_inserts_the_picked_item(cx: &mut gpui::TestAppContext) {
        let (host, cx) = open_view(cx, popup_then_echo());
        wait_until(cx, "the popup to open", |cx| {
            popup_selected(&host, cx).is_some()
        });
        assert_eq!(popup_selected(&host, cx), Some(0));

        cx.simulate_keystrokes("down");
        assert_eq!(popup_selected(&host, cx), Some(1));
        cx.simulate_keystrokes("tab");
        assert_eq!(popup_selected(&host, cx), Some(2));
        cx.simulate_keystrokes("tab");
        assert_eq!(popup_selected(&host, cx), Some(0), "wraps around");
        cx.simulate_keystrokes("shift-tab");
        assert_eq!(popup_selected(&host, cx), Some(2), "Shift-Tab goes back");
        cx.simulate_keystrokes("up");
        assert_eq!(popup_selected(&host, cx), Some(1));

        // Enter inserts Documents/ (the shell would have the word replaced); a second Enter makes cat echo it.
        cx.simulate_keystrokes("enter");
        assert_eq!(
            popup_selected(&host, cx),
            None,
            "accepting closes the popup"
        );
        cx.simulate_keystrokes("enter");
        wait_until(cx, "the inserted text to be echoed", |cx| {
            let text = host.read_with(cx, |host, cx| host.0.read(cx).session().snapshot().text());
            text.matches("Documents/").count() >= 2 && !text.contains("^M")
        });
    }

    #[gpui::test]
    fn escape_and_other_keys_close_the_popup_and_typing_goes_on(cx: &mut gpui::TestAppContext) {
        let (host, cx) = open_view(cx, popup_then_echo());
        wait_until(cx, "the popup to open", |cx| {
            popup_selected(&host, cx).is_some()
        });
        cx.simulate_keystrokes("escape");
        assert_eq!(popup_selected(&host, cx), None);
        // Nothing was inserted: a line typed now is the only thing cat echoes.
        wait_until(cx, "the program to be ready", |_| true);

        let (host, cx) = open_view(cx, popup_then_echo());
        wait_until(cx, "the popup to open", |cx| {
            popup_selected(&host, cx).is_some()
        });
        // A letter closes the popup and still reaches the program.
        cx.simulate_keystrokes("x enter");
        assert_eq!(popup_selected(&host, cx), None);
        wait_until(cx, "the typed letter to be echoed", |cx| {
            let text = host.read_with(cx, |host, cx| host.0.read(cx).session().snapshot().text());
            text.matches('x').count() >= 2
        });
    }

    /// The real shell plugin in a real zsh: Tab on `cd ` opens the popup with the folders, and picking one puts it
    /// on the command line, quoted for the shell.
    #[gpui::test]
    fn tab_in_zsh_opens_the_popup_and_enter_inserts_the_folder(cx: &mut gpui::TestAppContext) {
        if !std::path::Path::new("/bin/zsh").exists() {
            return;
        }
        let plugin = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../shell/plugins/xctx-complete/xctx-complete.plugin.zsh");
        let home = std::env::temp_dir().join(format!("xctx-popup-home-{}", std::process::id()));
        let zdotdir =
            std::env::temp_dir().join(format!("xctx-popup-zdotdir-{}", std::process::id()));
        for dir in [
            "Desktop",
            "Documents/Personal",
            "Documents/Work/Notes",
            "Documents/Work/Reports",
            "Downloads",
            "My Folder",
            "proj",
        ] {
            std::fs::create_dir_all(home.join(dir)).expect("make a folder");
        }
        std::fs::create_dir_all(&zdotdir).expect("make zdotdir");
        std::fs::write(
            zdotdir.join(".zshrc"),
            format!(
                "PROMPT='READY> '\nautoload -Uz compinit && compinit -u -d '{}'\nsource '{}'\n",
                zdotdir.join(".zcompdump").display(),
                plugin.display()
            ),
        )
        .expect("write .zshrc");
        let config = TerminalConfig::new("/bin/zsh")
            .args(["-i"])
            .cwd(home.clone())
            .env("HOME", home.to_string_lossy())
            .env("ZDOTDIR", zdotdir.to_string_lossy())
            .env("XCTX_NATIVE_COMPLETION", "1");
        let (host, cx) = open_view(cx, config);
        let screen = |host: &Entity<Host>, cx: &mut gpui::VisualTestContext| {
            host.read_with(cx, |host, cx| host.0.read(cx).session().snapshot().text())
        };
        wait_until(cx, "the prompt", |cx| screen(&host, cx).contains("READY>"));

        cx.simulate_keystrokes("c d space tab");
        wait_until(cx, "the popup to open", |cx| {
            popup_selected(&host, cx).is_some()
        });
        assert_eq!(
            labels_of(&host, cx),
            [
                "Desktop/",
                "Documents/",
                "Downloads/",
                "My Folder/",
                "proj/"
            ]
        );

        // Each level works the same: Tab opens the popup for the folder typed so far, and Enter puts the pick on
        // the command line. First level: Documents. The folder with a space is quoted for the shell.
        cx.simulate_keystrokes("down enter");
        wait_until(cx, "the first folder on the command line", |cx| {
            screen(&host, cx).contains("cd Documents/")
        });
        assert_eq!(popup_selected(&host, cx), None);

        // Second level: Tab again lists what is inside Documents.
        cx.simulate_keystrokes("tab");
        wait_until(cx, "the second level", |cx| {
            popup_selected(&host, cx).is_some()
        });
        assert_eq!(
            labels_of(&host, cx),
            ["Personal/", "Work/"],
            "the second level lists the folders inside Documents"
        );
        cx.simulate_keystrokes("down enter");
        wait_until(cx, "the second folder on the command line", |cx| {
            screen(&host, cx).contains("cd Documents/Work/")
        });

        // Third level.
        cx.simulate_keystrokes("tab");
        wait_until(cx, "the third level", |cx| {
            popup_selected(&host, cx).is_some()
        });
        assert_eq!(labels_of(&host, cx), ["Notes/", "Reports/"]);
        cx.simulate_keystrokes("down enter");
        wait_until(cx, "the third folder on the command line", |cx| {
            screen(&host, cx).contains("cd Documents/Work/Reports/")
        });
        assert_eq!(popup_selected(&host, cx), None);
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&zdotdir);
    }
}
