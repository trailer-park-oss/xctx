//! The GPUI view that draws a terminal session and feeds it input.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{collections::HashMap, collections::HashSet, hash::Hash, hash::Hasher};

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
use xctx_ui::{
    Icon, IconName, IconSize, MotionSettings, PromptEvent, PromptInput, Theme, offset_px,
    opacity_for,
};

use crate::widgets_ui::{EditTarget, WidgetDrag, WidgetEdit};

use crate::composer_input::{
    CUT_MESSAGE, ComposerDrag, Granularity, InputGeometry, input_message, line_range,
    remove_image_message, word_range,
};

use crate::context_menu::{
    ContextMenu, HARNESS_TOGGLE, MenuAction, harness_action_paste, harness_card_paste,
    is_xctx_link, markdown_code_block, opens_on_plain_click, quote_for_agent,
};

use crate::link_preview::{
    LinkPreview, PREVIEW_DWELL, PREVIEW_GRACE, PreviewContent, PreviewTarget, card_is_diff,
    card_preview, is_image_path, load_path_preview,
};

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
    /// The user asked to pop the harness's live widgets out into their own pane, which runs
    /// `harness ui watch --dir <dir>`.
    OpenWidgets {
        /// The harness's widget store directory.
        dir: String,
    },
    /// The user clicked a file link while the harness runs (or a hover preview's Open): show
    /// it in the tab's preview pane, beside this one.
    OpenPreview {
        /// What to show.
        target: PreviewTarget,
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
/// The thumb's width while the pointer is over the scrollbar or drags it, as macOS overlay
/// scrollbars widen.
const THUMB_WIDE: Pixels = px(8.0);
/// How far, in points, the pointer moves from a press before it drags out a selection.
const DRAG_THRESHOLD: f32 = 3.0;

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
    /// The composer's effort menu is open (local to xctx; a pick sends `/think <level>`).
    harness_effort_menu: bool,
    /// Wheel travel over the effort button not yet turned into a level step.
    harness_effort_scroll: f32,
    /// A level just asked for and not yet confirmed by a status update, shown meanwhile so
    /// wheel steps build on each other.
    harness_effort_pending: Option<(usize, std::time::Instant)>,
    /// When a press outside closed the effort menu, so the same press on its button does
    /// not open it again.
    harness_effort_closed_at: Option<std::time::Instant>,
    /// The composer control under the pointer and whether its tooltip is up yet; xctx places
    /// these itself, above the control.
    harness_tip: Option<(&'static str, HarnessTipPhase)>,
    harness_tip_task: Option<Task<()>>,
    /// When a shown tooltip last went away: moving straight onto the next control shows its
    /// tooltip at once, as on macOS.
    harness_tip_hidden_at: Option<std::time::Instant>,
    harness_tip_layout: std::rc::Rc<std::cell::RefCell<crate::harness_ui::TipLayout>>,
    /// The composer input's text as last painted, for hit-testing the pointer.
    harness_input_geometry: std::rc::Rc<std::cell::RefCell<Option<InputGeometry>>>,
    harness_input_scroll: gpui::ScrollHandle,
    /// A press in the composer's input, followed until the button comes up.
    harness_input_drag: Option<ComposerDrag>,
    /// The pointer is over the scrollback scrollbar; the thumb is drawn wide.
    scrollbar_hovered: bool,
    /// The scrollback thumb is being dragged: how far below its top it was grabbed.
    scrollbar_drag: Option<Pixels>,
    harness_input_scroll_task: Option<Task<()>>,
    /// The composer's caret blink: whether it is drawn now, when it last moved (it stays
    /// solid while typing), and the ticker.
    harness_caret_on: bool,
    /// The caret and anchor last asked of the harness, and when: its echoes of earlier asks
    /// still in flight are not shown, so the caret never steps back.
    harness_caret_asked: Option<(usize, Option<usize>, std::time::Instant)>,
    harness_caret_moved_at: std::time::Instant,
    harness_caret_task: Option<Task<()>>,
    /// The whole view's bounds as of the last frame, where the right-click menu is placed.
    view_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    harness_cards: Vec<xctx_term::HarnessCard>,
    open_harness_card: Option<String>,
    /// The harness's live widgets (todo, note, progress), pinned to the top of the pane.
    harness_widgets: Option<xctx_term::HarnessWidgets>,
    /// Live subagent snapshots reported by this parent harness (`OSC 7772;agents`).
    harness_agents: Vec<xctx_term::HarnessAgent>,
    /// Widgets folded to their header; local to this view.
    folded_widgets: HashSet<String>,
    /// Progress bars animating from their previous value.
    widget_bars: HashMap<String, crate::widgets_ui::BarMotion>,
    widget_bar_generation: u64,
    /// The inline editor open in a widget card (adding an item, editing one, renaming a card).
    widget_editor: Option<WidgetEditor>,
    /// An editor to open at the next frame, which has the window it needs.
    pending_widget_editor: Option<EditTarget>,
    /// The title of a list the user just created, renamed in place once the harness shows it.
    pending_new_list: Option<String>,
    /// The widget, and row, being dragged.
    widget_dragging: Option<(String, Option<usize>)>,
    /// Preserved top transcript line across an inline collapsible toggle while scrolled up.
    pending_scroll_top: Option<usize>,
    /// The right-click menu, while it is open.
    context_menu: Option<ContextMenu>,
    /// A link pressed with a plain click; it opens on release if the pointer is still on it.
    pressed_link: Option<TerminalLink>,
    /// Where a single-click selection was pressed, until the pointer moves far enough to drag.
    drag_origin: Option<Point<Pixels>>,
    /// The hover preview on screen.
    link_preview: Option<LinkPreview>,
    /// The link the pointer rests on, and the wait before its preview opens (then its load).
    link_preview_pending: Option<(String, Task<()>)>,
    /// The grace period after the pointer left the link or the preview, before it closes.
    link_preview_close: Option<Task<()>>,
    /// The pointer is over the preview.
    link_preview_hovered: bool,
    _event_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TerminalViewEvent> for TerminalView {}

/// The inline text input of a widget card, and what it edits.
struct WidgetEditor {
    target: EditTarget,
    input: Entity<PromptInput>,
    /// The text it opened with, so an unchanged edit sends nothing.
    original: String,
    _subscriptions: Vec<Subscription>,
}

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
            harness_effort_menu: false,
            harness_effort_scroll: 0.0,
            harness_effort_pending: None,
            harness_effort_closed_at: None,
            harness_tip: None,
            harness_tip_task: None,
            harness_tip_hidden_at: None,
            harness_tip_layout: Default::default(),
            harness_input_geometry: Default::default(),
            harness_input_scroll: gpui::ScrollHandle::new(),
            harness_input_drag: None,
            scrollbar_hovered: false,
            scrollbar_drag: None,
            harness_input_scroll_task: None,
            harness_caret_on: true,
            harness_caret_asked: None,
            harness_caret_moved_at: std::time::Instant::now(),
            harness_caret_task: None,
            view_bounds: Default::default(),
            harness_cards: Vec::new(),
            open_harness_card: None,
            harness_widgets: None,
            harness_agents: Vec::new(),
            folded_widgets: HashSet::new(),
            widget_bars: HashMap::new(),
            widget_bar_generation: 0,
            widget_editor: None,
            pending_widget_editor: None,
            pending_new_list: None,
            widget_dragging: None,
            pending_scroll_top: None,
            context_menu: None,
            pressed_link: None,
            drag_origin: None,
            link_preview: None,
            link_preview_pending: None,
            link_preview_close: None,
            link_preview_hovered: false,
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

    /// Whether the xctx harness is running in this terminal (it has reported its status and not cleared it).
    pub fn harness_running(&self) -> bool {
        self.harness_status.is_some()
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
                        if self.harness_effort_pending.is_some_and(|(level, _)| {
                            crate::harness_ui::THINK_LEVELS.get(level)
                                == Some(&status.thinking.as_str())
                        }) {
                            self.harness_effort_pending = None;
                        }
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
                        // Only one selection at a time: a new one in the composer clears
                        // the grid's, so Copy takes what was selected last.
                        if composer.selection().is_some()
                            && composer.selection() != self.harness_composer.selection()
                        {
                            self.session.clear_selection();
                        }
                        let mut composer = composer;
                        let reported = (composer.cursor, composer.anchor);
                        let shown = (self.harness_composer.cursor, self.harness_composer.anchor);
                        // An echo of an earlier ask, still in flight, with the text unchanged.
                        let stale_echo = composer.text == self.harness_composer.text
                            && self.harness_caret_asked.is_some_and(|(c, a, at)| {
                                (c, a) != reported && at.elapsed() < ECHO_HOLD
                            });
                        if self
                            .harness_caret_asked
                            .is_some_and(|(c, a, _)| (c, a) == reported)
                        {
                            self.harness_caret_asked = None;
                        }
                        if let Some(drag) = self.harness_input_drag.as_mut() {
                            // A late echo must not pull the caret back mid-drag; release
                            // resyncs.
                            drag.held_echo |= reported != shown;
                            (composer.cursor, composer.anchor) = shown;
                        } else if stale_echo {
                            (composer.cursor, composer.anchor) = shown;
                        }
                        if (composer.cursor, composer.anchor, &composer.text)
                            != (
                                self.harness_composer.cursor,
                                self.harness_composer.anchor,
                                &self.harness_composer.text,
                            )
                        {
                            self.caret_moved();
                        }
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
                    xctx_term::HarnessUiEvent::Widgets(widgets) => {
                        self.set_harness_widgets(widgets);
                    }
                    xctx_term::HarnessUiEvent::Agents(agents) => {
                        self.harness_agents = agents;
                    }
                    xctx_term::HarnessUiEvent::Clear => {
                        self.harness_status = None;
                        self.harness_composer = xctx_term::HarnessComposer::default();
                        self.harness_picker = None;
                        self.harness_cards.clear();
                        self.open_harness_card = None;
                        self.harness_effort_menu = false;
                        self.clear_harness_widgets();
                        self.harness_agents.clear();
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
                self.harness_effort_menu = false;
                self.clear_harness_widgets();
                self.harness_agents.clear();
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
        } else {
            self.completion = None;
            self.context_menu = None;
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
        // A key a widget card's input did not use bubbles up here; it is not the program's.
        if !self.focus_handle.is_focused(window) {
            return;
        }
        if self.context_menu.is_some() && self.context_menu_key(event, window, cx) {
            return;
        }
        if self.link_preview.is_some() || self.link_preview_pending.is_some() {
            self.close_link_preview(cx);
            if event.keystroke.key == "escape" {
                return;
            }
        }
        let keystroke = &event.keystroke;
        if self.harness_effort_menu {
            // The effort menu is xctx's own: Escape closes it, any other key closes it and goes on.
            self.harness_effort_menu = false;
            cx.notify();
            if keystroke.key == "escape" {
                cx.stop_propagation();
                return;
            }
        }
        if self.completion.is_some() && self.completion_key(event, cx) {
            return;
        }
        let modifiers = keystroke.modifiers;
        if modifiers.platform {
            if !modifiers.control && !modifiers.alt && !modifiers.shift {
                match keystroke.key.as_str() {
                    "c" => {
                        if self.copy_selection(cx) || self.copy_composer_selection(cx) {
                            cx.stop_propagation();
                        }
                    }
                    "x" => {
                        if self.cut_composer_selection(cx) {
                            cx.stop_propagation();
                        }
                    }
                    "v" => {
                        self.paste_clipboard(cx);
                        cx.stop_propagation();
                    }
                    "a" => {
                        if !self.select_all_composer(cx) {
                            self.session.select_all();
                        }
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
                    // Shift+Cmd+Left/Right select to the line's start/end in the composer,
                    // which the harness reads as Shift+Home/End.
                    "left" | "right" if self.harness_status.is_some() => {
                        let bytes: &[u8] = if keystroke.key == "left" {
                            b"\x1b[1;2H"
                        } else {
                            b"\x1b[1;2F"
                        };
                        self.write_input(bytes, cx);
                        cx.stop_propagation();
                    }
                    // Cmd+Shift+K clears scrollback history and redraws the screen (Cmd+K opens the palette).
                    "k" => {
                        self.clear_scrollback(cx);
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
            // Under the harness, Shift+Home/End select in the composer instead.
            let composer_key =
                self.harness_status.is_some() && matches!(keystroke.key.as_str(), "home" | "end");
            match keystroke.key.as_str() {
                _ if composer_key => {}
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

    /// Take a new widget set from the harness; an empty one hides the stack.
    fn set_harness_widgets(&mut self, widgets: xctx_term::HarnessWidgets) {
        let previous = self.harness_widgets.take();
        for widget in &widgets.widgets {
            let old = previous
                .as_ref()
                .and_then(|p| p.widgets.iter().find(|w| w.id == widget.id));
            let from = match old {
                Some(old) if (old.value - widget.value).abs() > f32::EPSILON => old.value,
                Some(_) => continue,
                // A new bar fills from empty.
                None => 0.0,
            };
            if widget.kind == xctx_term::HarnessWidgetKind::Progress {
                self.widget_bar_generation += 1;
                self.widget_bars.insert(
                    widget.id.clone(),
                    crate::widgets_ui::BarMotion {
                        from,
                        generation: self.widget_bar_generation,
                    },
                );
            }
        }
        let live: HashSet<&str> = widgets.widgets.iter().map(|w| w.id.as_str()).collect();
        self.widget_bars.retain(|id, _| live.contains(id.as_str()));
        self.folded_widgets.retain(|id| live.contains(id.as_str()));
        // The list the user just made has arrived: rename it in place.
        if let Some(title) = &self.pending_new_list
            && let Some(new) = widgets.widgets.iter().find(|w| {
                &w.title == title
                    && !previous
                        .as_ref()
                        .is_some_and(|p| p.widgets.iter().any(|old| old.id == w.id))
            })
        {
            self.pending_widget_editor = Some(EditTarget::Title { id: new.id.clone() });
            self.pending_new_list = None;
        }
        // An editor on a widget or row that is gone has nothing left to edit.
        if let Some(editor) = &self.widget_editor {
            let still_there = widgets
                .widgets
                .iter()
                .find(|w| w.id == editor.target.id())
                .is_some_and(|w| match editor.target {
                    EditTarget::Item { index, .. } => index < w.items.len(),
                    _ => true,
                });
            if !still_there {
                self.widget_editor = None;
            }
        }
        self.harness_widgets = (!widgets.widgets.is_empty()).then_some(widgets);
    }

    fn clear_harness_widgets(&mut self) {
        self.harness_widgets = None;
        self.folded_widgets.clear();
        self.widget_bars.clear();
        self.widget_editor = None;
        self.pending_widget_editor = None;
        self.pending_new_list = None;
        self.widget_dragging = None;
    }

    /// Send an edit made in a card to the harness, and show it at once; the harness's next
    /// `widgets` event has the final say.
    pub(crate) fn send_widget_edit(&mut self, edit: WidgetEdit, cx: &mut Context<Self>) {
        let _ = self.session.write(&edit.paste());
        if let Some(widgets) = self.harness_widgets.as_mut() {
            edit.apply(widgets);
            if widgets.widgets.is_empty() {
                self.harness_widgets = None;
            }
        }
        cx.notify();
    }

    fn harness_widget(&self, id: &str) -> Option<&xctx_term::HarnessWidget> {
        self.harness_widgets
            .as_ref()
            .and_then(|w| w.widgets.iter().find(|w| w.id == id))
    }

    /// The ✕ on a row: delete item `item_number` (from 1).
    pub(crate) fn delete_harness_widget_item(
        &mut self,
        id: &str,
        item_number: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(EditTarget::Item { id: edit_id, .. }) =
            self.widget_editor.as_ref().map(|e| &e.target)
            && edit_id == id
        {
            self.widget_editor = None;
        }
        self.send_widget_edit(
            WidgetEdit::Delete {
                id: id.to_owned(),
                item: item_number,
            },
            cx,
        );
    }

    /// "Clear done" in a card's header: one update that keeps the items not done.
    pub(crate) fn clear_done_harness_widget(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(edit) = self
            .harness_widget(id)
            .and_then(crate::widgets_ui::clear_done_edit)
        {
            self.widget_editor = None;
            self.send_widget_edit(edit, cx);
        }
    }

    /// The "New list" button: ask the harness for an empty list, then rename it in place.
    pub(crate) fn create_harness_widget(&mut self, cx: &mut Context<Self>) {
        let title = crate::widgets_ui::new_list_title(self.harness_widgets.as_ref());
        self.pending_new_list = Some(title.clone());
        self.send_widget_edit(WidgetEdit::Create { title }, cx);
    }

    pub(crate) fn harness_widget_drag_started(
        &mut self,
        dragging: (String, Option<usize>),
        cx: &mut Context<Self>,
    ) {
        self.widget_dragging = Some(dragging);
        cx.notify();
    }

    /// A row dropped on row `onto` (from 0) of the same list: move it there.
    pub(crate) fn drop_harness_widget_row(
        &mut self,
        id: &str,
        drag: &WidgetDrag,
        onto: usize,
        cx: &mut Context<Self>,
    ) {
        self.widget_dragging = None;
        if drag.id != id {
            return;
        }
        if let Some(edit) = drag
            .item
            .and_then(|from| crate::widgets_ui::move_for_drop(id, from, onto))
        {
            self.send_widget_edit(edit, cx);
        }
        cx.notify();
    }

    /// A row or card dropped on the terminal: paste its text, as typed, into the program.
    fn on_widget_drop(&mut self, drag: &WidgetDrag, window: &mut Window, cx: &mut Context<Self>) {
        self.widget_dragging = None;
        self.focus_handle.focus(window, cx);
        if drag.text.is_empty() {
            return;
        }
        let modes = self.session.modes();
        self.write_input(&input::encode_paste(&drag.text, modes.bracketed_paste), cx);
        cx.notify();
    }

    /// Open the inline editor on `target`, committing any editor already open, and focus it.
    pub(crate) fn open_widget_editor(
        &mut self,
        target: EditTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .widget_editor
            .as_ref()
            .is_some_and(|e| e.target == target)
        {
            return;
        }
        if let Some(editor) = self.widget_editor.take() {
            let text = editor.input.read(cx).value().to_owned();
            self.commit_widget_editor(&editor, &text, cx);
        }
        let Some(widget) = self.harness_widget(target.id()) else {
            return;
        };
        let (original, placeholder) = match &target {
            EditTarget::Add { .. } => (String::new(), "Add an item…"),
            EditTarget::Item { index, .. } => match widget.items.get(*index) {
                Some(item) => (item.text.clone(), "Item"),
                None => return,
            },
            EditTarget::Title { .. } => (widget.title.clone(), "Title"),
        };
        let input = cx.new(|cx| {
            let mut input = PromptInput::new(cx)
                .placeholder(placeholder)
                .dense(true)
                .submit_blank(true);
            input.set_value(&original, cx);
            input.select_all(cx);
            input
        });
        let focus = input.focus_handle(cx);
        let subscriptions = vec![
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &PromptEvent, window, cx| match event {
                    PromptEvent::Submit(text) => this.submit_widget_editor(text, window, cx),
                    PromptEvent::Cancel => this.close_widget_editor(window, cx),
                },
            ),
            // Clicking away keeps what was typed, as a click on another row or the terminal
            // would in any editor.
            cx.on_blur(&focus, window, |this, _, cx| {
                if let Some(editor) = this.widget_editor.take() {
                    let text = editor.input.read(cx).value().to_owned();
                    this.commit_widget_editor(&editor, &text, cx);
                    cx.notify();
                }
            }),
        ];
        focus.focus(window, cx);
        self.widget_editor = Some(WidgetEditor {
            target,
            input,
            original,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    /// Send what an editor holds, if it is something new.
    fn commit_widget_editor(&mut self, editor: &WidgetEditor, text: &str, cx: &mut Context<Self>) {
        let text = text.trim();
        if text.is_empty() || text == editor.original.trim() {
            return;
        }
        let id = editor.target.id().to_owned();
        let edit = match editor.target {
            EditTarget::Add { .. } => WidgetEdit::Add {
                id,
                text: text.to_owned(),
            },
            EditTarget::Item { index, .. } => WidgetEdit::Edit {
                id,
                item: index + 1,
                text: text.to_owned(),
            },
            EditTarget::Title { .. } => WidgetEdit::Rename {
                id,
                title: text.to_owned(),
            },
        };
        self.send_widget_edit(edit, cx);
    }

    /// Enter in the editor. Adding keeps the input open for the next item; blank Enter closes.
    fn submit_widget_editor(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.widget_editor.take() else {
            return;
        };
        let adding = matches!(editor.target, EditTarget::Add { .. });
        if adding && !text.trim().is_empty() {
            self.commit_widget_editor(&editor, text, cx);
            editor.input.update(cx, |input, cx| input.clear(cx));
            self.widget_editor = Some(editor);
            cx.notify();
            return;
        }
        self.commit_widget_editor(&editor, text, cx);
        // Taken first, so the blur that focusing the terminal causes finds nothing to commit.
        drop(editor);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Esc in the editor: close it without sending anything and give the keys back to the terminal.
    fn close_widget_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.widget_editor.take().is_some() {
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    /// A click on a todo checkbox: move item `item_number` (from 1) on to its next status.
    pub(crate) fn cycle_harness_widget_item(
        &mut self,
        id: &str,
        item_number: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(status) = self
            .harness_widget(id)
            .and_then(|w| w.items.get(item_number.wrapping_sub(1)))
            .map(|item| item.status.next())
        else {
            return;
        };
        self.send_widget_edit(
            WidgetEdit::Set {
                id: id.to_owned(),
                item: item_number,
                status,
            },
            cx,
        );
    }

    /// The ✕ on a widget: ask the harness to remove it.
    pub(crate) fn remove_harness_widget(&mut self, id: &str, cx: &mut Context<Self>) {
        if self
            .widget_editor
            .as_ref()
            .is_some_and(|e| e.target.id() == id)
        {
            self.widget_editor = None;
        }
        self.send_widget_edit(WidgetEdit::Remove { id: id.to_owned() }, cx);
    }

    /// Fold or unfold a widget to its header. Local to this view.
    pub(crate) fn toggle_harness_widget_fold(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.folded_widgets.remove(id) {
            self.folded_widgets.insert(id.to_owned());
        }
        cx.notify();
    }

    /// Ask the workspace to open the widgets in a pane of their own.
    pub(crate) fn pop_out_harness_widgets(&mut self, cx: &mut Context<Self>) {
        if let Some(widgets) = &self.harness_widgets {
            cx.emit(TerminalViewEvent::OpenWidgets {
                dir: widgets.dir.clone(),
            });
        }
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

    /// The pointer entered or left a composer control: its tooltip shows after the hover delay.
    pub(crate) fn hover_harness_tip(
        &mut self,
        id: &'static str,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if !hovered {
            if let Some((current, phase)) = self.harness_tip
                && current == id
            {
                if phase == HarnessTipPhase::Shown {
                    self.harness_tip_hidden_at = Some(std::time::Instant::now());
                }
                self.harness_tip = None;
                self.harness_tip_task = None;
                cx.notify();
            }
            return;
        }
        if self.harness_tip.is_some_and(|(current, _)| current == id) {
            return;
        }
        let warm = self
            .harness_tip_hidden_at
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(400));
        if warm {
            self.harness_tip = Some((id, HarnessTipPhase::Shown));
            self.harness_tip_task = None;
            cx.notify();
            return;
        }
        self.harness_tip = Some((id, HarnessTipPhase::Waiting));
        self.harness_tip_task = Some(cx.spawn(async move |view: WeakEntity<Self>, cx| {
            cx.background_executor().timer(HARNESS_TIP_DELAY).await;
            view.update(cx, |view, cx| {
                if view.harness_tip == Some((id, HarnessTipPhase::Waiting)) {
                    view.harness_tip = Some((id, HarnessTipPhase::Shown));
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// A press on a control hides its tooltip until the pointer leaves it.
    pub(crate) fn hide_harness_tip(&mut self, cx: &mut Context<Self>) {
        if let Some((id, phase)) = self.harness_tip
            && phase != HarnessTipPhase::Pressed
        {
            self.harness_tip = Some((id, HarnessTipPhase::Pressed));
            self.harness_tip_task = None;
            self.harness_tip_hidden_at = None;
            cx.notify();
        }
    }

    /// The effort level the bar shows: one just asked for, else the harness's.
    pub(crate) fn harness_effort_level(&self) -> Option<usize> {
        let status = self.harness_status.as_ref()?;
        if status.thinking.is_empty() {
            return None;
        }
        match self.harness_effort_pending {
            Some((level, at)) if at.elapsed() < std::time::Duration::from_secs(3) => Some(level),
            _ => Some(crate::harness_ui::think_level(&status.thinking)),
        }
    }

    /// The effort button: open or close its menu.
    pub(crate) fn toggle_harness_effort_menu(&mut self, cx: &mut Context<Self>) {
        let just_closed = self
            .harness_effort_closed_at
            .take()
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(400));
        if just_closed {
            return;
        }
        self.harness_effort_menu = !self.harness_effort_menu;
        if self.harness_effort_menu && self.harness_picker.is_some() {
            self.cancel_harness_picker(cx);
        }
        cx.notify();
    }

    /// A press outside the open effort menu closes it.
    pub(crate) fn close_harness_effort_menu(&mut self, cx: &mut Context<Self>) {
        if self.harness_effort_menu {
            self.harness_effort_menu = false;
            self.harness_effort_closed_at = Some(std::time::Instant::now());
            cx.notify();
        }
    }

    /// A row of the effort menu: set that level and close the menu.
    pub(crate) fn choose_harness_effort(&mut self, level: usize, cx: &mut Context<Self>) {
        self.harness_effort_menu = false;
        self.request_harness_effort(level, cx);
        cx.notify();
    }

    fn request_harness_effort(&mut self, level: usize, cx: &mut Context<Self>) {
        let Some(name) = crate::harness_ui::THINK_LEVELS.get(level) else {
            return;
        };
        if !self.harness_composer.text.is_empty() || self.harness_effort_level() == Some(level) {
            return;
        }
        self.harness_effort_pending = Some((level, std::time::Instant::now()));
        self.set_harness_thinking(name, cx);
    }

    /// The wheel over the effort button steps the level: up for more, down for less.
    pub(crate) fn scroll_harness_effort(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if event.touch_phase == TouchPhase::Started {
            self.harness_effort_scroll = 0.0;
        }
        let rows = match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            // A trackpad takes a longer swipe per step than a wheel notch.
            ScrollDelta::Pixels(pixels) => pixels.y / (window.line_height() * 2.0),
        };
        self.harness_effort_scroll += rows;
        let steps = self.harness_effort_scroll.trunc();
        self.harness_effort_scroll -= steps;
        let Some(current) = self.harness_effort_level() else {
            return;
        };
        if steps == 0.0 {
            return;
        }
        let last = crate::harness_ui::THINK_LEVELS.len() as isize - 1;
        let next = (current as isize + steps as isize).clamp(0, last) as usize;
        self.request_harness_effort(next, cx);
        cx.notify();
    }

    /// Set the reasoning level (`/think <level>`); only with an empty composer, as the
    /// command is typed into it.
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
            let harness_active = self.harness_status.is_some();
            match link {
                // Links a plain click opens show it without a modifier, like links anywhere on macOS.
                Some(l) if opens_on_plain_click(&l.target, harness_active) => Some(l),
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

    /// A link's path made absolute: `~` is the home folder, and a relative path is taken from
    /// the terminal's directory.
    fn resolve_link_path(&self, path: &str) -> PathBuf {
        let path = match path.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME").map_or_else(
                || PathBuf::from(path),
                |home| PathBuf::from(home).join(rest),
            ),
            None => PathBuf::from(path),
        };
        match self.session.working_directory() {
            Some(dir) if path.is_relative() => dir.join(path),
            _ => path,
        }
    }

    /// What the preview pane shows for `link`: a file, image or folder link, or a harness card.
    fn preview_target_for(&self, link: &TerminalLink) -> Option<PreviewTarget> {
        if let Some(id) = link
            .target
            .strip_prefix(crate::context_menu::HARNESS_CARD_PREFIX)
        {
            let card = self.harness_cards.iter().find(|c| c.id == id)?;
            let title = [card.title.as_str(), card.subtitle.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            return Some(PreviewTarget::Card {
                id: card.id.clone(),
                title,
                body: card.body.clone(),
                diff: card_is_diff(&card.title, &card.body),
            });
        }
        let TerminalLinkKind::Path { path, line, .. } = &link.kind else {
            return None;
        };
        let path = self.resolve_link_path(path);
        Some(if path.is_dir() {
            PreviewTarget::Directory { path }
        } else if is_image_path(&path) {
            PreviewTarget::Image { path }
        } else {
            PreviewTarget::Text { path, line: *line }
        })
    }

    /// Asks the workspace to show `target` in the preview pane; the hover preview closes.
    pub(crate) fn open_preview_target(&mut self, target: PreviewTarget, cx: &mut Context<Self>) {
        self.close_link_preview(cx);
        cx.emit(TerminalViewEvent::OpenPreview { target });
    }

    /// The cells of `link` on the pointer's row (else its first), in the view's coordinates.
    fn link_anchor(&self, link: &TerminalLink, row: usize) -> Option<Bounds<Pixels>> {
        let (grid, metrics) = (self.bounds?, self.metrics?);
        let span = link
            .spans
            .iter()
            .find(|s| s.row == row)
            .or_else(|| link.spans.first())?;
        let view = self.view_bounds.get().unwrap_or(grid);
        let origin = grid.origin - view.origin;
        Some(Bounds::new(
            origin
                + point(
                    metrics.cell_width * span.start_col as f32,
                    metrics.line_height * span.row as f32,
                ),
            size(
                metrics.cell_width * (span.end_col + 1 - span.start_col) as f32,
                metrics.line_height,
            ),
        ))
    }

    /// The pointer moved over grid cell `point`: a link it rests on opens its preview after
    /// [`PREVIEW_DWELL`]; leaving the link closes the shown one after [`PREVIEW_GRACE`].
    fn update_link_preview(&mut self, point: ViewportPoint, cx: &mut Context<Self>) {
        let link = (!self.selection_dragging && self.context_menu.is_none())
            .then(|| self.session.link_at(point))
            .flatten()
            .filter(|link| {
                link.target
                    .starts_with(crate::context_menu::HARNESS_CARD_PREFIX)
                    || matches!(link.kind, TerminalLinkKind::Path { .. })
            });
        let Some(link) = link else {
            self.link_preview_pending = None;
            self.schedule_link_preview_close(cx);
            return;
        };
        if self
            .link_preview
            .as_ref()
            .is_some_and(|p| p.target == link.target)
        {
            self.link_preview_close = None;
            return;
        }
        if self
            .link_preview_pending
            .as_ref()
            .is_some_and(|(target, _)| *target == link.target)
        {
            return;
        }
        self.schedule_link_preview_close(cx);
        let Some(anchor) = self.link_anchor(&link, point.row) else {
            return;
        };
        let target = link.target.clone();
        let task = cx.spawn(async move |view: WeakEntity<Self>, cx| {
            cx.background_executor().timer(PREVIEW_DWELL).await;
            // Cards are in memory; files are read off the main thread.
            let Ok(Some((open, card))) = view.update(cx, |view, _| {
                let open = view.preview_target_for(&link)?;
                let card = match &open {
                    PreviewTarget::Card { id, .. } => view
                        .harness_cards
                        .iter()
                        .find(|c| c.id == *id)
                        .map(card_preview),
                    _ => None,
                };
                Some((open, card))
            }) else {
                return;
            };
            let content = match &open {
                PreviewTarget::Card { .. } => card,
                PreviewTarget::Text { path, line } => {
                    let (path, line) = (path.clone(), *line);
                    cx.background_executor()
                        .spawn(async move { load_path_preview(&path, line) })
                        .await
                }
                PreviewTarget::Image { path } | PreviewTarget::Directory { path } => {
                    let path = path.clone();
                    cx.background_executor()
                        .spawn(async move { load_path_preview(&path, None) })
                        .await
                }
            };
            let _ = view.update(cx, |view, cx| {
                let still = view
                    .link_preview_pending
                    .as_ref()
                    .is_some_and(|(t, _)| *t == link.target);
                if !still {
                    return;
                }
                view.link_preview_pending = None;
                // Every word looks like a bare filename: only one on disk has a preview.
                if let Some(content) = content {
                    view.show_link_preview(link.target.clone(), anchor, content, Some(open), cx);
                }
            });
        });
        self.link_preview_pending = Some((target, task));
    }

    fn show_link_preview(
        &mut self,
        target: String,
        anchor: Bounds<Pixels>,
        content: PreviewContent,
        open: Option<PreviewTarget>,
        cx: &mut Context<Self>,
    ) {
        self.link_preview_close = None;
        self.link_preview_hovered = false;
        self.link_preview = Some(LinkPreview {
            target,
            anchor,
            content,
            open,
            scroll: gpui::ScrollHandle::new(),
        });
        cx.notify();
    }

    /// Closes the shown preview after [`PREVIEW_GRACE`], unless the pointer is in it by then.
    fn schedule_link_preview_close(&mut self, cx: &mut Context<Self>) {
        if self.link_preview.is_none() || self.link_preview_close.is_some() {
            return;
        }
        self.link_preview_close = Some(cx.spawn(async move |view: WeakEntity<Self>, cx| {
            cx.background_executor().timer(PREVIEW_GRACE).await;
            let _ = view.update(cx, |view, cx| {
                view.link_preview_close = None;
                if !view.link_preview_hovered && view.link_preview.take().is_some() {
                    cx.notify();
                }
            });
        }));
    }

    /// Closes the preview now, and forgets a pending one.
    pub(crate) fn close_link_preview(&mut self, cx: &mut Context<Self>) {
        self.link_preview_pending = None;
        self.link_preview_close = None;
        self.link_preview_hovered = false;
        if self.link_preview.take().is_some() {
            cx.notify();
        }
    }

    /// The pointer entered or left the preview.
    pub(crate) fn link_preview_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.link_preview_hovered = hovered;
        if hovered {
            self.link_preview_close = None;
        } else {
            self.schedule_link_preview_close(cx);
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
        self.close_link_preview(cx);
        // A click on the terminal while a harness picker is open only closes the picker.
        if self.dismiss_harness_picker(cx) {
            return;
        }
        let Some((point, side)) = self.point_for(event.position) else {
            return;
        };
        // A plain click on the harness's own `xctx://` links (and its `file://` links while it
        // runs) opens them when the button comes up still over the link, as macOS links do.
        if event.button == gpui::MouseButton::Left
            && !event.modifiers.control
            && !event.modifiers.alt
            && !event.modifiers.shift
            && let Some(link) = self.session.link_at(point)
            && (is_xctx_link(&link.target)
                || (!event.modifiers.platform
                    && opens_on_plain_click(&link.target, self.harness_status.is_some())))
        {
            if event.click_count <= 1 {
                self.pressed_link = Some(link);
                cx.notify();
            }
            return;
        }
        // Cmd+Click opens a file path, URL, or OSC 8 hyperlink even if mouse reporting is on.
        if event.button == gpui::MouseButton::Left
            && event.modifiers.platform
            && !event.modifiers.control
            && !event.modifiers.alt
            && let Some(link) = self.session.link_at(point)
        {
            self.open_link(link, cx);
            return;
        }
        let modes = self.session.modes();
        // A right-click, or Control-click, opens the menu unless the program takes the mouse.
        let menu_click = event.button == gpui::MouseButton::Right
            || (event.button == gpui::MouseButton::Left
                && event.modifiers.control
                && !event.modifiers.platform
                && !event.modifiers.alt
                && !event.modifiers.shift);
        if menu_click && !reports_mouse(&modes, event.modifiers) {
            self.open_context_menu(point, event.position, cx);
            return;
        }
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
        self.drag_origin = None;
        match mode {
            Some(mode) => self.session.start_selection(mode, point, side),
            // Shift-click extends the selection to the click.
            None if event.modifiers.shift && self.session.has_selection() => {
                self.session.update_selection(point, side);
            }
            // Empty until the pointer has moved a few points; cleared on release if it never
            // does, so a click never leaves a one-cell selection behind. Option-drag selects a
            // rectangle.
            None => {
                let mode = if event.modifiers.alt {
                    SelectionMode::Block
                } else {
                    SelectionMode::Cell
                };
                self.session.start_selection(mode, point, side);
                self.drag_origin = Some(event.position);
            }
        }
        self.selection_dragging = true;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, hovered: bool, cx: &mut Context<Self>) {
        if self.harness_input_drag.is_some() {
            if event.pressed_button == Some(gpui::MouseButton::Left) {
                self.composer_drag_to(event.position, cx);
            } else {
                self.end_composer_drag();
            }
            return;
        }
        if !hovered {
            if self.pointer_cell.take().is_some() || self.hovered_link.take().is_some() {
                cx.notify();
            }
            self.link_preview_pending = None;
            self.schedule_link_preview_close(cx);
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
            if event.pressed_button.is_none() {
                self.update_link_preview(point, cx);
            }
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
            // A drag starts once the pointer is a few points from the press, not on the first
            // jitter across the middle of a cell.
            if let Some(origin) = self.drag_origin {
                let (dx, dy) = (
                    f32::from(event.position.x - origin.x),
                    f32::from(event.position.y - origin.y),
                );
                if dx * dx + dy * dy < DRAG_THRESHOLD * DRAG_THRESHOLD {
                    return;
                }
                self.drag_origin = None;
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
        if event.button == gpui::MouseButton::Left && self.scrollbar_drag.take().is_some() {
            cx.notify();
            return;
        }
        if event.button == gpui::MouseButton::Left && self.harness_input_drag.is_some() {
            self.end_composer_drag();
            return;
        }
        if event.button == gpui::MouseButton::Left
            && let Some(pressed) = self.pressed_link.take()
        {
            cx.notify();
            let released_on = self
                .point_for(event.position)
                .and_then(|(point, _)| self.session.link_at(point));
            if released_on.is_some_and(|link| link.target == pressed.target) {
                self.activate_link(pressed, cx);
            }
            return;
        }
        if event.button == gpui::MouseButton::Left && self.selection_dragging {
            self.selection_dragging = false;
            // A click without a drag leaves no selection behind.
            if self.drag_origin.take().is_some() || !self.session.has_selection() {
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

    /// A wheel or trackpad scroll over the completion popup moves its selection a row per
    /// row's height scrolled (down the list for content moving up).
    fn scroll_completion(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if event.touch_phase == TouchPhase::Started {
            self.scroll_remainder = 0.0;
        }
        let delta = match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / COMPLETION_ROW,
        };
        self.scroll_remainder += delta;
        let whole = self.scroll_remainder.trunc();
        self.scroll_remainder -= whole;
        if whole != 0.0
            && let Some(popup) = self.completion.as_mut()
        {
            // Stops at the ends rather than wrapping, so a long flick never jumps around.
            let last = popup.len().saturating_sub(1) as isize;
            popup.selected = (popup.selected as isize - whole as isize).clamp(0, last) as usize;
            cx.notify();
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let Some(metrics) = self.metrics else {
            return;
        };
        // The links move under a preview anchored to them.
        self.close_link_preview(cx);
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

    /// Opens `link` as a click on it does: the harness's own links run in the harness, keeping
    /// the scroll position; others go to the workspace.
    fn activate_link(&mut self, link: TerminalLink, cx: &mut Context<Self>) {
        let paste = harness_action_paste(&link.target).or_else(|| harness_card_paste(&link.target));
        if paste.is_some() || link.target == HARNESS_TOGGLE {
            // The harness redraws its transcript; come back to the same line afterwards.
            let offset = self.session.display_offset();
            if offset > 0 {
                self.pending_scroll_top = Some(self.session.history_size().saturating_sub(offset));
            }
            let _ = self.session.write(paste.as_deref().unwrap_or(b"\x0f"));
            return;
        }
        self.open_link(link, cx);
    }

    /// Opens a file, URL or OSC 8 link: while the harness runs, a file link shows in the
    /// preview pane beside this one; otherwise the workspace opens it as before.
    fn open_link(&mut self, link: TerminalLink, cx: &mut Context<Self>) {
        if self.harness_status.is_some()
            && matches!(link.kind, TerminalLinkKind::Path { .. })
            && let Some(target) = self.preview_target_for(&link)
            // A missing file is reported by the workspace's usual open.
            && match &target {
                PreviewTarget::Text { path, .. } => path.is_file(),
                _ => true,
            }
        {
            self.open_preview_target(target, cx);
            return;
        }
        cx.emit(TerminalViewEvent::OpenLink {
            target: link.target,
            kind: link.kind,
            working_dir: self.session.working_directory(),
        });
    }

    /// Clears the scrollback and has the program redraw its screen.
    fn clear_scrollback(&mut self, cx: &mut Context<Self>) {
        self.session.clear_history();
        self.write_input(&[0x0c], cx);
        cx.notify();
    }

    /// A right-click at `point` (`position` in the window): selects the word there when nothing
    /// is selected, as macOS does, then opens the menu at the pointer.
    fn open_context_menu(
        &mut self,
        point: ViewportPoint,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        // Every word looks like a bare `ls` filename; only one that names something on disk is
        // offered as a link.
        let working_dir = self.session.working_directory();
        let link = self.session.link_at(point).filter(|link| match &link.kind {
            _ if is_xctx_link(&link.target) => false,
            TerminalLinkKind::Path { path, .. } if !link.target.starts_with("file://") => {
                let path = std::path::Path::new(path);
                match &working_dir {
                    Some(dir) if path.is_relative() => dir.join(path).exists(),
                    _ => path.exists(),
                }
            }
            _ => true,
        });
        // A right-click on a link acts on the link; elsewhere it selects the word first.
        if !self.session.has_selection() && link.is_none() {
            let word_char = self
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.cell(point.row, point.col))
                .is_some_and(|cell| !cell.c.is_whitespace() && cell.c != '\0');
            if word_char {
                self.session
                    .start_selection(SelectionMode::Word, point, Side::Left);
            }
        }
        let origin = self
            .view_bounds
            .get()
            .or(self.bounds)
            .map_or_else(Point::default, |b| b.origin);
        self.selection_dragging = false;
        self.drag_origin = None;
        self.hovered_link = None;
        self.context_menu = Some(ContextMenu::new(
            position - origin,
            self.session.has_selection(),
            link,
            self.harness_status.is_some(),
        ));
        cx.notify();
    }

    /// Moves the harness's caret to `cursor`, selecting from `anchor` (character indices),
    /// and shows it at once; the harness's next composer update confirms it. Sends nothing
    /// when neither changed.
    fn set_composer_selection(
        &mut self,
        cursor: usize,
        anchor: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let len = self.harness_composer.text.chars().count();
        let cursor = cursor.min(len);
        let anchor = anchor.map(|a| a.min(len)).filter(|&a| a != cursor);
        if (self.harness_composer.cursor, self.harness_composer.anchor) == (cursor, anchor) {
            return;
        }
        let _ = self.session.write(&input_message(cursor, anchor));
        self.harness_caret_asked = Some((cursor, anchor, std::time::Instant::now()));
        self.harness_composer.cursor = cursor;
        self.harness_composer.anchor = anchor;
        self.caret_moved();
        cx.notify();
    }

    /// The character under `position` in the composer's input, by its last layout.
    fn composer_char_at(&self, position: Point<Pixels>) -> usize {
        self.harness_input_geometry
            .borrow()
            .as_ref()
            .map_or(0, |geometry| geometry.char_for_position(position))
    }

    /// A left press in the composer's input: the caret goes there (Shift extends the
    /// selection from its anchor), a double-click selects a word, a triple-click a line, and
    /// a drag follows until release.
    pub(crate) fn composer_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.modifiers;
        if mods.control && !mods.platform && !mods.alt && !mods.shift {
            self.composer_context_menu(event.position, window, cx);
            return;
        }
        self.focus_handle.focus(window, cx);
        self.dismiss_harness_picker(cx);
        self.completion = None;
        self.context_menu = None;
        if self.session.has_selection() {
            self.session.clear_selection();
        }
        cx.notify();
        let composer = &self.harness_composer;
        if composer.text.is_empty() {
            return;
        }
        let text = composer.text.clone();
        let len = text.chars().count();
        let index = self.composer_char_at(event.position);
        let (cursor, anchor, granularity) = match event.click_count {
            0 | 1 if mods.shift => {
                let anchor = composer.anchor.unwrap_or(composer.cursor);
                (index, anchor, Granularity::Char)
            }
            0 | 1 => (index, index, Granularity::Char),
            // A secret field selects all of itself, as macOS's secure fields do.
            _ if composer.secret => (len, 0, Granularity::Line(0..len)),
            2 => {
                let word = word_range(&text, index);
                (word.end, word.start, Granularity::Word(word))
            }
            _ => {
                let line = line_range(&text, index);
                (line.end, line.start, Granularity::Line(line))
            }
        };
        self.harness_input_drag = Some(ComposerDrag {
            anchor,
            granularity,
            position: event.position,
            autoscroll: false,
            held_echo: false,
        });
        self.set_composer_selection(cursor, Some(anchor), cx);
    }

    /// The pointer moved with the button held after a press in the composer.
    fn composer_drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.harness_input_drag.as_mut() else {
            return;
        };
        drag.position = position;
        let area = self.harness_input_scroll.bounds();
        let scrollable = self.harness_input_scroll.max_offset().y > px(0.0);
        let outside = position.y < area.top() || position.y > area.bottom();
        let start_ticker = scrollable && outside && !drag.autoscroll;
        drag.autoscroll = scrollable && outside;
        if start_ticker {
            self.harness_input_scroll_task =
                Some(cx.spawn(async move |view: WeakEntity<Self>, cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(40))
                            .await;
                        let more = view
                            .update(cx, |view, cx| view.composer_autoscroll(cx))
                            .unwrap_or(false);
                        if !more {
                            break;
                        }
                    }
                }));
        }
        self.composer_drag_select(cx);
    }

    /// Selects from the drag's anchor to the pointer, by the unit the press began with.
    fn composer_drag_select(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.harness_input_drag.as_ref() else {
            return;
        };
        let index = self.composer_char_at(drag.position);
        let (cursor, anchor) = drag.selection_to(&self.harness_composer.text, index);
        self.set_composer_selection(cursor, Some(anchor), cx);
    }

    /// One step of scrolling the input while a drag rests past its top or bottom edge, faster
    /// the further out the pointer is. Returns whether to keep going.
    fn composer_autoscroll(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(drag) = self.harness_input_drag.as_ref().filter(|d| d.autoscroll) else {
            return false;
        };
        let area = self.harness_input_scroll.bounds();
        let offset = self.harness_input_scroll.offset();
        let max = self.harness_input_scroll.max_offset().y;
        let (beyond, up) = if drag.position.y < area.top() {
            (f32::from(area.top() - drag.position.y), true)
        } else {
            (f32::from(drag.position.y - area.bottom()), false)
        };
        let step = px((beyond / 2.0).clamp(4.0, 24.0));
        let y = if up {
            (offset.y + step).min(px(0.0))
        } else {
            (offset.y - step).max(-max)
        };
        if y != offset.y {
            self.harness_input_scroll.set_offset(point(offset.x, y));
            cx.notify();
        }
        self.composer_drag_select(cx);
        true
    }

    /// The button came up after a press in the composer: stop following, and make sure the
    /// harness holds the selection shown (an echo may have been held back mid-drag).
    fn end_composer_drag(&mut self) {
        self.harness_input_scroll_task = None;
        if self
            .harness_input_drag
            .take()
            .is_some_and(|drag| drag.held_echo)
        {
            let c = &self.harness_composer;
            let _ = self.session.write(&input_message(c.cursor, c.anchor));
        }
    }

    /// A right-click (or Control-click) in the composer's input: selects the word there
    /// unless it is in the selection already, then opens Cut / Copy / Paste / Select All.
    pub(crate) fn composer_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        self.dismiss_harness_picker(cx);
        self.harness_input_drag = None;
        self.completion = None;
        if self.session.has_selection() {
            self.session.clear_selection();
        }
        let text = self.harness_composer.text.clone();
        if !text.is_empty() {
            let index = self.composer_char_at(position);
            let inside = self
                .harness_composer
                .selection()
                .is_some_and(|r| r.start <= index && index <= r.end);
            if !inside {
                let word = word_range(&text, index);
                let on_word = !self.harness_composer.secret
                    && text
                        .chars()
                        .nth(word.start)
                        .is_some_and(|c| c.is_alphanumeric() || c == '_');
                if on_word {
                    self.set_composer_selection(word.end, Some(word.start), cx);
                } else {
                    self.set_composer_selection(index, None, cx);
                }
            }
        }
        let can_copy = self.harness_composer.selection().is_some() && !self.harness_composer.secret;
        let origin = self
            .view_bounds
            .get()
            .or(self.bounds)
            .map_or_else(Point::default, |b| b.origin);
        self.context_menu = Some(ContextMenu::composer(
            position - origin,
            can_copy,
            !text.is_empty(),
        ));
        cx.notify();
    }

    /// Copies the composer's selected text (never a secret's). Returns whether it did.
    fn copy_composer_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if self.harness_status.is_none() {
            return false;
        }
        match self.harness_composer.selected_text() {
            Some(text) if !text.is_empty() => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                true
            }
            _ => false,
        }
    }

    /// Asks the harness to drop attached image `index`, and hides its chip at once.
    pub(crate) fn remove_harness_image(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.harness_composer.images.len() {
            return;
        }
        let _ = self.session.write(&remove_image_message(index));
        self.harness_composer.images.remove(index);
        self.hide_harness_tip(cx);
        cx.notify();
    }

    /// Copies the composer's selection and has the harness delete it. Returns whether it did.
    fn cut_composer_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(range) = self.harness_composer.selection() else {
            return false;
        };
        if !self.copy_composer_selection(cx) {
            return false;
        }
        let _ = self.session.write(CUT_MESSAGE);
        // Shown at once; the harness's update follows.
        let composer = &mut self.harness_composer;
        composer.text = composer
            .text
            .chars()
            .enumerate()
            .filter(|(i, _)| !range.contains(i))
            .map(|(_, c)| c)
            .collect();
        composer.cursor = range.start;
        composer.anchor = None;
        self.caret_moved();
        cx.notify();
        true
    }

    /// Selects all of the composer's text, when the harness is running and has some.
    fn select_all_composer(&mut self, cx: &mut Context<Self>) -> bool {
        if self.harness_status.is_none() || self.harness_composer.text.is_empty() {
            return false;
        }
        self.session.clear_selection();
        let len = self.harness_composer.text.chars().count();
        self.set_composer_selection(len, Some(0), cx);
        true
    }

    /// The caret moved or the text changed: show the caret solid until the next blink.
    fn caret_moved(&mut self) {
        self.harness_caret_on = true;
        self.harness_caret_moved_at = std::time::Instant::now();
    }

    /// Keeps the composer caret blinking at macOS's rate while the view is focused under
    /// the harness; stops otherwise.
    fn update_caret_blink(&mut self, focused: bool, cx: &mut Context<Self>) {
        let wanted = focused && self.harness_status.is_some();
        if !wanted {
            self.harness_caret_task = None;
            self.harness_caret_on = true;
            return;
        }
        if self.harness_caret_task.is_some() {
            return;
        }
        self.harness_caret_task = Some(cx.spawn(async move |view: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor().timer(CARET_BLINK).await;
                let alive = view.update(cx, |view, cx| {
                    let on = view.harness_caret_moved_at.elapsed() < CARET_BLINK
                        || !view.harness_caret_on;
                    if on != view.harness_caret_on {
                        view.harness_caret_on = on;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    pub(crate) fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn highlight_context_menu_row(
        &mut self,
        row: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if let Some(menu) = self.context_menu.as_mut()
            && menu.highlighted != row
        {
            menu.highlighted = row;
            cx.notify();
        }
    }

    /// Runs row `index` of the menu and closes it.
    pub(crate) fn pick_context_menu_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.context_menu.take() else {
            return;
        };
        cx.notify();
        self.focus_handle.focus(window, cx);
        let Some(action) = menu.action_at(index) else {
            return;
        };
        if menu.composer {
            match action {
                MenuAction::Cut => {
                    self.cut_composer_selection(cx);
                }
                MenuAction::Copy => {
                    self.copy_composer_selection(cx);
                }
                MenuAction::Paste => self.paste_clipboard(cx),
                MenuAction::SelectAll => {
                    self.select_all_composer(cx);
                }
                _ => {}
            }
            return;
        }
        let selected = self.session.selected_text().filter(|t| !t.is_empty());
        match action {
            MenuAction::Cut => {}
            MenuAction::Copy => {
                self.copy_selection(cx);
            }
            MenuAction::Paste => self.paste_clipboard(cx),
            MenuAction::SelectAll => self.session.select_all(),
            MenuAction::ClearScrollback => self.clear_scrollback(cx),
            MenuAction::OpenLink => {
                if let Some(link) = menu.link {
                    self.activate_link(link, cx);
                }
            }
            MenuAction::CopyLink => {
                if let Some(link) = menu.link {
                    let text = match link.kind {
                        TerminalLinkKind::Path { path, .. } => path,
                        _ => link.target,
                    };
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            MenuAction::CopyMarkdown => {
                if let Some(text) = selected {
                    cx.write_to_clipboard(ClipboardItem::new_string(markdown_code_block(&text)));
                }
            }
            MenuAction::AskAgent => {
                if let Some(text) = selected {
                    let modes = self.session.modes();
                    let quoted = quote_for_agent(&text);
                    self.write_input(&input::encode_paste(&quoted, modes.bracketed_paste), cx);
                }
            }
        }
    }

    /// A key while the menu is open: ↑↓ move the highlight, ⏎ runs it, Esc closes the menu.
    /// Any other key closes the menu and goes on as usual. Returns whether the key was used.
    fn context_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.context_menu.as_mut() else {
            return false;
        };
        match event.keystroke.key.as_str() {
            "up" => menu.move_highlight(-1),
            "down" => menu.move_highlight(1),
            "enter" | "space" => {
                if let Some(index) = menu.highlighted {
                    self.pick_context_menu_row(index, window, cx);
                }
            }
            "escape" => self.context_menu = None,
            _ => {
                self.context_menu = None;
                cx.notify();
                return false;
            }
        }
        cx.stop_propagation();
        cx.notify();
        true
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
        // A link a plain click opens is lit like a button under the pointer, darker while pressed.
        let harness_active = self.harness_status.is_some();
        let hover_fill = self
            .hovered_link
            .as_ref()
            .filter(|l| opens_on_plain_click(&l.target, harness_active))
            .map(|l| {
                let pressed = self
                    .pressed_link
                    .as_ref()
                    .is_some_and(|p| p.target == l.target);
                Hsla::from(self.theme.foreground).opacity(if pressed { 0.2 } else { 0.11 })
            });
        let frame = FrameLayout {
            bounds,
            metrics,
            font: &self.font,
            theme: &self.theme,
            hovered_spans,
            hover_fill,
            // The harness's own links read as buttons; links to files and pages are underlined.
            hover_underline: !self
                .hovered_link
                .as_ref()
                .is_some_and(|l| is_xctx_link(&l.target)),
            // The harness's composer has the caret; a grid cursor would be a second one.
            hide_cursor: harness_active,
            thumb_wide: self.scrollbar_hovered || self.scrollbar_drag.is_some(),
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
    hover_fills: Vec<(Bounds<Pixels>, Hsla)>,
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
    /// The background of the hovered link's cells, when it is one a plain click opens.
    hover_fill: Option<Hsla>,
    /// Whether the hovered link is underlined.
    hover_underline: bool,
    /// Whether to leave the grid cursor out.
    hide_cursor: bool,
    /// Whether the scrollback thumb is drawn wide (hovered or dragged).
    thumb_wide: bool,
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
            let width = if self.thumb_wide {
                THUMB_WIDE
            } else {
                THUMB_WIDTH
            };
            let origin = point(
                self.bounds.right() - width - THUMB_INSET,
                self.bounds.top() + top,
            );
            let color: Hsla = theme.scrollback_indicator.into();
            (
                Bounds::new(origin, size(width, height)),
                // A touch stronger while it is wide, so it reads as grabbable.
                if self.thumb_wide {
                    color.alpha((color.a * 1.4).min(1.0))
                } else {
                    color
                },
            )
        });

        let underline_color: Hsla = theme.ansi[4].into();
        let span_rects: Vec<Bounds<Pixels>> = self
            .hovered_spans
            .iter()
            .filter(|span| span.row < snapshot.rows && span.start_col <= span.end_col)
            .map(|span| {
                let end = span.end_col.min(snapshot.cols.saturating_sub(1));
                let len = end.saturating_sub(span.start_col) + 1;
                self.cells_bounds(span.row, span.start_col, len)
            })
            .collect();
        let hover_fills = self
            .hover_fill
            .map(|color| {
                span_rects
                    .iter()
                    .map(|rect| {
                        // A little wider than the text, so the glyphs do not touch the edge.
                        let pad = px(2.0);
                        let rect = Bounds::new(
                            point(rect.origin.x - pad, rect.origin.y),
                            size(rect.size.width + pad * 2.0, rect.size.height),
                        );
                        (rect, color)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let underline_color = if self.hover_fill.is_some() {
            underline_color.opacity(0.7)
        } else {
            underline_color
        };
        let hover_underlines = span_rects
            .iter()
            .filter(|_| self.hover_underline)
            .map(|cell_rect| {
                let line_rect = Bounds::new(
                    point(cell_rect.origin.x, cell_rect.bottom() - px(1.5)),
                    size(cell_rect.size.width, px(1.0)),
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
            hover_fills,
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
        if !cursor_is_drawn(snapshot, self.hide_cursor) {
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
        for (bounds, color) in self.hover_fills {
            window.paint_quad(fill(bounds, color).corner_radii(px(3.0)));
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
            window.paint_quad(fill(bounds, color).corner_radii(bounds.size.width / 2.0));
        }
    }
}

/// Whether the grid cursor is drawn: the program shows it (`DECTCEM`), the view follows the
/// live screen, and the harness's composer does not have the caret.
fn cursor_is_drawn(snapshot: &GridSnapshot, hide_cursor: bool) -> bool {
    !hide_cursor && snapshot.cursor.visible && snapshot.display_offset == 0
}

/// The strip along the right edge where the scrollback thumb is drawn.
fn thumb_track(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let width = THUMB_WIDE + THUMB_INSET * 3.0;
    Bounds::new(
        point(bounds.right() - width, bounds.top()),
        size(width, bounds.size.height),
    )
}

/// Registers the frame's mouse handlers, which forward to the view.
fn register_mouse_handlers(
    view: WeakEntity<TerminalView>,
    hitbox: Hitbox,
    thumb_hitbox: Option<Hitbox>,
    pointer_link: bool,
    scrollbar_dragging: bool,
    window: &mut Window,
) {
    // An I-beam over text, a hand over a link, an arrow over the scrollbar.
    let cursor = if pointer_link {
        CursorStyle::PointingHand
    } else {
        CursorStyle::IBeam
    };
    window.set_cursor_style(cursor, &hitbox);
    if let Some(thumb) = &thumb_hitbox {
        window.set_cursor_style(CursorStyle::Arrow, thumb);
    }
    if scrollbar_dragging {
        // The pointer leaves the narrow track while dragging; keep the arrow everywhere.
        window.set_window_cursor_style(CursorStyle::Arrow);
    }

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
    window.on_mouse_event({
        let view = view.clone();
        let hitbox = hitbox.clone();
        move |event: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
                let _ = view.update(cx, |view, cx| view.on_scroll(event, cx));
            }
        }
    });
    // Registered last, so these run before the grid's own (bubble listeners run in reverse):
    // the scrollbar takes its presses and drags, and the grid never sees them.
    window.on_mouse_event({
        let view = view.clone();
        let thumb = thumb_hitbox.clone();
        move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let over = thumb.as_ref().is_some_and(|thumb| thumb.is_hovered(window));
            let _ = view.update(cx, |view, cx| {
                if view.scrollbar_hover_or_drag(event, over, cx) {
                    cx.stop_propagation();
                }
            });
        }
    });
    if let Some(thumb) = thumb_hitbox {
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble
                && event.button == gpui::MouseButton::Left
                && thumb.is_hovered(window)
            {
                cx.stop_propagation();
                let _ = view.update(cx, |view, cx| view.scrollbar_mouse_down(event, window, cx));
            }
        });
    }
}

impl TerminalView {
    /// The scrollback thumb's top and height within the grid, if it is shown.
    fn scrollbar_thumb(&self) -> Option<(Bounds<Pixels>, Pixels, Pixels)> {
        let snapshot = self.snapshot.as_ref()?;
        let bounds = self.bounds?;
        let (top, height) = scrollback_thumb(
            snapshot.display_offset,
            snapshot.history_size,
            snapshot.rows,
            bounds.size.height,
            THUMB_MIN_HEIGHT,
        )?;
        Some((bounds, top, height))
    }

    /// A left press on the scrollbar: on the thumb it starts a drag; above or below it, it
    /// pages up or down.
    fn scrollbar_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        let Some((bounds, top, height)) = self.scrollbar_thumb() else {
            return;
        };
        let y = event.position.y - bounds.top();
        if y < top {
            self.session.scroll_page(1);
        } else if y > top + height {
            self.session.scroll_page(-1);
        } else {
            self.scrollbar_drag = Some(y - top);
        }
        cx.notify();
    }

    /// Follows the pointer over the scrollbar (it widens while hovered) and, during a thumb
    /// drag, scrolls so the thumb stays under the pointer. Returns whether the move was the
    /// scrollbar's (a drag), so the grid ignores it.
    fn scrollbar_hover_or_drag(
        &mut self,
        event: &MouseMoveEvent,
        over: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if over != self.scrollbar_hovered {
            self.scrollbar_hovered = over;
            cx.notify();
        }
        let Some(grab) = self.scrollbar_drag else {
            return false;
        };
        if event.pressed_button != Some(gpui::MouseButton::Left) {
            // The button came up outside the window.
            self.scrollbar_drag = None;
            cx.notify();
            return false;
        }
        let Some(bounds) = self.bounds else {
            return true;
        };
        let (history, rows) = {
            let snapshot = self.session.snapshot();
            (snapshot.history_size, snapshot.rows)
        };
        if history == 0 || rows == 0 {
            return true;
        }
        let track = bounds.size.height;
        let total = (history + rows) as f32;
        let height = (track * (rows as f32 / total))
            .max(THUMB_MIN_HEIGHT)
            .min(track);
        let available = f32::from(track - height);
        if available <= 0.0 {
            return true;
        }
        let top = f32::from(event.position.y - bounds.top() - grab).clamp(0.0, available);
        let lines_above = (top / available * history as f32).round() as usize;
        let target = history.saturating_sub(lines_above);
        let current = self.session.display_offset();
        if target != current {
            self.session.scroll_lines(target as i32 - current as i32);
            cx.notify();
        }
        true
    }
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
            // The wheel walks the list a row at a time, as in a macOS menu, never the grid.
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                this.scroll_completion(event, cx);
            }))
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

/// How long the composer keeps showing the caret it asked for over the harness's echoes of
/// earlier asks.
const ECHO_HOLD: std::time::Duration = std::time::Duration::from_millis(500);

/// How long the composer's caret stays on, and off, as it blinks (macOS's rate).
const CARET_BLINK: std::time::Duration = std::time::Duration::from_millis(530);

/// How long the pointer rests on a composer control before its tooltip shows.
const HARNESS_TIP_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HarnessTipPhase {
    /// The pointer is on the control; the delay is running.
    Waiting,
    Shown,
    /// The control was pressed; no tooltip until the pointer leaves.
    Pressed,
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = cell_metrics(&self.font, window);
        let focused = self.focus_handle.is_focused(window);
        let view = cx.entity();
        let weak_view = cx.weak_entity();

        let highlight = self.theme.drop_highlight;
        self.update_caret_blink(focused, cx);
        let context_menu = self.context_menu.as_ref().map(|menu| {
            let pane = self
                .view_bounds
                .get()
                .or(self.bounds)
                .map_or_else(|| window.viewport_size(), |b| b.size);
            crate::context_menu::render_context_menu(menu, pane, cx.weak_entity(), cx)
        });
        let link_preview = self.link_preview.as_ref().map(|preview| {
            let pane = self
                .view_bounds
                .get()
                .or(self.bounds)
                .map_or_else(|| window.viewport_size(), |b| b.size);
            crate::link_preview::render_link_preview(preview, pane, self.font.family.clone(), cx)
        });
        let pointer_link = self.hovered_link.is_some();
        let scrollbar_dragging = self.scrollbar_drag.is_some();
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
        let pill_hover = Hsla::from(pill_bg).blend(Hsla::from(pill_fg).alpha(0.10));
        let pill_pressed = Hsla::from(pill_bg).blend(Hsla::from(pill_fg).alpha(0.18));
        // Under the harness, Shift-End moves the composer's caret instead.
        let jump_keys = self.harness_status.is_none().then_some("⇧End");
        let pill_border_hover = Rgba {
            a: 0.6,
            ..self.theme.foreground
        };
        let effort_level = self.harness_effort_level();
        let composer_dock = self.harness_status.as_ref().map(|status| {
            crate::harness_ui::render_composer_dock(
                status,
                &self.harness_composer,
                self.harness_picker.as_ref(),
                crate::harness_ui::DockView {
                    card_count: self.harness_cards.len(),
                    drawer_open: self.open_harness_card.is_some(),
                    effort_level,
                    effort_menu_open: self.harness_effort_menu,
                    background: self.theme.background.into(),
                    window_active: window.is_window_active(),
                    tip_shown: self
                        .harness_tip
                        .filter(|(_, phase)| *phase == HarnessTipPhase::Shown)
                        .map(|(id, _)| id),
                    tip_layout: self.harness_tip_layout.clone(),
                    input_geometry: self.harness_input_geometry.clone(),
                    input_scroll: self.harness_input_scroll.clone(),
                    caret_on: self.harness_caret_on || !focused,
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
        if let Some(target) = self.pending_widget_editor.take() {
            self.open_widget_editor(target, window, cx);
        }
        // A drag that ended anywhere but a drop target leaves no row lifted.
        if self.widget_dragging.is_some() && !cx.has_active_drag() {
            self.widget_dragging = None;
        }
        let widget_stack = self
            .harness_widgets
            .as_ref()
            .filter(|_| !crate::widgets_visibility::widgets_hidden(cx))
            .map(|widgets| {
                let (width, height) = self.bounds.map_or_else(
                    || {
                        let size = window.viewport_size();
                        (f32::from(size.width), f32::from(size.height))
                    },
                    |b| (f32::from(b.size.width), f32::from(b.size.height)),
                );
                crate::widgets_ui::render_widget_stack(
                    widgets,
                    crate::widgets_ui::StackView {
                        folded: &self.folded_widgets,
                        bars: &self.widget_bars,
                        editor: self.widget_editor.as_ref().map(|e| (&e.target, &e.input)),
                        dragging: self
                            .widget_dragging
                            .as_ref()
                            .map(|(id, item)| (id.as_str(), *item)),
                        width,
                        height,
                    },
                    cx,
                )
            });
        div()
            .track_focus(&self.focus_handle)
            .key_context(KEY_CONTEXT)
            .relative()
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
                                let thumb_hitbox = frame.thumb.is_some().then(|| {
                                    window
                                        .insert_hitbox(thumb_track(bounds), HitboxBehavior::Normal)
                                });
                                (frame, hitbox, thumb_hitbox)
                            },
                            move |_bounds, (frame, hitbox, thumb_hitbox), window, cx| {
                                frame.paint(window, cx);
                                register_mouse_handlers(
                                    weak_view,
                                    hitbox,
                                    thumb_hitbox,
                                    pointer_link,
                                    scrollbar_dragging,
                                    window,
                                );
                            },
                        )
                        .size_full(),
                    )
                    .children(self.render_completion(metrics, cx))
                    .when(scrolled_up, |el| {
                        el.child(
                            div()
                                .id("terminal-jump-bottom")
                                .debug_selector(|| "terminal-jump-bottom".into())
                                .absolute()
                                // Clear of the scrollbar, which widens under the pointer.
                                .right(px(18.0))
                                .bottom(px(10.0))
                                .flex()
                                .items_center()
                                .h(px(24.0))
                                .px(px(10.0))
                                .rounded(px(999.0))
                                .bg(pill_bg)
                                .border_1()
                                .border_color(pill_border)
                                .text_size(px(11.0))
                                .text_color(pill_fg)
                                .shadow_sm()
                                .cursor_default()
                                .hover(move |s| s.bg(pill_hover).border_color(pill_border_hover))
                                .active(move |s| s.bg(pill_pressed))
                                .tooltip(move |_, cx| {
                                    xctx_ui::components::Tooltip::with_keys(
                                        "Scroll to bottom",
                                        jump_keys,
                                        cx,
                                    )
                                })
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
                            // A widget row or card dropped here pastes its text into the prompt.
                            .drag_over::<WidgetDrag>(move |style, _, _, _| {
                                style.bg(highlight).border_2().border_color(Rgba {
                                    a: 1.0,
                                    ..highlight
                                })
                            })
                            .on_drop(cx.listener(Self::on_widget_drop)),
                    )
                    // Over the drop area, so the cards take their own drops and clicks.
                    .children(widget_stack),
            )
            .children(composer_dock)
            .children(link_preview)
            .child({
                let view_bounds = self.view_bounds.clone();
                canvas(
                    move |bounds, _, _| view_bounds.set(Some(bounds)),
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0()
            })
            // Over everything in the view, the composer too, with a backdrop that closes it.
            .children(context_menu)
            // Files dropped anywhere on the pane (grid, composer, widget cards) paste their
            // shell-quoted paths, so the harness turns image paths into attachments wherever
            // they land. This layer is the last hitbox in the view: a drop target under the
            // composer or a card never sees the drop, as both `occlude` the pointer, but
            // nothing covers this one. Its hitbox is a normal one, so everything below still
            // gets its hovers and clicks.
            .child(
                div()
                    .id("terminal-file-drop")
                    .debug_selector(|| "terminal-file-drop".into())
                    .absolute()
                    .inset_0()
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.bg(highlight).border_2().border_color(Rgba {
                            a: 1.0,
                            ..highlight
                        })
                    })
                    .on_drop(cx.listener(Self::on_external_paths_drop)),
            )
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

/// Read-only state for the app's title bar: what the harness reports, for tab status and hover cards.
impl TerminalView {
    /// The harness's last status (model, effort, busy label, context, cost), while it runs in this terminal.
    pub fn harness_status(&self) -> Option<&xctx_term::HarnessStatus> {
        self.harness_status.as_ref()
    }

    /// The harness's thinking and tool-call cards of this session, oldest first.
    pub fn harness_cards(&self) -> &[xctx_term::HarnessCard] {
        &self.harness_cards
    }

    /// Whether the harness shows widget cards (todo, note, progress) in this terminal.
    pub fn has_harness_widgets(&self) -> bool {
        self.harness_widgets.is_some()
    }

    /// Live subagent snapshots reported by this parent harness (`OSC 7772;agents`).
    pub fn harness_agents(&self) -> &[xctx_term::HarnessAgent] {
        &self.harness_agents
    }

    /// Sends a subagent control action (`stop`, `merge`, `discard`) as a bracketed paste
    /// (`__xctx_agent__:{"action":"...","id":"UUID"}`) to this owner harness terminal.
    ///
    /// Returns `false` if `id` is not a valid canonical UUID or writing to the PTY fails.
    pub fn send_agent_action(&self, action: xctx_term::HarnessAgentAction, id: &str) -> bool {
        let Some(bytes) = xctx_term::encode_agent_action_paste(action, id) else {
            return false;
        };
        self.session.write(&bytes).is_ok()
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

    /// A program that shows a todo widget (`ship-it`: `write` done, `test` todo, `docs` doing), turns on
    /// bracketed paste, then echoes what it is sent. `cat -t` (through the tty's echo) shows ESC as `^[`.
    fn widgets_then_echo(
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<Host>, &mut gpui::VisualTestContext) {
        use base64::Engine as _;
        let json = r#"{"dir":"/tmp/w","widgets":[{"id":"ship-it","kind":"todo","title":"Ship it","items":[{"text":"write","status":"done"},{"text":"test","status":"todo"},{"text":"docs","status":"doing"}]}]}"#;
        let encoded = base64::engine::general_purpose::STANDARD.encode(json);
        let config = TerminalConfig::new("/bin/sh").args([
            "-c",
            &format!("printf '\\033[?2004h\\033]7772;widgets\\037{encoded}\\007'; exec cat -t"),
        ]);
        cx.update(|cx| xctx_ui::MotionSettings::set_reduced(cx, true));
        let (host, cx) = open_view(cx, config);
        wait_until(cx, "the widgets to arrive", |cx| {
            host.read_with(cx, |host, cx| host.0.read(cx).harness_widgets.is_some())
        });
        cx.run_until_parked();
        (host, cx)
    }

    fn screen(host: &Entity<Host>, cx: &mut gpui::VisualTestContext) -> String {
        host.read_with(cx, |host, cx| host.0.read(cx).session().snapshot().text())
    }

    /// Waits until the program has been sent `__xctx_widget__:<json>` as a bracketed paste.
    fn wait_for_widget_paste(host: &Entity<Host>, cx: &mut gpui::VisualTestContext, json: &str) {
        let expected = format!("^[[200~__xctx_widget__:{json}^[[201~");
        wait_until(cx, &format!("the paste {expected}"), |cx| {
            screen(host, cx).contains(&expected)
        });
    }

    fn items(
        host: &Entity<Host>,
        cx: &mut gpui::VisualTestContext,
    ) -> Vec<(String, xctx_term::HarnessWidgetItemStatus)> {
        host.read_with(cx, |host, cx| {
            host.0
                .read(cx)
                .harness_widgets
                .as_ref()
                .map(|w| {
                    w.widgets[0]
                        .items
                        .iter()
                        .map(|i| (i.text.clone(), i.status))
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    fn texts(host: &Entity<Host>, cx: &mut gpui::VisualTestContext) -> Vec<String> {
        items(host, cx).into_iter().map(|(text, _)| text).collect()
    }

    fn bounds(cx: &mut gpui::VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    /// The harness's widgets OSC shows native cards; a click on a checkbox sends a `set` to the program and flips
    /// the row at once. The pop-out button asks the workspace for a widgets pane.
    #[gpui::test]
    fn a_click_on_a_widget_checkbox_sends_set(cx: &mut gpui::TestAppContext) {
        use xctx_term::HarnessWidgetItemStatus::*;
        let (host, cx) = widgets_then_echo(cx);
        assert_eq!(items(&host, cx)[1].1, Todo);

        let check = bounds(cx, "harness-widget-check-ship-it-1");
        cx.simulate_click(check.center(), gpui::Modifiers::default());
        assert_eq!(items(&host, cx)[1].1, Doing, "the row flips at once");
        wait_for_widget_paste(
            &host,
            cx,
            r#"{"action":"set","id":"ship-it","item":2,"status":"doing"}"#,
        );

        cx.simulate_mouse_move(check.center(), None, gpui::Modifiers::default());
        let pop = bounds(cx, "harness-widget-pop");
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let view = host.read_with(cx, |host, _| host.0.clone());
        cx.update({
            let events = events.clone();
            move |_, cx| {
                cx.subscribe(&view, move |_, event: &TerminalViewEvent, _| {
                    events.borrow_mut().push(event.clone());
                })
                .detach();
            }
        });
        cx.simulate_click(pop.center(), gpui::Modifiers::default());
        assert_eq!(
            *events.borrow(),
            [TerminalViewEvent::OpenWidgets {
                dir: "/tmp/w".into()
            }]
        );
    }

    /// "+ Add item" opens an input that takes the keys (the program sees none of them); Enter sends an `add` and
    /// keeps the input open for the next item, and Escape closes it and gives the keys back to the terminal.
    #[gpui::test]
    fn the_add_row_sends_add_and_keeps_typing_out_of_the_terminal(cx: &mut gpui::TestAppContext) {
        let (host, cx) = widgets_then_echo(cx);
        let add = bounds(cx, "harness-widget-add-ship-it");
        cx.simulate_click(add.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        let editing = |host: &Entity<Host>, cx: &mut gpui::VisualTestContext| {
            host.read_with(cx, |host, cx| {
                host.0
                    .read(cx)
                    .widget_editor
                    .as_ref()
                    .map(|e| e.target.clone())
            })
        };
        assert_eq!(
            editing(&host, cx),
            Some(EditTarget::Add {
                id: "ship-it".into()
            })
        );

        cx.simulate_input("ship v2");
        std::thread::sleep(std::time::Duration::from_millis(150));
        cx.run_until_parked();
        assert!(
            !screen(&host, cx).contains("ship v2"),
            "typing in the card went to the program"
        );
        cx.simulate_keystrokes("enter");
        assert_eq!(
            texts(&host, cx),
            ["write", "test", "docs", "ship v2"],
            "the item shows at once"
        );
        wait_for_widget_paste(
            &host,
            cx,
            r#"{"action":"add","id":"ship-it","items":["ship v2"]}"#,
        );
        assert!(editing(&host, cx).is_some(), "the input stays open");

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(editing(&host, cx), None);
        let focused =
            cx.update(|window, cx| host.read(cx).0.read(cx).focus_handle.is_focused(window));
        assert!(focused, "the terminal has the keys again");
        cx.simulate_input("z");
        wait_until(cx, "typing to reach the program again", |cx| {
            screen(&host, cx).ends_with("z") || screen(&host, cx).contains("^[[201~z")
        });
    }

    /// A row's ✕ sends a `delete` and the row goes at once; a double-click on an item's text edits it in place and
    /// Enter sends an `edit`.
    #[gpui::test]
    fn delete_and_double_click_edit_send_their_messages(cx: &mut gpui::TestAppContext) {
        let (host, cx) = widgets_then_echo(cx);
        let row = bounds(cx, "harness-widget-row-ship-it-0");
        cx.simulate_mouse_move(row.center(), None, gpui::Modifiers::default());
        let delete = bounds(cx, "harness-widget-delete-ship-it-0");
        cx.simulate_click(delete.center(), gpui::Modifiers::default());
        assert_eq!(texts(&host, cx), ["test", "docs"]);
        wait_for_widget_paste(&host, cx, r#"{"action":"delete","id":"ship-it","item":1}"#);

        cx.run_until_parked();
        let text = bounds(cx, "harness-widget-text-ship-it-1");
        let at = text.center();
        let modifiers = gpui::Modifiers::default();
        cx.simulate_click(at, modifiers);
        cx.simulate_event(gpui::MouseDownEvent {
            position: at,
            modifiers,
            button: gpui::MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position: at,
            modifiers,
            button: gpui::MouseButton::Left,
            click_count: 2,
        });
        cx.run_until_parked();
        // The input opens with the text selected, so typing replaces it.
        cx.simulate_input("write docs");
        cx.simulate_keystrokes("enter");
        assert_eq!(texts(&host, cx), ["test", "write docs"]);
        wait_for_widget_paste(
            &host,
            cx,
            r#"{"action":"edit","id":"ship-it","item":2,"text":"write docs"}"#,
        );
        assert!(host.read_with(cx, |host, cx| host.0.read(cx).widget_editor.is_none()));
    }

    /// "Clear done" sends one `update` with the items left (statuses kept), and "New list" sends a `create` with a
    /// free title.
    #[gpui::test]
    fn clear_done_and_new_list_send_their_messages(cx: &mut gpui::TestAppContext) {
        let (host, cx) = widgets_then_echo(cx);
        let head = bounds(cx, "harness-widget-head-ship-it");
        cx.simulate_mouse_move(head.center(), None, gpui::Modifiers::default());
        let clear = bounds(cx, "harness-widget-clear-ship-it");
        cx.simulate_click(clear.center(), gpui::Modifiers::default());
        assert_eq!(texts(&host, cx), ["test", "docs"]);
        wait_for_widget_paste(
            &host,
            cx,
            r#"{"action":"update","id":"ship-it","items":["[ ] test","[~] docs"]}"#,
        );

        cx.run_until_parked();
        let new = bounds(cx, "harness-widget-new");
        cx.simulate_click(new.center(), gpui::Modifiers::default());
        wait_for_widget_paste(
            &host,
            cx,
            r#"{"action":"create","kind":"todo","title":"New list"}"#,
        );
    }

    /// Press at `from`, move past GPUI's drag threshold, then over `to` and release there.
    fn drag(cx: &mut gpui::VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
        let modifiers = gpui::Modifiers::default();
        cx.simulate_mouse_move(from, None, modifiers);
        cx.simulate_mouse_down(from, gpui::MouseButton::Left, modifiers);
        cx.simulate_mouse_move(
            from + point(px(12.0), px(6.0)),
            gpui::MouseButton::Left,
            modifiers,
        );
        cx.simulate_mouse_move(to, gpui::MouseButton::Left, modifiers);
        cx.simulate_mouse_up(to, gpui::MouseButton::Left, modifiers);
        cx.run_until_parked();
    }

    /// A row dragged onto another row of its list sends a `move` to that row's place and reorders at once.
    #[gpui::test]
    fn dragging_a_row_onto_another_sends_move(cx: &mut gpui::TestAppContext) {
        let (host, cx) = widgets_then_echo(cx);
        let first = bounds(cx, "harness-widget-row-ship-it-0");
        let last = bounds(cx, "harness-widget-row-ship-it-2");
        drag(cx, first.center(), last.center());
        assert_eq!(texts(&host, cx), ["test", "docs", "write"]);
        wait_for_widget_paste(
            &host,
            cx,
            r#"{"action":"move","id":"ship-it","item":1,"to":3}"#,
        );
        assert!(host.read_with(cx, |host, cx| host.0.read(cx).widget_dragging.is_none()));
    }

    /// A row dropped on the terminal pastes its text into the program as a normal bracketed paste; a card
    /// dragged by its header pastes the list as a markdown checklist.
    #[gpui::test]
    fn dropping_a_row_or_card_on_the_terminal_pastes_its_text(cx: &mut gpui::TestAppContext) {
        let (host, cx) = widgets_then_echo(cx);
        let row = bounds(cx, "harness-widget-row-ship-it-1");
        let terminal = point(px(40.0), px(200.0));
        drag(cx, row.center(), terminal);
        wait_until(cx, "the row's text to be pasted", |cx| {
            screen(&host, cx).contains("^[[200~test^[[201~")
        });
        assert!(
            !screen(&host, cx).contains("__xctx_widget__"),
            "a drop on the terminal is not an edit"
        );
        assert_eq!(texts(&host, cx), ["write", "test", "docs"]);

        let head = bounds(cx, "harness-widget-head-ship-it");
        drag(cx, point(head.left() + px(60.0), head.center().y), terminal);
        // The tty shows the pasted line breaks as `^M` lines; the start and the end are enough.
        wait_until(cx, "the card's checklist to be pasted", |cx| {
            let text = screen(&host, cx);
            text.contains("^[[200~Ship it:") && text.contains("- [~] docs^[[201~")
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

    /// The window position of the middle of cell `row`, `col` in the view's last frame.
    fn cell_center(
        host: &Entity<Host>,
        cx: &mut gpui::VisualTestContext,
        row: usize,
        col: usize,
    ) -> Point<Pixels> {
        host.read_with(cx, |host, cx| {
            let view = host.0.read(cx);
            let (bounds, metrics) = (view.bounds.unwrap(), view.metrics.unwrap());
            bounds.origin
                + point(
                    metrics.cell_width * (col as f32 + 0.5),
                    metrics.line_height * (row as f32 + 0.5),
                )
        })
    }

    /// A program that prints `output`, then echoes what it is sent through `cat -t`.
    fn print_then_echo(output: &str) -> TerminalConfig {
        TerminalConfig::new("/bin/sh").args(["-c", &format!("printf '{output}'; exec cat -t")])
    }

    /// The harness's status OSC, which makes the view treat the harness as running.
    const HARNESS_STATUS: &str =
        r"\033]7772;status\037cursor/auto\037main\03712000\037200000\03712300\037Thinking\007";

    fn subscribe_events(
        host: &Entity<Host>,
        cx: &mut gpui::VisualTestContext,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<TerminalViewEvent>>> {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let view = host.read_with(cx, |host, _| host.0.clone());
        cx.update({
            let events = events.clone();
            move |_, cx| {
                cx.subscribe(&view, move |_, event: &TerminalViewEvent, _| {
                    events.borrow_mut().push(event.clone());
                })
                .detach();
            }
        });
        events
    }

    /// A plain click on an `xctx://harness/<payload>` link pastes the decoded action into the
    /// program; hovering it shows the hand without a modifier.
    #[gpui::test]
    fn a_click_on_a_harness_action_link_pastes_the_action(cx: &mut gpui::TestAppContext) {
        let (host, cx) = open_view(
            cx,
            print_then_echo(r"\033]8;;xctx://harness/copy%%1F3\033\\Copy\033]8;;\033\\ plain\n"),
        );
        wait_until(cx, "the link", |cx| {
            screen(&host, cx).contains("Copy plain")
        });
        let at = cell_center(&host, cx, 0, 1);
        cx.simulate_mouse_move(at, None, gpui::Modifiers::default());
        let hovered = host.read_with(cx, |host, cx| {
            host.0
                .read(cx)
                .hovered_link
                .as_ref()
                .map(|l| l.target.clone())
        });
        assert_eq!(hovered.as_deref(), Some("xctx://harness/copy%1F3"));
        cx.simulate_click(at, gpui::Modifiers::default());
        wait_until(cx, "the action paste", |cx| {
            screen(&host, cx).contains("^[[200~__xctx_action__:copy^_3^[[201~")
        });
        assert!(
            !host.read_with(cx, |host, cx| host.0.read(cx).session().has_selection()),
            "a click on a link selects nothing"
        );
        // Plain text next to it is not a link.
        let plain = cell_center(&host, cx, 0, 7);
        cx.simulate_mouse_move(plain, None, gpui::Modifiers::default());
        assert!(host.read_with(cx, |host, cx| host.0.read(cx).hovered_link.is_none()));
    }

    /// A file of 40 numbered lines in a fresh folder, named `name`, and an image beside it.
    fn preview_fixture(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("xctx-view-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("make a folder");
        let file = dir.join("notes.rs");
        let text: String = (1..=40).map(|i| format!("// line {i}\n")).collect();
        std::fs::write(&file, text).expect("write the file");
        let image = dir.join("shot.svg");
        std::fs::write(
            &image,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="red"/></svg>"#,
        )
        .expect("write the image");
        (file, image)
    }

    fn previews(events: &[TerminalViewEvent]) -> Vec<PreviewTarget> {
        events
            .iter()
            .filter_map(|e| match e {
                TerminalViewEvent::OpenPreview { target } => Some(target.clone()),
                _ => None,
            })
            .collect()
    }

    /// While the harness runs, a plain click on its `file://` link opens it in the preview pane
    /// with the `#L` line (an image as an image); in a plain shell it takes ⌘ and opens as before.
    #[gpui::test]
    fn a_plain_click_on_a_file_link_opens_it_under_the_harness(cx: &mut gpui::TestAppContext) {
        let (file, image) = preview_fixture("click");
        let link = format!(
            r"\033]8;;file://{}#L12\033\\x.rs\033]8;;\033\\ \033]8;;file://{}\033\\pic\033]8;;\033\\\n",
            file.display(),
            image.display()
        );
        let opened = |events: &[TerminalViewEvent]| {
            events
                .iter()
                .filter(|e| matches!(e, TerminalViewEvent::OpenLink { .. }))
                .cloned()
                .collect::<Vec<_>>()
        };
        let (host, cx) = open_view(cx, print_then_echo(&format!("{HARNESS_STATUS}{link}")));
        wait_until(cx, "the harness and the link", |cx| {
            screen(&host, cx).contains("x.rs pic")
                && host.read_with(cx, |host, cx| host.0.read(cx).harness_status.is_some())
        });
        let events = subscribe_events(&host, cx);
        let at = cell_center(&host, cx, 0, 1);
        cx.simulate_click(at, gpui::Modifiers::default());
        let at = cell_center(&host, cx, 0, 6);
        cx.simulate_click(at, gpui::Modifiers::default());
        assert_eq!(
            previews(&events.borrow()),
            [
                PreviewTarget::Text {
                    path: file.clone(),
                    line: Some(12)
                },
                PreviewTarget::Image {
                    path: image.clone()
                }
            ]
        );
        assert!(
            opened(&events.borrow()).is_empty(),
            "nothing opens outside xctx"
        );

        let (host, cx) = open_view(cx, print_then_echo(&link));
        wait_until(cx, "the link", |cx| screen(&host, cx).contains("x.rs"));
        let events = subscribe_events(&host, cx);
        let at = cell_center(&host, cx, 0, 1);
        cx.simulate_click(at, gpui::Modifiers::default());
        assert!(opened(&events.borrow()).is_empty(), "a plain shell needs ⌘");
        cx.simulate_click(at, gpui::Modifiers::command());
        match opened(&events.borrow()).as_slice() {
            [TerminalViewEvent::OpenLink { kind, .. }] => assert_eq!(
                *kind,
                TerminalLinkKind::Path {
                    path: file.to_string_lossy().into_owned(),
                    line: Some(12),
                    col: None
                }
            ),
            other => panic!("expected one OpenLink, got {other:?}"),
        }
        assert!(previews(&events.borrow()).is_empty());
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    fn shown_preview(
        host: &Entity<Host>,
        cx: &mut gpui::VisualTestContext,
    ) -> Option<crate::link_preview::PreviewContent> {
        host.read_with(cx, |host, cx| {
            host.0
                .read(cx)
                .link_preview
                .as_ref()
                .map(|p| p.content.clone())
        })
    }

    /// Lets `ms` pass on the test clock and draws a frame.
    fn wait_ms(cx: &mut gpui::VisualTestContext, ms: u64) {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(ms));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    /// Resting on a file link opens its preview after the dwell (the lines around `#L`), not
    /// before; the pointer may move into it, and moving off both closes it after the grace.
    #[gpui::test]
    fn resting_on_a_file_link_opens_its_preview(cx: &mut gpui::TestAppContext) {
        let (file, _) = preview_fixture("hover");
        let link = format!(
            r"\033]8;;file://{}#L20\033\\notes.rs\033]8;;\033\\ plain words\n",
            file.display()
        );
        let (host, cx) = open_view(cx, print_then_echo(&link));
        wait_until(cx, "the link", |cx| {
            screen(&host, cx).contains("notes.rs plain")
        });
        let none = gpui::Modifiers::default();
        let at = cell_center(&host, cx, 0, 2);
        cx.simulate_mouse_move(at, None, none);
        wait_ms(cx, 200);
        assert!(shown_preview(&host, cx).is_none(), "not before the dwell");
        // Moving along the same link does not restart the wait.
        let at = cell_center(&host, cx, 0, 4);
        cx.simulate_mouse_move(at, None, none);
        wait_ms(cx, 250);
        match shown_preview(&host, cx) {
            Some(crate::link_preview::PreviewContent::Text {
                name,
                lines,
                highlight,
                ..
            }) => {
                assert_eq!(name, "notes.rs");
                assert_eq!(highlight, Some(20));
                assert!(
                    lines
                        .iter()
                        .any(|(n, text)| *n == 20 && text == "// line 20")
                );
            }
            other => panic!("expected the file's preview, got {other:?}"),
        }
        let popover = bounds(cx, "link-preview");
        let link_cell = cell_center(&host, cx, 0, 2);
        assert!(popover.top() > link_cell.y, "below the link: {popover:?}");

        // Into the preview: it stays.
        cx.simulate_mouse_move(popover.center(), None, none);
        wait_ms(cx, 600);
        assert!(shown_preview(&host, cx).is_some(), "the pointer is in it");
        // Off both, onto plain text: it closes after the grace.
        let at = cell_center(&host, cx, 0, 12);
        cx.simulate_mouse_move(at, None, none);
        wait_ms(cx, 100);
        assert!(shown_preview(&host, cx).is_some(), "the grace period");
        wait_ms(cx, 300);
        assert!(
            shown_preview(&host, cx).is_none(),
            "closed once the pointer left"
        );
        assert!(cx.debug_bounds("link-preview").is_none());

        // A word that names nothing on disk has no preview.
        let at = cell_center(&host, cx, 0, 14);
        cx.simulate_mouse_move(at, None, none);
        wait_ms(cx, 600);
        assert!(shown_preview(&host, cx).is_none());
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    /// A harness card's tool row shows the card's body in its preview, as a diff, and the
    /// preview's Open asks for the card in the preview pane. A plain click still toggles it.
    #[gpui::test]
    fn a_card_link_previews_its_diff_and_opens_it(cx: &mut gpui::TestAppContext) {
        use base64::Engine as _;
        let body = base64::engine::general_purpose::STANDARD.encode("@@ -1 +1 @@\n-old\n+new\n");
        let card = format!(r"\033]7772;card\037c7\037tool\037edit\037src/a.rs\037ok\037{body}\007");
        let row = r"\033]8;;xctx://card/c7\033\\Edit src/a.rs\033]8;;\033\\\n";
        let (host, cx) = open_view(cx, print_then_echo(&format!("{HARNESS_STATUS}{card}{row}")));
        wait_until(cx, "the card row", |cx| {
            screen(&host, cx).contains("Edit src/a.rs")
                && host.read_with(cx, |host, cx| !host.0.read(cx).harness_cards.is_empty())
        });
        let events = subscribe_events(&host, cx);
        let at = cell_center(&host, cx, 0, 3);
        cx.simulate_mouse_move(at, None, gpui::Modifiers::default());
        wait_ms(cx, 450);
        match shown_preview(&host, cx) {
            Some(crate::link_preview::PreviewContent::Card { lines, diff, .. }) => {
                assert!(diff);
                assert_eq!(lines, ["@@ -1 +1 @@", "-old", "+new"]);
            }
            other => panic!("expected the card's preview, got {other:?}"),
        }
        let open = bounds(cx, "link-preview-open");
        cx.simulate_click(open.center(), gpui::Modifiers::default());
        match previews(&events.borrow()).as_slice() {
            [PreviewTarget::Card { id, body, diff, .. }] => {
                assert_eq!(id, "c7");
                assert!(body.contains("+new") && *diff);
            }
            other => panic!("expected the card in the preview pane, got {other:?}"),
        }
        assert!(
            shown_preview(&host, cx).is_none(),
            "Open closes the popover"
        );
    }

    /// Sends a platform file drag of `paths` over `at`, then drops it there.
    fn drop_files(cx: &mut gpui::VisualTestContext, at: Point<Pixels>, paths: &[&str]) {
        let paths = ExternalPaths(paths.iter().map(PathBuf::from).collect::<Vec<_>>().into());
        cx.simulate_event(gpui::FileDropEvent::Entered {
            position: at,
            paths,
        });
        cx.simulate_event(gpui::FileDropEvent::Pending { position: at });
        cx.run_until_parked();
        cx.simulate_event(gpui::FileDropEvent::Submit { position: at });
        cx.simulate_event(gpui::FileDropEvent::Ended);
        cx.run_until_parked();
    }

    /// Files dropped anywhere on the composer dock (its input, a button, its padding) paste the
    /// same shell-quoted paths a drop on the grid does; the drop layer covers the whole view.
    #[gpui::test]
    fn files_dropped_on_the_composer_reach_the_program(cx: &mut gpui::TestAppContext) {
        let (host, cx) = composer_then_echo(cx, "");
        let dock = bounds(cx, "harness-composer-dock");
        let layer = bounds(cx, "terminal-file-drop");
        assert!(
            layer.contains(&dock.origin) && layer.bottom() >= dock.bottom(),
            "the drop layer covers the dock: {layer:?} {dock:?}"
        );
        let card = bounds(cx, "harness-composer-card");
        drop_files(cx, card.center(), &["/tmp/my shot.png"]);
        wait_until(cx, "the input drop", |cx| {
            screen(&host, cx).contains("'/tmp/my shot.png'")
        });
        let at = bounds(cx, "harness-send-btn").center();
        drop_files(cx, at, &["/tmp/b.png"]);
        wait_until(cx, "the button drop", |cx| {
            screen(&host, cx).contains("/tmp/b.png")
        });
        let padding = point(card.left() - px(6.0), card.center().y);
        drop_files(cx, padding, &["/tmp/c.png", "/tmp/d e.txt"]);
        wait_until(cx, "the padding drop", |cx| {
            screen(&host, cx).contains("/tmp/c.png '/tmp/d e.txt'")
        });
        // The grid still takes drops too.
        drop_files(cx, point(px(40.0), px(40.0)), &["/tmp/grid.png"]);
        wait_until(cx, "the grid drop", |cx| {
            screen(&host, cx).contains("/tmp/grid.png")
        });
    }

    /// A file dropped on a widget card pastes its path like a drop on the grid.
    #[gpui::test]
    fn files_dropped_on_a_widget_card_reach_the_program(cx: &mut gpui::TestAppContext) {
        let (host, cx) = widgets_then_echo(cx);
        let head = bounds(cx, "harness-widget-head-ship-it");
        drop_files(cx, head.center(), &["/tmp/on card.png"]);
        wait_until(cx, "the card drop", |cx| {
            screen(&host, cx).contains("^[[200~'/tmp/on card.png' ^[[201~")
        });
        let row = bounds(cx, "harness-widget-row-ship-it-1");
        drop_files(cx, row.center(), &["/tmp/row.png"]);
        wait_until(cx, "the row drop", |cx| {
            screen(&host, cx).contains("^[[200~/tmp/row.png ^[[201~")
        });
        assert_eq!(texts(&host, cx), ["write", "test", "docs"], "no edit");
    }

    /// A right-click on a word selects it and opens the menu; "Ask Agent About Selection" pastes
    /// the selection into the program as a markdown quote. Escape closes the menu.
    #[gpui::test]
    fn the_context_menu_asks_the_agent_about_the_selection(cx: &mut gpui::TestAppContext) {
        let (host, cx) = open_view(
            cx,
            print_then_echo(&format!(r"\033[?2004h{HARNESS_STATUS}hello world\n")),
        );
        wait_until(cx, "the text and the harness", |cx| {
            screen(&host, cx).contains("hello world")
                && host.read_with(cx, |host, cx| host.0.read(cx).harness_status.is_some())
        });
        let right_click = |cx: &mut gpui::VisualTestContext, at| {
            let modifiers = gpui::Modifiers::default();
            cx.simulate_mouse_move(at, None, modifiers);
            cx.simulate_mouse_down(at, gpui::MouseButton::Right, modifiers);
            cx.simulate_mouse_up(at, gpui::MouseButton::Right, modifiers);
            cx.run_until_parked();
        };
        let word = cell_center(&host, cx, 0, 8);
        right_click(cx, word);
        let (selected, ask) = host.read_with(cx, |host, cx| {
            let view = host.0.read(cx);
            (
                view.session().selected_text(),
                view.context_menu
                    .as_ref()
                    .and_then(|m| m.index_of(MenuAction::AskAgent)),
            )
        });
        assert_eq!(selected.as_deref(), Some("world"), "the word is selected");
        let ask = ask.expect("the menu offers Ask Agent");
        let highlighted = |cx: &mut gpui::VisualTestContext| {
            host.read_with(cx, |host, cx| {
                let menu = host.0.read(cx).context_menu.clone()?;
                menu.action_at(menu.highlighted?)
            })
        };
        cx.simulate_keystrokes("down down");
        assert_eq!(
            highlighted(cx),
            Some(MenuAction::Paste),
            "the arrow keys move the highlight"
        );
        cx.simulate_keystrokes("up");
        assert_eq!(highlighted(cx), Some(MenuAction::Copy));
        cx.simulate_keystrokes("escape");
        assert!(host.read_with(cx, |host, cx| host.0.read(cx).context_menu.is_none()));

        let word = cell_center(&host, cx, 0, 8);
        right_click(cx, word);
        let row = bounds(
            cx,
            Box::leak(format!("terminal-context-menu-{ask}").into_boxed_str()),
        );
        cx.simulate_mouse_move(row.center(), None, gpui::Modifiers::default());
        assert_eq!(
            host.read_with(cx, |host, cx| host
                .0
                .read(cx)
                .context_menu
                .as_ref()
                .and_then(|m| m.highlighted)),
            Some(ask),
            "the highlight follows the mouse"
        );
        cx.simulate_click(row.center(), gpui::Modifiers::default());
        assert!(host.read_with(cx, |host, cx| host.0.read(cx).context_menu.is_none()));
        wait_until(cx, "the quoted paste", |cx| {
            screen(&host, cx).contains("^[[200~> world")
        });
    }

    /// A click that never moves more than a jitter leaves no selection; a drag selects; Option-drag
    /// selects a rectangle.
    #[gpui::test]
    fn clicks_leave_no_selection_and_option_drag_selects_a_block(cx: &mut gpui::TestAppContext) {
        let (host, cx) = open_view(cx, print_then_echo(r"abcdef\nghijkl\n"));
        wait_until(cx, "the text", |cx| screen(&host, cx).contains("ghijkl"));
        let selected = |cx: &mut gpui::VisualTestContext| {
            host.read_with(cx, |host, cx| host.0.read(cx).session().selected_text())
        };
        let press_move_release = |cx: &mut gpui::VisualTestContext, from, to, modifiers| {
            cx.simulate_mouse_move(from, None, modifiers);
            cx.simulate_mouse_down(from, gpui::MouseButton::Left, modifiers);
            cx.simulate_mouse_move(to, gpui::MouseButton::Left, modifiers);
            cx.simulate_mouse_up(to, gpui::MouseButton::Left, modifiers);
            cx.run_until_parked();
        };
        let a = cell_center(&host, cx, 0, 1);
        // Across the middle of the cell, but under the drag threshold.
        press_move_release(
            cx,
            a - point(px(1.5), px(0.0)),
            a + point(px(1.0), px(0.0)),
            gpui::Modifiers::default(),
        );
        assert_eq!(selected(cx), None);

        let (b, j) = (cell_center(&host, cx, 0, 1), cell_center(&host, cx, 1, 3));
        press_move_release(
            cx,
            b - point(px(3.0), px(0.0)),
            j,
            gpui::Modifiers::default(),
        );
        assert_eq!(selected(cx).as_deref(), Some("bcdef\nghij"));

        let option = gpui::Modifiers {
            alt: true,
            ..Default::default()
        };
        press_move_release(
            cx,
            b - point(px(3.0), px(0.0)),
            j + point(px(3.0), px(0.0)),
            option,
        );
        assert_eq!(selected(cx).as_deref(), Some("bcd\nhij"));
    }

    /// The grid cursor follows `DECTCEM`, and is never drawn while the harness's composer has the caret.
    #[test]
    fn the_grid_cursor_hides_for_dectcem_and_the_harness() {
        let mut emulator = xctx_term::Emulator::new(&TerminalConfig::new("/bin/sh").size(20, 4));
        emulator.advance(b"hi");
        let snapshot = emulator.snapshot();
        assert!(cursor_is_drawn(&snapshot, false));
        assert!(!cursor_is_drawn(&snapshot, true));
        emulator.advance(b"\x1b[?25l");
        assert!(!cursor_is_drawn(&emulator.snapshot(), false));
    }

    /// A harness session (status with effort `medium`, `busy` as given, two tool cards) that then
    /// echoes what it is sent; `cat -t` shows ESC as `^[` and Ctrl-O as `^O`.
    fn composer_then_echo<'a>(
        cx: &'a mut gpui::TestAppContext,
        busy: &str,
    ) -> (Entity<Host>, &'a mut gpui::VisualTestContext) {
        let status = format!(
            "\\033]7772;status\\037cursor/claude-opus-5\\037main\\03724000\\037200000\\0370\\037{busy}\\037medium\\007"
        );
        let card = "\\033]7772;card\\037c1\\037tool\\037bash\\037cargo test\\037done\\037\\007";
        let config = TerminalConfig::new("/bin/sh")
            .args(["-c", &format!("printf '{status}{card}'; exec cat -t")]);
        cx.update(|cx| xctx_ui::MotionSettings::set_reduced(cx, true));
        let (host, cx) = open_view(cx, config);
        wait_until(cx, "the composer to arrive", |cx| {
            host.read_with(cx, |host, cx| {
                let view = host.0.read(cx);
                view.harness_status.is_some() && !view.harness_cards.is_empty()
            })
        });
        cx.run_until_parked();
        (host, cx)
    }

    fn effort_menu_open(host: &Entity<Host>, cx: &mut gpui::VisualTestContext) -> bool {
        host.read_with(cx, |host, cx| host.0.read(cx).harness_effort_menu)
    }

    /// The effort button opens xctx's own menu (nothing reaches the program); a row sends
    /// `/think <level>` and closes it, and the button shows the new level at once.
    #[gpui::test]
    fn the_effort_menu_sends_think_for_the_clicked_level(cx: &mut gpui::TestAppContext) {
        let (host, cx) = composer_then_echo(cx, "");
        let chip = bounds(cx, "harness-thinking-chip");
        cx.simulate_click(chip.center(), gpui::Modifiers::default());
        assert!(effort_menu_open(&host, cx));
        let high = bounds(cx, "harness-effort-row-4");
        cx.simulate_click(high.center(), gpui::Modifiers::default());
        assert!(!effort_menu_open(&host, cx), "a pick closes the menu");
        let shown = host.read_with(cx, |host, cx| host.0.read(cx).harness_effort_level());
        assert_eq!(shown, Some(4));
        wait_until(cx, "/think high to reach the program", |cx| {
            screen(&host, cx).contains("/think high")
        });

        // Clicking the button again toggles; Escape closes without sending anything.
        cx.simulate_click(chip.center(), gpui::Modifiers::default());
        assert!(effort_menu_open(&host, cx));
        cx.simulate_keystrokes("escape");
        assert!(!effort_menu_open(&host, cx));
        cx.simulate_click(chip.center(), gpui::Modifiers::default());
        assert!(effort_menu_open(&host, cx));
        cx.simulate_click(chip.center(), gpui::Modifiers::default());
        assert!(
            !effort_menu_open(&host, cx),
            "a second click on the button closes it"
        );
        cx.run_until_parked();
        assert!(!screen(&host, cx).contains("^["), "Escape stayed in xctx");
    }

    /// The wheel over the effort button steps the level: one notch up from medium is high, and
    /// steps build on the level just asked for.
    #[gpui::test]
    fn the_wheel_over_the_effort_button_steps_the_level(cx: &mut gpui::TestAppContext) {
        let (host, cx) = composer_then_echo(cx, "");
        let chip = bounds(cx, "harness-thinking-chip");
        let wheel = |cx: &mut gpui::VisualTestContext, lines: f32| {
            cx.simulate_event(gpui::ScrollEvent {
                position: chip.center(),
                delta: gpui::ScrollDelta::Lines(point(0.0, lines)),
                ..Default::default()
            });
            cx.run_until_parked();
        };
        wheel(cx, 1.0);
        wait_until(cx, "/think high", |cx| {
            screen(&host, cx).contains("/think high")
        });
        wheel(cx, 1.0);
        wait_until(cx, "/think xhigh", |cx| {
            screen(&host, cx).contains("/think xhigh")
        });
        wheel(cx, -3.0);
        wait_until(cx, "/think low", |cx| {
            screen(&host, cx).contains("/think low")
        });
    }

    /// Mid-turn with nothing typed the send button is Stop and sends Escape; the steps button
    /// toggles the drawer with Ctrl-O.
    #[gpui::test]
    fn stop_sends_escape_and_steps_sends_ctrl_o(cx: &mut gpui::TestAppContext) {
        let (host, cx) = composer_then_echo(cx, "Running bash");
        let stop = bounds(cx, "harness-send-btn");
        cx.simulate_click(stop.center(), gpui::Modifiers::default());
        wait_until(cx, "Escape", |cx| screen(&host, cx).contains("^["));
        let steps = bounds(cx, "harness-dock-steps");
        cx.simulate_click(steps.center(), gpui::Modifiers::default());
        wait_until(cx, "Ctrl-O", |cx| screen(&host, cx).contains("^O"));
    }

    /// A composer control's tooltip waits for the hover delay, then opens centred above the
    /// control with a 6px gap (the bar is at the bottom edge, where GPUI's own tooltips would
    /// cover it), and stays inside the pane at the right edge. A press hides it.
    #[gpui::test]
    fn composer_tooltips_open_above_their_control(cx: &mut gpui::TestAppContext) {
        let (_host, cx) = composer_then_echo(cx, "");
        let steps = bounds(cx, "harness-dock-steps");
        cx.simulate_mouse_move(steps.center(), None, gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("harness-tip").is_none(),
            "not before the delay"
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let tip = bounds(cx, "harness-tip");
        assert!(
            (f32::from(steps.top() - tip.bottom()) - 6.0).abs() < 0.5,
            "6px above: tip {tip:?}, control {steps:?}"
        );
        assert!(
            (f32::from(tip.center().x - steps.center().x)).abs() < 1.0,
            "centred"
        );

        let send = bounds(cx, "harness-send-btn");
        cx.simulate_mouse_move(send.center(), None, gpui::Modifiers::default());
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let tip = bounds(cx, "harness-tip");
        let pane = cx.update(|window, _| window.viewport_size().width);
        assert!(
            tip.right() <= pane - px(8.0) + px(0.5),
            "inside the pane: {tip:?}"
        );
        assert!(tip.bottom() <= send.top() - px(5.5));

        cx.simulate_mouse_down(
            send.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        assert!(cx.debug_bounds("harness-tip").is_none(), "a press hides it");
    }

    /// The harness's status and a composer holding "hello brave world" (caret at the end),
    /// with bracketed paste on, then `cat -t` echoing what xctx sends.
    fn text_composer_then_echo(
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<Host>, &mut gpui::VisualTestContext) {
        let composer =
            r"\033]7772;composer\037aGVsbG8gYnJhdmUgd29ybGQ=\03717\0370\037\037\037\037\007";
        cx.update(|cx| xctx_ui::MotionSettings::set_reduced(cx, true));
        // Non-canonical, so the line discipline never holds back a long run without newlines.
        let output = format!("\\033[?2004h{HARNESS_STATUS}{composer}");
        let (host, cx) = open_view(
            cx,
            TerminalConfig::new("/bin/sh").args([
                "-c",
                &format!("printf '{output}'; stty -icanon; exec cat -t"),
            ]),
        );
        wait_until(cx, "the composer", |cx| {
            host.read_with(cx, |host, cx| {
                host.0.read(cx).harness_composer.text == "hello brave world"
            })
        });
        cx.run_until_parked();
        (host, cx)
    }

    /// The window position of the caret before character `index` of the composer input,
    /// halfway down its line.
    fn composer_point(
        host: &Entity<Host>,
        cx: &mut gpui::VisualTestContext,
        index: usize,
    ) -> Point<Pixels> {
        host.read_with(cx, |host, cx| {
            let view = host.0.read(cx);
            let geometry = view.harness_input_geometry.borrow();
            let geometry = geometry.as_ref().expect("the input is laid out");
            let origin = geometry.caret_origin(index).expect("a caret position");
            point(origin.x, origin.y + geometry.line_height() / 2.0)
        })
    }

    fn composer_caret(
        host: &Entity<Host>,
        cx: &mut gpui::VisualTestContext,
    ) -> (usize, Option<usize>) {
        host.read_with(cx, |host, cx| {
            let c = &host.0.read(cx).harness_composer;
            (c.cursor, c.anchor)
        })
    }

    fn wait_for_input(host: &Entity<Host>, cx: &mut gpui::VisualTestContext, json: &str) {
        let expected = format!("^[[200~__xctx_input__:{json}^[[201~");
        // The echo runs on without line breaks, so it wraps across rows.
        wait_until(cx, &format!("the paste {expected}"), |cx| {
            screen(host, cx).replace('\n', "").contains(&expected)
        });
    }

    fn press(
        cx: &mut gpui::VisualTestContext,
        at: Point<Pixels>,
        click_count: usize,
        modifiers: gpui::Modifiers,
    ) {
        cx.simulate_mouse_move(at, None, modifiers);
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: at,
            modifiers,
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position: at,
            modifiers,
            click_count,
        });
        cx.run_until_parked();
    }

    /// The scrollback thumb drags like a macOS scrollbar: grabbing it and moving up scrolls
    /// back through history in proportion, to the very top; it widens while hovered; a click
    /// on the track below it pages down.
    #[gpui::test]
    fn the_scrollback_thumb_drags_and_the_track_pages(cx: &mut gpui::TestAppContext) {
        let (host, cx) = open_view(
            cx,
            TerminalConfig::new("/bin/sh").args(["-c", "seq 1 600; exec cat"]),
        );
        wait_until(cx, "the scrollback", |cx| {
            host.read_with(cx, |host, cx| {
                host.0.read(cx).session().history_size() > 400
            })
        });
        let session_offset = |host: &Entity<Host>, cx: &mut gpui::VisualTestContext| {
            host.read_with(cx, |host, cx| host.0.read(cx).session().display_offset())
        };
        host.update(cx, |host, cx| {
            host.0.update(cx, |view, cx| {
                view.session().scroll_lines(40);
                cx.notify();
            })
        });
        cx.run_until_parked();
        let (thumb, history) = host.read_with(cx, |host, cx| {
            let view = host.0.read(cx);
            let (bounds, top, height) = view.scrollbar_thumb().expect("the thumb shows");
            let thumb = Bounds::new(
                point(
                    bounds.right() - THUMB_WIDTH - THUMB_INSET,
                    bounds.top() + top,
                ),
                size(THUMB_WIDTH, height),
            );
            (thumb, view.session().history_size())
        });
        let none = gpui::Modifiers::default();
        let grab = thumb.center();
        cx.simulate_mouse_move(grab, None, none);
        cx.run_until_parked();
        assert!(
            host.read_with(cx, |host, cx| host.0.read(cx).scrollbar_hovered),
            "hovering the scrollbar widens it"
        );
        cx.simulate_mouse_down(grab, gpui::MouseButton::Left, none);
        let up = grab - point(px(0.0), px(40.0));
        cx.simulate_mouse_move(up, gpui::MouseButton::Left, none);
        cx.run_until_parked();
        let dragged = session_offset(&host, cx);
        assert!(
            dragged > 40,
            "dragging the thumb up scrolls back: {dragged}"
        );
        assert!(
            host.read_with(cx, |host, cx| host
                .0
                .read(cx)
                .session()
                .snapshot()
                .selection
                .is_none()),
            "a thumb drag selects nothing"
        );
        // Far past the top: the very start of history.
        cx.simulate_mouse_move(point(grab.x, px(-200.0)), gpui::MouseButton::Left, none);
        cx.simulate_mouse_up(point(grab.x, px(-200.0)), gpui::MouseButton::Left, none);
        cx.run_until_parked();
        assert_eq!(session_offset(&host, cx), history);

        // The thumb is at the top now; a click on the track near the bottom pages down.
        let below = point(grab.x, thumb.bottom().max(grab.y) + px(60.0));
        press(cx, below, 1, none);
        let paged = session_offset(&host, cx);
        assert!(paged < history, "a track click pages down: {paged}");
    }

    /// Hovering an attached image's chip shows its remove button; clicking it asks the harness
    /// to drop that image (`{"remove_image":N}`, 0-based) and hides the chip at once.
    #[gpui::test]
    fn an_image_chips_remove_button_asks_the_harness_to_drop_it(cx: &mut gpui::TestAppContext) {
        let composer = r"\033]7772;composer\037\0370\0370\037\037\037[Image #1: a.png]|[Image #2: b.png]\037\037\007";
        cx.update(|cx| xctx_ui::MotionSettings::set_reduced(cx, true));
        let output = format!("\\033[?2004h{HARNESS_STATUS}{composer}");
        let (host, cx) = open_view(
            cx,
            TerminalConfig::new("/bin/sh").args([
                "-c",
                &format!("printf '{output}'; stty -icanon; exec cat -t"),
            ]),
        );
        wait_until(cx, "the image chips", |cx| {
            host.read_with(cx, |host, cx| {
                host.0.read(cx).harness_composer.images.len() == 2
            })
        });
        cx.run_until_parked();
        let remove = bounds(cx, "harness-image-remove-0");
        assert!(
            remove.size.width >= px(24.0) && remove.size.height >= px(24.0),
            "a 24pt target: {remove:?}"
        );
        cx.simulate_mouse_move(remove.center(), None, gpui::Modifiers::default());
        cx.run_until_parked();
        press(cx, remove.center(), 1, gpui::Modifiers::default());
        wait_for_input(&host, cx, r#"{"remove_image":0}"#);
        let images = host.read_with(cx, |host, cx| {
            host.0.read(cx).harness_composer.images.clone()
        });
        assert_eq!(images, ["[Image #2: b.png]"]);
    }

    /// Clicks, drags, double-clicks and Shift-clicks in the composer move the harness's caret
    /// and selection with `__xctx_input__` messages, shown at once; ⌘C copies the selection,
    /// ⌘X copies it and asks the harness to cut it, and nothing reaches the grid.
    #[gpui::test]
    fn the_mouse_edits_the_composer_like_a_text_field(cx: &mut gpui::TestAppContext) {
        let (host, cx) = text_composer_then_echo(cx);
        let none = gpui::Modifiers::default();

        // A click between "hello " and "brave" puts the caret there.
        let at = composer_point(&host, cx, 6);
        press(cx, at, 1, none);
        wait_for_input(&host, cx, r#"{"cursor":6,"anchor":null}"#);
        assert_eq!(
            composer_caret(&host, cx),
            (6, None),
            "shown before the harness answers"
        );

        // Just right of a glyph's midpoint goes after it; just left, before it.
        let h = composer_point(&host, cx, 0);
        let e = composer_point(&host, cx, 1);
        let mid = (h.x + e.x) / 2.0;
        press(cx, point(mid + px(1.0), h.y), 1, none);
        wait_for_input(&host, cx, r#"{"cursor":1,"anchor":null}"#);
        press(cx, point(mid - px(1.0), h.y), 1, none);
        wait_for_input(&host, cx, r#"{"cursor":0,"anchor":null}"#);

        // Far right of the text is its end; above and below are its start and end.
        let input = bounds(cx, "harness-input-scroll");
        press(cx, point(input.right() - px(4.0), h.y), 1, none);
        wait_for_input(&host, cx, r#"{"cursor":17,"anchor":null}"#);
        press(cx, point(input.left() + px(2.0), h.y), 1, none);
        assert_eq!(
            composer_caret(&host, cx),
            (0, None),
            "the padding left is the start"
        );

        // A drag from "brave" to "world" selects across.
        let from = composer_point(&host, cx, 6);
        let to = composer_point(&host, cx, 14);
        cx.simulate_mouse_move(from, None, none);
        cx.simulate_mouse_down(from, gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(to, gpui::MouseButton::Left, none);
        cx.run_until_parked();
        wait_for_input(&host, cx, r#"{"cursor":14,"anchor":6}"#);
        // Dragging out of the field keeps tracking: below it is the end of the text.
        let below = point(to.x, input.bottom() + px(80.0));
        cx.simulate_mouse_move(below, gpui::MouseButton::Left, none);
        cx.simulate_mouse_up(below, gpui::MouseButton::Left, none);
        cx.run_until_parked();
        wait_for_input(&host, cx, r#"{"cursor":17,"anchor":6}"#);
        assert!(
            !host.read_with(cx, |host, cx| host.0.read(cx).session().has_selection()),
            "the grid selects nothing"
        );

        // Shift-click extends from the anchor, flipping to the other side of it.
        let at = composer_point(&host, cx, 2);
        press(cx, at, 1, gpui::Modifiers::shift());
        wait_for_input(&host, cx, r#"{"cursor":2,"anchor":6}"#);

        // A double-click selects the word, which ⌘C copies.
        let at = composer_point(&host, cx, 8);
        press(cx, at, 2, none);
        wait_for_input(&host, cx, r#"{"cursor":11,"anchor":6}"#);
        assert_eq!(composer_caret(&host, cx), (11, Some(6)));
        cx.simulate_keystrokes("cmd-c");
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("brave")
        );

        // A triple-click selects the line.
        let at = composer_point(&host, cx, 3);
        press(cx, at, 3, none);
        wait_for_input(&host, cx, r#"{"cursor":17,"anchor":0}"#);

        // ⌘X copies the selection and asks the harness to delete it.
        let at = composer_point(&host, cx, 8);
        press(cx, at, 2, none);
        cx.write_to_clipboard(ClipboardItem::new_string("old".into()));
        cx.simulate_keystrokes("cmd-x");
        wait_for_input(&host, cx, r#"{"cut":true}"#);
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("brave")
        );
        let text = host.read_with(cx, |host, cx| host.0.read(cx).harness_composer.text.clone());
        assert_eq!(text, "hello  world", "cut at once");
    }

    /// A right-click in the composer selects the word under it and opens Cut / Copy / Paste /
    /// Select All; Select All selects the whole text.
    #[gpui::test]
    fn the_composer_has_a_text_field_context_menu(cx: &mut gpui::TestAppContext) {
        let (host, cx) = text_composer_then_echo(cx);
        let at = composer_point(&host, cx, 8);
        let none = gpui::Modifiers::default();
        cx.simulate_mouse_move(at, None, none);
        cx.simulate_mouse_down(at, gpui::MouseButton::Right, none);
        cx.simulate_mouse_up(at, gpui::MouseButton::Right, none);
        cx.run_until_parked();
        wait_for_input(&host, cx, r#"{"cursor":11,"anchor":6}"#);
        let menu = host
            .read_with(cx, |host, cx| host.0.read(cx).context_menu.clone())
            .expect("the menu is open");
        assert!(menu.composer);
        let actions: Vec<_> = (0..menu.entries.len())
            .filter_map(|i| menu.action_at(i))
            .collect();
        use crate::context_menu::MenuAction::*;
        assert_eq!(actions, vec![Cut, Copy, Paste, SelectAll]);
        let select_all = menu.index_of(SelectAll).unwrap();
        let row = cx
            .debug_bounds(Box::leak(
                format!("terminal-context-menu-{select_all}").into_boxed_str(),
            ))
            .expect("the menu is drawn");
        cx.simulate_click(row.center(), none);
        cx.run_until_parked();
        wait_for_input(&host, cx, r#"{"cursor":17,"anchor":0}"#);
        assert!(host.read_with(cx, |host, cx| host.0.read(cx).context_menu.is_none()));
        // Copy is off without a selection, and always for secret input.
        let secret = ContextMenu::composer(Point::default(), false, true);
        assert_eq!(secret.action_at(secret.index_of(Copy).unwrap()), None);
    }

    /// Feeds the view a composer update as if the harness had sent it.
    fn set_composer(
        host: &Entity<Host>,
        cx: &mut gpui::VisualTestContext,
        text: &str,
        cursor: usize,
        anchor: Option<usize>,
    ) {
        let composer = xctx_term::HarnessComposer {
            text: text.into(),
            cursor,
            anchor,
            ..Default::default()
        };
        host.update(cx, |host, cx| {
            host.0.update(cx, |view, cx| {
                view.handle_terminal_event(
                    TerminalEvent::HarnessUi(xctx_term::HarnessUiEvent::Composer(composer)),
                    cx,
                )
            })
        });
        cx.run_until_parked();
    }

    /// Clicks land on the right character across explicit line breaks and soft wraps; past
    /// the end of a wrapped row is that row's end.
    #[gpui::test]
    fn composer_clicks_follow_line_breaks_and_wraps(cx: &mut gpui::TestAppContext) {
        let (host, cx) = text_composer_then_echo(cx);
        let none = gpui::Modifiers::default();
        let text = format!("one\n{}end", "word ".repeat(80));
        let len = text.chars().count();
        set_composer(&host, cx, &text, len, None);
        let origin = |cx: &mut gpui::VisualTestContext, i| composer_point(&host, cx, i);
        // The first soft wrap after the line break.
        let wrap = (4..len)
            .find(|&i| origin(cx, i + 1).y > origin(cx, i).y)
            .expect("the long line wraps");
        assert!(
            origin(cx, 4).y > origin(cx, 3).y,
            "the line break starts a row"
        );
        for i in [0, 2, 3, 4, 7, 9, wrap - 1, wrap + 1, wrap + 6] {
            let at = origin(cx, i);
            press(cx, at, 1, none);
            assert_eq!(
                composer_caret(&host, cx),
                (i, None),
                "a click before char {i}"
            );
        }
        // Right of the first line ("one") is its end, before the break.
        let input = bounds(cx, "harness-input-scroll");
        let row = origin(cx, 1).y;
        press(cx, point(input.right() - px(4.0), row), 1, none);
        assert_eq!(composer_caret(&host, cx), (3, None));
        // Right of a wrapped row is the wrap point.
        let row = origin(cx, wrap - 2).y;
        press(cx, point(input.right() - px(4.0), row), 1, none);
        assert_eq!(composer_caret(&host, cx), (wrap, None));
        // A double-click on the second line selects its word, not across the break.
        let at = origin(cx, 5);
        press(cx, at, 2, none);
        assert_eq!(composer_caret(&host, cx), (8, Some(4)));
        // A triple-click selects the long line only.
        let at = origin(cx, 6);
        press(cx, at, 3, none);
        assert_eq!(composer_caret(&host, cx), (len, Some(4)));
    }

    /// A late composer update during a drag does not pull the caret back; the drag ends
    /// with the harness told the selection shown. A drag after a double-click grows by words.
    #[gpui::test]
    fn a_drag_ignores_late_echoes_and_grows_by_words(cx: &mut gpui::TestAppContext) {
        let (host, cx) = text_composer_then_echo(cx);
        let none = gpui::Modifiers::default();
        let sent = |cx: &mut gpui::VisualTestContext, json: &str| {
            let expected = format!("^[[200~__xctx_input__:{json}^[[201~");
            screen(&host, cx)
                .replace('\n', "")
                .matches(&expected)
                .count()
        };
        let from = composer_point(&host, cx, 0);
        let to = composer_point(&host, cx, 5);
        cx.simulate_mouse_move(from, None, none);
        cx.simulate_mouse_down(from, gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(to, gpui::MouseButton::Left, none);
        cx.run_until_parked();
        wait_for_input(&host, cx, r#"{"cursor":5,"anchor":0}"#);
        // The harness's answer to the press arrives late.
        set_composer(&host, cx, "hello brave world", 0, None);
        assert_eq!(
            composer_caret(&host, cx),
            (5, Some(0)),
            "the drag keeps its selection"
        );
        let before = sent(cx, r#"{"cursor":5,"anchor":0}"#);
        cx.simulate_mouse_up(to, gpui::MouseButton::Left, none);
        wait_until(cx, "the resync", |cx| {
            sent(cx, r#"{"cursor":5,"anchor":0}"#) > before
        });

        // Double-click "brave", drag into "world": whole words.
        let at = composer_point(&host, cx, 8);
        cx.simulate_mouse_move(at, None, none);
        cx.simulate_event(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position: at,
            modifiers: none,
            click_count: 2,
            first_mouse: false,
        });
        let into_world = composer_point(&host, cx, 14);
        cx.simulate_mouse_move(into_world, gpui::MouseButton::Left, none);
        cx.simulate_mouse_up(into_world, gpui::MouseButton::Left, none);
        cx.run_until_parked();
        wait_for_input(&host, cx, r#"{"cursor":17,"anchor":6}"#);
    }
}
