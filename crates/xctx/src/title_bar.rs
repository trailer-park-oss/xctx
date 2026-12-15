//! The title bar row: the traffic lights' room, the live tab strip, the `+` button, the breadcrumb of the
//! focused pane's folder with its git branch, the quiet icon buttons and the search field; and the card that
//! hangs under a tab the pointer rests on. A child of the workspace module, so it reads the workspace's state
//! directly; the rules it follows are in [`crate::tab_status`].

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use gpui::{
    BoxShadow, Hsla, ScrollEvent, WeakEntity, linear_color_stop, linear_gradient, point, radians,
};
use xctx_ui::components::Keycap;
use xctx_ui::motion::{SPRING_SMOOTH, ambient_enabled, ease_out_quint};

use super::*;
use crate::tab_status::{
    Attention, Crumb, GitState, Observation, PaneActivity, ProgramKind, TabStatus, bar, bar_layout,
    breadcrumb, parse_git_status, program_kind, program_label, reveal, strip_slots, strip_span,
    tab_status, tilde_path,
};

/// How long the pointer rests on a tab before its card shows.
const CARD_DWELL: Duration = Duration::from_millis(600);
/// How long a card stays after the pointer leaves its tab, so moving to the next tab does not blink.
const CARD_LINGER: Duration = Duration::from_millis(120);
/// After a card closes, another opens at once for this long (moving along the strip).
const CARD_WARM: Duration = Duration::from_millis(400);
/// The card's width.
const CARD_WIDTH: f32 = 300.0;
/// How long a closed tab takes to fade out.
const CLOSE_FADE: Duration = Duration::from_millis(160);
/// How often the programs running in the terminals are looked at again.
const PROGRAM_POLL: Duration = Duration::from_millis(1000);
/// How long a folder's git status is trusted before it is read again.
const GIT_STALE: Duration = Duration::from_secs(4);
/// The width of the fades at the ends of a strip that scrolls.
const FADE: f32 = 24.0;
/// The top of a tab, below the bar's top edge; tabs reach the bar's bottom, so the shown one meets its panes.
const TAB_TOP: f32 = 6.0;
/// The height of a tab's label row, the macOS 28pt control row.
const TAB_ROW: f32 = 28.0;
/// About how wide a character of the breadcrumb is, to turn its room into a character budget.
const CRUMB_CHAR: f32 = 7.0;

/// What the title bar keeps between frames.
#[derive(Default)]
pub(crate) struct TitleBarState {
    /// How far the tab strip is scrolled.
    scroll: Cell<f32>,
    /// The strip's visible and full widths as last laid out, for the wheel.
    strip: Cell<(f32, f32)>,
    /// The width of a tab plus its gap, as last laid out.
    pitch: Cell<f32>,
    /// The tab last scrolled into view; another shown tab is scrolled to.
    revealed: Cell<Option<TabId>>,
    /// The tab under the pointer.
    hover: Option<TabId>,
    /// The tab whose card shows.
    card: Option<TabId>,
    /// Counts the times a card opened; each opening fades in afresh.
    card_generation: u64,
    card_task: Option<Task<()>>,
    card_closed_at: Option<Instant>,
    /// Tabs fading out after they closed.
    closing: Vec<ClosingTab>,
    /// `git status` of the folders the bar showed, by folder.
    git: RefCell<HashMap<PathBuf, GitEntry>>,
    poll: Option<Task<()>>,
}

/// A closed tab, drawn fading out where it was.
struct ClosingTab {
    id: TabId,
    x: f32,
    width: f32,
    icon: IconName,
    title: SharedString,
    at: Instant,
}

struct GitEntry {
    state: Option<GitState>,
    checked: Instant,
    pending: bool,
}

/// What a pane's tab shows about it live: what it did while the tab was in the background, and the program in
/// the foreground of its terminal.
#[derive(Debug, Default)]
pub(crate) struct PaneLive {
    activity: PaneActivity,
    program: Option<String>,
}

impl PaneLive {
    /// The full-screen program running in the terminal, `None` at the shell.
    pub(crate) fn program(&self) -> Option<&str> {
        self.program.as_deref()
    }
}

impl Pane {
    /// What runs in it, for its icon.
    pub(super) fn kind(&self) -> ProgramKind {
        match &self.body {
            PaneBody::Browser(_) => ProgramKind::Browser,
            PaneBody::Terminal(_) if self.harness || self.pinned_agent_id.is_some() => {
                ProgramKind::Agent
            }
            PaneBody::Terminal(_) => self.live.program().map_or(ProgramKind::Shell, program_kind),
        }
    }
}

/// The icon for a pane running `kind`.
pub(super) fn kind_icon(kind: ProgramKind) -> IconName {
    match kind {
        ProgramKind::Agent => IconName::Sparkles,
        ProgramKind::Shell => IconName::Terminal,
        ProgramKind::Browser => IconName::Globe,
        ProgramKind::Editor => IconName::Code,
        ProgramKind::Monitor => IconName::Activity,
        ProgramKind::Git => IconName::GitBranch,
        ProgramKind::App => IconName::AppWindow,
    }
}

/// What the `+` button's menu opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NewTabKind {
    Shell,
    Harness,
    Browser,
}

/// The `+` button's menu, in order.
pub(super) const NEW_TAB_MENU: [(NewTabKind, &str); 3] = [
    (NewTabKind::Shell, "New Shell Tab"),
    (NewTabKind::Harness, "New Harness Session"),
    (NewTabKind::Browser, "New Browser Tab"),
];

/// The menu a right click on the `+` button opens.
fn new_tab_menu(mut menu: PopupMenu, workspace: WeakEntity<Workspace>) -> PopupMenu {
    for (index, (kind, label)) in NEW_TAB_MENU.into_iter().enumerate() {
        if index == 1 {
            menu = menu.separator();
        }
        let workspace = workspace.clone();
        menu = menu.item(PopupMenuItem::new(label).on_click(
            move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = workspace.update(cx, |this, cx| this.open_new_tab_kind(kind, window, cx));
            },
        ));
    }
    menu
}

/// The name of the program in the foreground of the terminal whose shell is `shell`: its newest child process,
/// or `None` at the prompt.
#[cfg(target_os = "macos")]
fn foreground_program(shell: u32) -> Option<String> {
    let shell = libc::pid_t::try_from(shell).ok()?;
    let mut pids = [0 as libc::pid_t; 32];
    let size = std::mem::size_of_val(&pids) as libc::c_int;
    // SAFETY: the buffer is `size` bytes of plain integers the call fills.
    let count = unsafe { libc::proc_listchildpids(shell, pids.as_mut_ptr().cast(), size) };
    let count = usize::try_from(count).ok()?.min(pids.len());
    let child = pids[..count].iter().copied().filter(|&pid| pid > 0).max()?;
    let mut name = [0u8; 256];
    // SAFETY: `name` is a writable buffer of the length passed.
    let written = unsafe { libc::proc_name(child, name.as_mut_ptr().cast(), name.len() as u32) };
    let written = usize::try_from(written).ok().filter(|&n| n > 0)?;
    Some(String::from_utf8_lossy(&name[..written.min(name.len())]).into_owned())
}

#[cfg(not(target_os = "macos"))]
fn foreground_program(_shell: u32) -> Option<String> {
    None
}

/// `git status` of folder `dir`, read with the `git` on the path; `None` outside a work tree. Blocks: run it off
/// the UI thread.
fn read_git_status(dir: &Path) -> Option<GitState> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "status",
            "--porcelain=v1",
            "--branch",
            "--untracked-files=normal",
        ])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| parse_git_status(&String::from_utf8_lossy(&output.stdout)))
        .flatten()
}

/// The colour of `attention`'s dot, `None` for nothing.
fn attention_color(attention: Attention, theme: &Theme) -> Option<Hsla> {
    match attention {
        Attention::None => None,
        Attention::Unread => Some(theme.text_muted),
        Attention::Bell => Some(theme.warning),
        Attention::NeedsYou => Some(theme.accent),
        Attention::Error => Some(theme.danger),
    }
}

/// What `attention` means, for the card.
fn attention_label(attention: Attention) -> Option<&'static str> {
    match attention {
        Attention::None => None,
        Attention::Unread => Some("New output"),
        Attention::Bell => Some("Rang the bell"),
        Attention::NeedsYou => Some("Finished, waiting for you"),
        Attention::Error => Some("Finished with an error"),
    }
}

/// `micros` micro-dollars as money: cents, or tenths of a cent below a cent.
fn format_cost(micros: u64) -> String {
    let dollars = micros as f64 / 1_000_000.0;
    if dollars < 0.01 && micros > 0 {
        format!("${dollars:.3}")
    } else {
        format!("${dollars:.2}")
    }
}

/// A tab's icon with its live state: a spinning accent ring while a harness works in it, and a dot when it has
/// something for the user. `ring` is the colour behind the dot, which cuts it out of the icon.
#[allow(clippy::too_many_arguments)]
fn tab_glyph(
    id: impl Into<gpui::ElementId>,
    kind: ProgramKind,
    status: TabStatus,
    active: bool,
    window_active: bool,
    ambient: bool,
    ring: Hsla,
    theme: &Theme,
) -> AnyElement {
    let kind_color = match kind {
        ProgramKind::Agent => theme.agent[0],
        _ => theme.accent,
    };
    let color = if active && window_active {
        kind_color
    } else {
        theme.text_subtle
    };
    let mut slot = div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(16.0));
    if status.busy {
        let spin = if window_active {
            theme.accent
        } else {
            theme.text_muted
        };
        let arc = Icon::new(IconName::Loader).size_px(px(16.0)).color(spin);
        let arc = if ambient {
            arc.with_animation(
                id,
                Animation::new(Duration::from_millis(900)).repeat(),
                |icon, t| icon.rotation(radians(t * std::f32::consts::TAU)),
            )
            .into_any_element()
        } else {
            arc.into_any_element()
        };
        slot = slot
            .child(
                div()
                    .absolute()
                    .top(px(1.5))
                    .left(px(1.5))
                    .size(px(13.0))
                    .rounded_full()
                    .border_1()
                    .border_color(spin.alpha(0.22)),
            )
            .child(div().absolute().top_0().left_0().child(arc))
            .child(Icon::new(kind_icon(kind)).size_px(px(8.0)).color(spin));
    } else {
        slot = slot.child(Icon::new(kind_icon(kind)).size(IconSize::Sm).color(color));
    }
    if let Some(dot) = attention_color(status.attention, theme) {
        let dot = if window_active { dot } else { dot.opacity(0.7) };
        slot = slot.child(
            div()
                .absolute()
                .top(px(-2.0))
                .right(px(-3.0))
                .size(px(8.0))
                .rounded_full()
                .bg(dot)
                .border_1()
                .border_color(ring),
        );
    }
    slot.into_any_element()
}

/// How one tab is drawn this frame.
struct TabLook {
    x: f32,
    width: f32,
    active: bool,
    /// A drag over it would join it.
    joining: bool,
    /// It is being dragged and shows where it was.
    lifted: bool,
    /// It is being dragged and stands in the gap where it would land.
    placeholder: bool,
    /// The rule before it shows (neither it nor the tab before it is the shown one).
    separator: bool,
    keys: Option<String>,
    status: TabStatus,
    kind: ProgramKind,
    window_active: bool,
    ambient: bool,
    /// How much of it shows: a tab cut by an edge of a scrolled strip fades.
    opacity: f32,
}

impl Workspace {
    /// Start looking at the programs in the terminals (and the focused folder's git status) every second.
    pub(super) fn start_title_bar(&mut self, cx: &mut Context<Self>) {
        self.title_bar.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRAM_POLL).await;
                if this.update(cx, |this, cx| this.poll_programs(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    /// Read again what runs in the foreground of every terminal; a change renames its tab.
    fn poll_programs(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        for pane in self.tabs.iter_mut().flat_map(|tab| tab.panes.values_mut()) {
            let Some(view) = pane.terminal() else {
                continue;
            };
            let program = foreground_program(view.read(cx).session().pid())
                .as_deref()
                .and_then(program_label);
            if pane.live.program != program {
                pane.live.program = program;
                changed = true;
            }
        }
        if let Some(dir) = self
            .active_tab()
            .and_then(Tab::focused)
            .and_then(|p| p.cwd.clone())
        {
            let _ = self.git_state(&dir, cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// The terminal of pane `pane` changed: take a look at what it did, for its tab's status.
    pub(super) fn observe_activity(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        let Some(index) = self.locate(pane) else {
            return;
        };
        let visible = index == self.active;
        let Some(entry) = self.tabs[index].panes.get_mut(&pane) else {
            return;
        };
        let Some(view) = entry.terminal().cloned() else {
            return;
        };
        let view = view.read(cx);
        let look = Observation {
            generation: view.session().generation(),
            harness: view.harness_running(),
            busy: view.harness_status().is_some_and(|s| !s.busy.is_empty()),
            failed: view
                .harness_cards()
                .last()
                .is_some_and(|c| c.status == "err"),
            visible,
        };
        let before = entry.live.activity;
        entry.live.activity.observe(look);
        if entry.live.activity != before
            && (entry.live.activity.attention() != before.attention()
                || entry.live.activity.busy() != before.busy())
        {
            cx.notify();
        }
        self.sync_deck_from_terminals(cx);
    }

    /// Pane `pane` rang the bell.
    pub(super) fn note_bell(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        let Some(index) = self.locate(pane) else {
            return;
        };
        let visible = index == self.active;
        if let Some(entry) = self.tabs[index].panes.get_mut(&pane) {
            entry.live.activity.bell(visible);
            cx.notify();
        }
    }

    /// The tab at `index` is about to close: keep a ghost of it to fade out where it was.
    pub(super) fn note_tab_closing(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let pitch = self.title_bar.pitch.get();
        if pitch <= 0.0 || self.tabs.len() <= 1 {
            return;
        }
        self.title_bar.closing.push(ClosingTab {
            id: tab.id,
            x: index as f32 * pitch,
            width: pitch - bar::TAB_GAP,
            icon: tab.icon(),
            title: tab.title().into(),
            at: Instant::now(),
        });
        if self.title_bar.card == Some(tab.id) {
            self.title_bar.card = None;
        }
    }

    /// Open what the `+` menu's entry `kind` names.
    pub(super) fn open_new_tab_kind(
        &mut self,
        kind: NewTabKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            NewTabKind::Shell => self.new_tab(window, cx),
            NewTabKind::Browser => self.new_tab_of(PaneKindChoice::Browser(None), None, window, cx),
            NewTabKind::Harness => {
                // A shell that starts the harness, so the tab stays when the session ends.
                let before = self.tabs.len();
                self.new_tab(window, cx);
                if self.tabs.len() > before
                    && let Some(view) = self
                        .active_tab()
                        .and_then(Tab::focused)
                        .and_then(Pane::terminal)
                {
                    let _ = view.read(cx).session().write(b"harness\r");
                }
            }
        }
    }

    /// Run lazygit on the repository at `dir` in a split beside the focused pane.
    fn open_lazygit(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let command = format!(
            "cd {} && lazygit",
            shell_single_quote(&dir.to_string_lossy())
        );
        self.split_with(
            PaneKindChoice::Command(command),
            SplitAxis::Horizontal,
            window,
            cx,
        );
    }

    /// The git status of folder `dir` as last read, reading it again in the background when it is stale.
    fn git_state(&self, dir: &Path, cx: &mut Context<Self>) -> Option<GitState> {
        let mut cache = self.title_bar.git.borrow_mut();
        let stale = cache
            .get(dir)
            .is_none_or(|entry| !entry.pending && entry.checked.elapsed() >= GIT_STALE);
        let known = cache.get(dir).and_then(|entry| entry.state.clone());
        if stale {
            let entry = cache.entry(dir.to_path_buf()).or_insert(GitEntry {
                state: None,
                checked: Instant::now(),
                pending: true,
            });
            entry.pending = true;
            let dir = dir.to_path_buf();
            let executor = cx.background_executor().clone();
            cx.spawn(async move |this, cx| {
                let read = dir.clone();
                let state = executor.spawn(async move { read_git_status(&read) }).await;
                let _ = this.update(cx, |this, cx| {
                    let mut cache = this.title_bar.git.borrow_mut();
                    let changed = cache.get(&dir).is_none_or(|e| e.state != state);
                    cache.insert(
                        dir,
                        GitEntry {
                            state,
                            checked: Instant::now(),
                            pending: false,
                        },
                    );
                    drop(cache);
                    if changed {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        known
    }

    /// The pointer came onto tab `tab` or left it: its card shows after a rest, and at once while another tab's
    /// card shows (or just did).
    fn tab_hovered(
        &mut self,
        tab: TabId,
        hovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.title_bar;
        if hovered {
            state.hover = Some(tab);
            if cx.has_active_drag() {
                return;
            }
            let warm = state.card.is_some()
                || state
                    .card_closed_at
                    .is_some_and(|at| at.elapsed() < CARD_WARM);
            if warm {
                if state.card.is_none() {
                    state.card_generation += 1;
                }
                state.card = Some(tab);
                state.card_task = None;
                cx.notify();
                return;
            }
            state.card_task = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(CARD_DWELL).await;
                let _ = this.update(cx, |this, cx| {
                    if this.title_bar.hover == Some(tab) && !cx.has_active_drag() {
                        this.title_bar.card_generation += 1;
                        this.title_bar.card = Some(tab);
                        cx.notify();
                    }
                });
            }));
        } else if state.hover == Some(tab) {
            state.hover = None;
            state.card_task = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(CARD_LINGER).await;
                let _ = this.update(cx, |this, cx| {
                    let state = &mut this.title_bar;
                    if state.hover.is_none() && state.card.is_some() {
                        state.card = None;
                        state.card_closed_at = Some(Instant::now());
                        cx.notify();
                    }
                });
            }));
        }
    }

    pub(super) fn tab_offset(&self, index: usize) -> f32 {
        index as f32 * self.title_bar.pitch.get() - self.title_bar.scroll.get()
    }

    /// Put the card away for good, as a press on a tab does.
    pub(super) fn dismiss_tab_card(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.title_bar;
        state.card_task = None;
        state.card_closed_at = None;
        if state.card.take().is_some() {
            cx.notify();
        }
    }

    /// Whether a terminal of the shown tab shows harness widget cards, which the widgets button hides and shows.
    fn shown_tab_has_widgets(&self, cx: &App) -> bool {
        self.active_tab().is_some_and(|tab| {
            tab.panes
                .values()
                .filter_map(Pane::terminal)
                .any(|view| view.read(cx).has_harness_widgets())
        })
    }

    fn toggle_widgets(&mut self, cx: &mut Context<Self>) {
        let hidden = !xctx_term_view::widgets_hidden(cx);
        xctx_term_view::set_widgets_hidden(hidden, cx);
        for view in self
            .tabs
            .iter()
            .flat_map(|t| t.panes.values())
            .filter_map(Pane::terminal)
        {
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// The status a tab's icon shows.
    fn status_of(&self, tab: &Tab, cx: &App) -> TabStatus {
        let mut status = tab_status(tab.panes.values().map(|pane| {
            let busy = pane.terminal().is_some_and(|view| {
                view.read(cx)
                    .harness_status()
                    .is_some_and(|s| !s.busy.is_empty())
            });
            (busy, pane.live.activity.attention())
        }));
        let deck = self.tab_deck(tab, cx);
        if deck.running_count() > 0 {
            status.busy = true;
        }
        let is_active = self.active_tab().is_some_and(|active| active.id == tab.id);
        if !is_active {
            if deck.failed_count() > 0 {
                status.attention = status.attention.max(Attention::Error);
            } else if deck.needs_you_count() > 0 {
                status.attention = status.attention.max(Attention::NeedsYou);
            }
        }
        status
    }

    /// The title bar row. Its empty parts move the window and zoom it on a double click.
    pub(super) fn render_title_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The shown tab has nothing unseen.
        if let Some(tab) = self.tabs.get_mut(self.active) {
            for pane in tab.panes.values_mut() {
                pane.live.activity.seen();
            }
        }
        self.title_bar
            .closing
            .retain(|ghost| ghost.at.elapsed() < CLOSE_FADE * 2);
        let theme = Theme::of(cx);
        let window_active = window.is_window_active();
        let ambient = ambient_enabled(window, cx);
        let width = f32::from(window.viewport_size().width);
        let dragging = cx.has_active_drag();
        let drop = dragging.then_some(self.tab_drop).flatten();
        let ghost = dragging.then(|| self.drag_ghost.clone()).flatten();
        let widgets = self.shown_tab_has_widgets(cx);
        let layout = bar_layout(
            width,
            self.tabs.len(),
            3 + usize::from(widgets),
            self.crumb_want(cx),
        );
        let lifted = ghost
            .as_ref()
            .and_then(|ghost| ghost.tab)
            .and_then(|id| self.tab_index(id));
        let gap = match drop {
            Some(BarTarget::Slot(slot)) if ghost.is_some() => Some(slot),
            _ => None,
        };
        let (slots, gap_slot, total) =
            strip_slots(self.tabs.len(), lifted.filter(|_| gap.is_some()), gap);
        let pitch = layout.tab_width + bar::TAB_GAP;
        self.title_bar.pitch.set(pitch);
        let content = strip_span(total, layout.tab_width);
        let room = (width
            - bar::INSET
            - bar::PAD_RIGHT
            - bar::PLUS
            - 2.0 * bar::GROUP_GAP
            - if layout.search_full {
                bar::SEARCH_FULL
            } else {
                bar::SEARCH_COMPACT
            }
            - if layout.actions {
                (3 + usize::from(widgets)) as f32 * (bar::ACTION + bar::ACTION_GAP) + bar::RULE
            } else {
                0.0
            })
        .max(0.0);
        let viewport = content.min(room.max(layout.strip_width));
        let max_scroll = (content - viewport).max(0.0);
        let mut scroll = self.title_bar.scroll.get().clamp(0.0, max_scroll);
        let shown = self.active_tab().map(Tab::id);
        if self.title_bar.revealed.get() != shown
            && let Some(slot) = slots.get(self.active)
        {
            scroll = reveal(
                scroll,
                viewport,
                content,
                *slot as f32 * pitch,
                layout.tab_width,
                if max_scroll > 0.0 { FADE } else { 0.0 },
            );
            self.title_bar.revealed.set(shown);
        }
        self.title_bar.scroll.set(scroll);
        self.title_bar.strip.set((viewport, content));
        // Filled again as the tabs drawn in this frame are laid out; tabs that closed or merged leave nothing.
        self.tab_bounds.borrow_mut().clear();

        let mut children: Vec<AnyElement> = Vec::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            let active = index == self.active;
            let is_lifted = lifted == Some(index);
            let previous_active = index > 0
                && slots.get(index).is_some_and(|&slot| {
                    slots
                        .iter()
                        .position(|&s| s + 1 == slot)
                        .is_some_and(|prev| prev == self.active)
                });
            let x = slots[index] as f32 * pitch;
            let shown_part = ((x + layout.tab_width).min(scroll + viewport) - x.max(scroll))
                .clamp(0.0, layout.tab_width)
                / layout.tab_width.max(1.0);
            let look = TabLook {
                opacity: if max_scroll > 0.0 {
                    0.25 + 0.75 * shown_part * shown_part
                } else {
                    1.0
                },
                x,
                width: layout.tab_width,
                active,
                joining: drop == Some(BarTarget::Join(tab.id)),
                lifted: is_lifted,
                placeholder: is_lifted && gap.is_some(),
                separator: slots[index] > 0 && !active && !previous_active && !is_lifted,
                keys: (!active && layout.tab_width >= 168.0)
                    .then(|| key_chord(&ActivateTab(index), cx))
                    .flatten(),
                status: self.status_of(tab, cx),
                kind: tab.focused().map_or(ProgramKind::Shell, Pane::kind),
                window_active,
                ambient,
            };
            children.push(self.render_tab(index, tab, look, &theme, cx));
        }
        // A pane dragged in opens a gap of its own, showing what it is.
        if let (Some(slot), None, Some(ghost)) = (gap_slot, lifted, ghost.as_ref()) {
            children.push(
                tab_placeholder(("tab-gap", slot), ghost.icon, ghost.title.clone(), &theme)
                    .absolute()
                    .top(px(TAB_TOP))
                    .left(px(slot as f32 * pitch))
                    .w(px(layout.tab_width))
                    .with_animation(
                        ("tab-gap-in", slot),
                        Animation::new(xctx_ui::motion::MICRO),
                        |el, t| el.opacity(t),
                    )
                    .into_any_element(),
            );
        }
        for ghost in &self.title_bar.closing {
            let (width, x) = (ghost.width, ghost.x);
            children.push(
                div()
                    .absolute()
                    .top(px(TAB_TOP))
                    .left(px(ghost.x))
                    .h(px(TAB_ROW))
                    .w(px(width))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .pl(px(10.0))
                    .overflow_hidden()
                    .text_size(Theme::TEXT_MD)
                    .text_color(theme.text_subtle)
                    .child(
                        Icon::new(ghost.icon)
                            .size(IconSize::Sm)
                            .color(theme.text_subtle),
                    )
                    .child(div().min_w_0().truncate().child(ghost.title.clone()))
                    .with_animation(
                        ("tab-closing", ghost.id.0),
                        Animation::new(CLOSE_FADE).with_easing(ease_out_quint),
                        move |el, t| {
                            el.opacity(1.0 - t)
                                .w(px(width * (1.0 - t)))
                                .left(px(x + ghost_x_for(width, t)))
                        },
                    )
                    .into_any_element(),
            );
        }
        let fade = |left: bool| {
            let (from, to) = (theme.chrome, theme.chrome.alpha(0.0));
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .w(px(FADE))
                .when(left, |el| el.left_0())
                .when(!left, |el| el.right_0())
                .bg(linear_gradient(
                    if left { 90.0 } else { 270.0 },
                    linear_color_stop(from, 0.0),
                    linear_color_stop(to, 1.0),
                ))
        };
        let strip = div()
            .id("tab-strip")
            .relative()
            .flex_none()
            .w(px(viewport))
            .h_full()
            .overflow_hidden()
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let (viewport, content) = this.title_bar.strip.get();
                let max = (content - viewport).max(0.0);
                if max <= 0.0 {
                    return;
                }
                let delta = event.delta.pixel_delta(px(16.0));
                let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
                let step = if dx.abs() > dy.abs() { dx } else { dy };
                let scroll = (this.title_bar.scroll.get() - step).clamp(0.0, max);
                this.title_bar.scroll.set(scroll);
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(-scroll))
                    .w(px(content))
                    .h_full()
                    .children(children),
            )
            // Over an opaque bar the cut ends also fade under a gradient; a translucent one would show it as a band.
            .when(!theme.is_translucent() && scroll > 0.5, |el| {
                el.child(fade(true))
            })
            .when(!theme.is_translucent() && scroll < max_scroll - 0.5, |el| {
                el.child(fade(false))
            });

        let workspace = cx.entity().downgrade();
        let plus = div()
            .id("tab-new-wrap")
            .flex()
            .flex_none()
            .items_center()
            .ml(px(bar::GROUP_GAP / 2.0))
            .occlude()
            .child(
                Button::new("tab-new", "")
                    .icon(IconName::Plus)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Toolbar)
                    .tooltip_with_keys("New tab · right-click for more", key_chord(&NewTab, cx))
                    .selector("tab-new")
                    .on_click(cx.listener(|this, _, window, cx| this.new_tab(window, cx))),
            )
            .context_menu(move |menu, _, _| new_tab_menu(menu, workspace.clone()));

        let crumb = (layout.crumb_width >= bar::CRUMB_MIN)
            .then(|| {
                self.render_breadcrumb(
                    layout.crumb_width - 2.0 * bar::GROUP_GAP,
                    window_active,
                    &theme,
                    cx,
                )
            })
            .flatten();
        let actions = layout
            .actions
            .then(|| self.render_bar_actions(widgets, &theme, cx));
        let search = self.render_search(layout.search_full, &theme, cx);

        div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(Theme::TITLE_BAR_HEIGHT)
            .pl(px(bar::INSET))
            .pr(px(bar::PAD_RIGHT))
            // The whole row follows a drag, so the space before the first tab and after the last count as the gaps
            // at the two ends.
            .on_drag_move::<DraggedTab>(cx.listener(
                |this, event: &DragMoveEvent<DraggedTab>, window, cx| {
                    let Some(dragged) = event.dragged_item().downcast_ref::<DraggedTab>() else {
                        return;
                    };
                    let id = TabId(dragged.id);
                    let ghost = DragGhost {
                        icon: dragged.icon,
                        title: dragged.title.clone(),
                        tab: Some(id),
                    };
                    let hit = if event.bounds.contains(&event.event.position) {
                        this.bar_hit(f32::from(event.event.position.x), Some(id), None)
                    } else {
                        Some(None)
                    };
                    this.title_bar.card = None;
                    this.note_bar_drag(hit, ghost, window, cx);
                },
            ))
            .on_drag_move::<DraggedPane>(cx.listener(
                |this, event: &DragMoveEvent<DraggedPane>, window, cx| {
                    let Some(dragged) = event.dragged_item().downcast_ref::<DraggedPane>() else {
                        return;
                    };
                    let ghost = DragGhost {
                        icon: dragged.icon,
                        title: dragged.title.clone(),
                        tab: None,
                    };
                    let hit = if event.bounds.contains(&event.event.position) {
                        this.bar_hit(f32::from(event.event.position.x), None, Some(dragged.pane))
                    } else {
                        Some(None)
                    };
                    this.note_bar_drag(hit, ghost, window, cx);
                },
            ))
            .on_drag_move::<xctx_ui::DraggedAgent>(cx.listener(
                |this, event: &DragMoveEvent<xctx_ui::DraggedAgent>, window, cx| {
                    let Some(dragged) =
                        event.dragged_item().downcast_ref::<xctx_ui::DraggedAgent>()
                    else {
                        return;
                    };
                    let ghost = DragGhost {
                        icon: IconName::Sparkles,
                        title: dragged.title.clone(),
                        tab: None,
                    };
                    let hit = if event.bounds.contains(&event.event.position) {
                        this.bar_hit(f32::from(event.event.position.x), None, None)
                    } else {
                        Some(None)
                    };
                    this.title_bar.card = None;
                    this.note_bar_drag(hit, ghost, window, cx);
                },
            ))
            .on_drop(cx.listener(|this, dragged: &DraggedTab, window, cx| {
                this.drop_tab_on_bar(TabId(dragged.id), window, cx)
            }))
            .on_drop(cx.listener(|this, dragged: &DraggedPane, window, cx| {
                this.drop_pane_on_bar(dragged.pane, window, cx)
            }))
            .on_drop(
                cx.listener(|this, dragged: &xctx_ui::DraggedAgent, window, cx| {
                    this.drop_agent_on_bar(dragged, window, cx)
                }),
            )
            .child(strip)
            .child(plus)
            .child(window_drag_area("title-drag").min_w(px(bar::GROUP_GAP)))
            .children(crumb.map(|crumb| {
                div()
                    .flex()
                    .flex_none()
                    .h_full()
                    .items_center()
                    .child(crumb)
            }))
            .when(layout.crumb_width >= bar::CRUMB_MIN, |row| {
                row.child(window_drag_area("title-drag-right").min_w(px(bar::GROUP_GAP)))
            })
            .children(actions)
            .child(search)
            .into_any_element()
    }

    /// One tab of the strip, placed at its slot; it glides to a new slot and a new width on a spring.
    fn render_tab(
        &self,
        index: usize,
        tab: &Tab,
        look: TabLook,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tab_id = tab.id;
        let title = tab.title();
        let pane_count = tab.tree.panes().len();
        let text = match (look.active, look.window_active) {
            (true, true) => theme.text,
            (true, false) | (false, true) => theme.text_muted,
            (false, false) => theme.text_subtle,
        };
        let (hover_text, hover_wash) = (theme.text, theme.hover.opacity(0.75));
        let opaque_chrome = theme.chrome.alpha(1.0);
        let ring = if look.active {
            opaque_chrome.blend(theme.surface)
        } else {
            opaque_chrome
        };
        let glyph = tab_glyph(
            ("tab-spinner", tab_id.0),
            look.kind,
            look.status,
            look.active,
            look.window_active,
            look.ambient,
            ring,
            theme,
        );
        let close = Button::new(("tab-close", tab_id.0), "")
            .icon(IconName::Close)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Compact)
            .tooltip_with_keys("Close tab", key_chord(&CloseTab, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.close_tab(tab_id, window, cx);
            }));
        let subtle = theme.text_subtle;
        // Every tab keeps room for its close button (and ⌘N), shown on the shown tab and under the pointer, so a
        // long title always ends in an ellipsis before it.
        let end = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .children(look.keys.clone().map(|keys| {
                div()
                    .text_size(Theme::TEXT_XS)
                    .text_color(subtle)
                    .child(keys)
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(22.0))
                    .justify_center()
                    .child(close),
            )
            .when(!look.active, |end| {
                end.opacity(0.0)
                    .group_hover("tab", |style| style.opacity(1.0))
            });
        let badge = (pane_count > 1 && look.width >= 132.0).then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(Theme::SPACE_0_5)
                .text_size(Theme::TEXT_XS)
                .text_color(subtle)
                .child(Icon::new(IconName::Layers).size(IconSize::Xs).color(subtle))
                .child(pane_count.to_string())
        });
        let accent = theme.accent;
        let row = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(TAB_ROW))
            .flex()
            .items_center()
            .gap(px(6.0))
            .pl(px(10.0))
            .pr(px(3.0))
            .rounded(Theme::RADIUS_MD)
            .border_1()
            .border_color(gpui::transparent_black())
            .when(!look.active && !look.lifted, |row| {
                row.group_hover("tab", move |style| {
                    style.bg(hover_wash).text_color(hover_text)
                })
            })
            .when(look.joining, |row| {
                row.bg(accent.alpha(0.16))
                    .border_color(accent)
                    .shadow(vec![Theme::glow(accent.alpha(0.35), 1.0)])
            })
            .child(glyph)
            .child(div().flex_1().min_w_0().truncate().child(title.clone()))
            .children(self.render_deck_spines(tab, theme, cx))
            .children(badge)
            .child(end);
        let tab_bounds = self.tab_bounds.clone();
        let workspace = cx.entity().downgrade();
        let only_tab = self.tabs.len() == 1;
        let border = theme.border_subtle;
        let sheet = theme.surface;
        let element = div()
            .id(("tab", tab_id.0))
            .debug_selector(move || format!("tab-{index}"))
            .group("tab")
            .relative()
            .size_full()
            .text_size(Theme::TEXT_MD)
            .text_color(text)
            .occlude()
            // Every tab has the edge, so the shown one's label sits where the others' do.
            .rounded_t(px(9.0))
            .border_t_1()
            .border_l_1()
            .border_r_1()
            .border_color(gpui::transparent_black())
            // The shown tab is a sheet of the pane below it: the panes' fill and edge, open at the bottom.
            .when(look.active && !look.lifted, |el| {
                el.bg(sheet)
                    .border_color(border)
                    .font_weight(FontWeight::MEDIUM)
            })
            .when(look.separator, |el| {
                el.child(
                    div()
                        .absolute()
                        .left(px(-1.5))
                        .top(px(6.0))
                        .h(px(16.0))
                        .w(px(1.0))
                        .bg(theme.border),
                )
            })
            .child(row)
            .when(look.lifted && !look.placeholder, |el| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(TAB_ROW))
                        .rounded(Theme::RADIUS_MD)
                        .border_1()
                        .border_dashed()
                        .border_color(theme.border_strong),
                )
                .text_color(theme.text_subtle)
            })
            .on_drag(
                DraggedTab {
                    id: tab_id.0,
                    title: title.clone().into(),
                    icon: tab.icon(),
                    detail: if pane_count == 1 {
                        SharedString::from("Tab · 1 pane")
                    } else {
                        format!("Tab · {pane_count} panes").into()
                    },
                },
                |tab, _, _, cx| {
                    cx.new(|_| {
                        DragPreview::new(tab.icon, tab.title.clone()).detail(tab.detail.clone())
                    })
                },
            )
            .when(!look.lifted, |el| {
                // Each tab records where it is laid out in this frame, before any drag event reads it, so the strip
                // judges the pointer against where the tabs really are now.
                el.child(
                    canvas(
                        move |bounds, _, _| {
                            tab_bounds.borrow_mut().insert(tab_id, bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.dismiss_tab_card(cx)),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_tab(tab_id, window, cx);
            }))
            // A middle click closes the tab, as in every browser.
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| {
                    this.close_tab(tab_id, window, cx);
                }),
            )
            // The full title is the hover card's first line, so the tab has no tooltip to collide with it.
            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                this.tab_hovered(tab_id, *hovered, window, cx);
            }))
            .context_menu(move |menu, _, _| tab_menu(menu, workspace.clone(), tab_id, only_tab));
        let body: AnyElement = if look.placeholder {
            tab_placeholder(("tab-lifted", tab_id.0), tab.icon(), title.into(), theme)
                .size_full()
                .into_any_element()
        } else {
            // Keyed by the tab's stable id, so only a tab that was not drawn before plays it.
            element
                .with_animation(
                    ("tab-enter", tab_id.0),
                    Animation::new(Duration::from_millis(240)).with_easing(ease_out_quint),
                    |el, t| el.opacity(t).top(px(5.0 * (1.0 - t))),
                )
                .into_any_element()
        };
        div()
            .absolute()
            .top(px(TAB_TOP))
            .h(px(Theme::TITLE_BAR_HEIGHT.as_f32() - TAB_TOP))
            .opacity(look.opacity)
            .child(body)
            .with_spring(
                ("tab-w", tab_id.0),
                SpringAnimation::new(SPRING_SMOOTH).to(px(look.width)),
                |el, width| el.w(width),
            )
            .with_spring(
                ("tab-x", tab_id.0),
                SpringAnimation::new(SPRING_SNAPPY).to(px(look.x)),
                |el, x| el.map_element(|el| el.left(x)),
            )
            .into_any_element()
    }

    /// About how wide the breadcrumb of the focused pane would like to be, in full.
    fn crumb_want(&self, cx: &mut Context<Self>) -> f32 {
        let Some(pane) = self.active_tab().and_then(Tab::focused) else {
            return 0.0;
        };
        if let PaneBody::Browser(browser) = &pane.body {
            let url = browser.view.status().url.unwrap_or_default();
            return 48.0 + url.chars().count() as f32 * CRUMB_CHAR;
        }
        let Some(dir) = pane.cwd.clone() else {
            return 0.0;
        };
        let crumbs = breadcrumb(&dir, home_dir().as_deref(), usize::MAX / 4);
        let text: usize = crumbs.iter().map(|c| c.label.chars().count()).sum();
        let chip = self.git_state(&dir, cx).map_or(0.0, |git| {
            52.0 + git.branch.chars().count().min(24) as f32 * CRUMB_CHAR
        });
        24.0 + text as f32 * CRUMB_CHAR + crumbs.len() as f32 * 24.0 + chip
    }

    /// The breadcrumb of the focused pane: its folder's path, each folder opening in Finder, and its git branch,
    /// which opens lazygit; a browser shows its page's address. At most `room` wide.
    fn render_breadcrumb(
        &self,
        room: f32,
        window_active: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.active_tab()?.focused()?;
        let (muted, strong, subtle) = if window_active {
            (theme.text_muted, theme.text, theme.text_subtle)
        } else {
            (theme.text_subtle, theme.text_muted, theme.text_subtle)
        };
        let hover = theme.hover;
        let row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .h(px(TAB_ROW))
            .max_w(px(room))
            .overflow_hidden()
            .text_size(Theme::TEXT_MD)
            .occlude();
        if let PaneBody::Browser(browser) = &pane.body {
            let status = browser.view.status();
            let url = status.url.unwrap_or_default();
            let shown = url
                .split_once("://")
                .map_or(url.as_str(), |(_, rest)| rest)
                .trim_end_matches('/')
                .to_owned();
            let budget = ((room - 40.0) / CRUMB_CHAR).max(8.0) as usize;
            return Some(
                row.child(Icon::new(IconName::Globe).size(IconSize::Sm).color(subtle))
                    .child(
                        div()
                            .id("crumb-url")
                            .px(px(6.0))
                            .h(px(24.0))
                            .flex()
                            .items_center()
                            .rounded(Theme::RADIUS_MD)
                            .text_color(muted)
                            .hover(move |s| s.bg(hover).text_color(strong))
                            .tooltip(|_, cx| Tooltip::with_keys("Edit address", Some("⌘L"), cx))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.focus_focused_address(window, cx)
                            }))
                            .child(crate::tab_status::truncate_middle(&shown, budget)),
                    )
                    .into_any_element(),
            );
        }
        let dir = pane.cwd.clone()?;
        let harness_branch = pane
            .terminal()
            .and_then(|view| view.read(cx).harness_status().map(|s| s.branch.clone()))
            .filter(|branch| !branch.is_empty());
        let git = self.git_state(&dir, cx).or_else(|| {
            harness_branch.map(|branch| GitState {
                branch,
                dirty: false,
                ahead: 0,
                behind: 0,
            })
        });
        let chip_width = git.as_ref().map_or(0.0, |git| {
            56.0 + git.branch.chars().count().min(24) as f32 * CRUMB_CHAR
        });
        let budget = ((room - chip_width - 36.0) / (CRUMB_CHAR + 0.6)).max(6.0) as usize;
        let home = home_dir();
        let crumbs = breadcrumb(&dir, home.as_deref(), budget);
        let last = crumbs.len().saturating_sub(1);
        let mut row = row.child(
            div()
                .mr(px(2.0))
                .child(Icon::new(IconName::Folder).size(IconSize::Sm).color(subtle)),
        );
        for (index, Crumb { label, path }) in crumbs.into_iter().enumerate() {
            if index > 0 {
                row = row.child(
                    Icon::new(IconName::ChevronRight)
                        .size_px(px(10.0))
                        .color(subtle),
                );
            }
            let is_last = index == last;
            let segment = div()
                .id(("crumb", index))
                .px(px(5.0))
                .h(px(24.0))
                .flex()
                .items_center()
                .rounded(Theme::RADIUS_MD)
                .whitespace_nowrap()
                .text_color(if is_last { strong } else { muted })
                .when(is_last, |el| el.font_weight(FontWeight::MEDIUM))
                .child(label.clone());
            let segment = match path {
                Some(path) => {
                    let tip = format!("Open “{label}” in Finder");
                    segment
                        .hover(move |s| s.bg(hover).text_color(strong))
                        .tooltip(move |_, cx| Tooltip::view(tip.clone(), cx))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.open_path(path.clone(), cx)),
                        )
                }
                None => {
                    let tip = tilde_path(&dir, home.as_deref());
                    segment.tooltip(move |_, cx| Tooltip::view(tip.clone(), cx))
                }
            };
            row = row.child(segment);
        }
        // The branch chip stands beside the path, never cut by it.
        let mut row = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(TAB_ROW))
            .max_w(px(room))
            .child(row.max_w(px((room - chip_width).max(0.0))));
        if let Some(git) = git {
            let tip = format!(
                "{}{} · Open lazygit beside this pane",
                git.branch,
                if git.dirty {
                    " · uncommitted changes"
                } else {
                    ""
                }
            );
            let warning = theme.warning;
            let border = theme.border_subtle;
            let border_hover = theme.border;
            let fill = theme.hover.opacity(0.5);
            let sync = match (git.ahead, git.behind) {
                (0, 0) => None,
                (ahead, 0) => Some(format!("↑{ahead}")),
                (0, behind) => Some(format!("↓{behind}")),
                (ahead, behind) => Some(format!("↑{ahead} ↓{behind}")),
            };
            row = row.child(
                div()
                    .id("crumb-branch")
                    .ml(px(8.0))
                    .h(px(22.0))
                    .pl(px(7.0))
                    .pr(px(8.0))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.0))
                    .rounded_full()
                    .border_1()
                    .border_color(border)
                    .bg(fill)
                    .text_size(Theme::TEXT_SM)
                    .text_color(muted)
                    .hover(move |s| s.bg(hover).border_color(border_hover).text_color(strong))
                    .tooltip(move |_, cx| Tooltip::view(tip.clone(), cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_lazygit(dir.clone(), window, cx)
                    }))
                    .child(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::Xs)
                            .color(subtle),
                    )
                    .child(div().max_w(px(170.0)).truncate().child(git.branch.clone()))
                    .children(sync.map(|sync| div().text_color(subtle).child(sync)))
                    .when(git.dirty, |chip| {
                        chip.child(div().size(px(6.0)).rounded_full().bg(warning))
                    }),
            );
        }
        Some(row.into_any_element())
    }

    /// The quiet icon buttons before the search field: split right, split down, new browser and, while the
    /// harness shows widget cards in the shown tab, a switch for them.
    fn render_bar_actions(
        &self,
        widgets: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let button = |id: &'static str, icon: IconName| {
            Button::new(id, "")
                .icon(icon)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Toolbar)
                .selector(id)
        };
        let hidden = xctx_term_view::widgets_hidden(cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(bar::ACTION_GAP))
            .occlude()
            .child(
                button("bar-split-right", IconName::Columns2)
                    .tooltip_with_keys("Split right", key_chord(&SplitRight, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.split(SplitAxis::Horizontal, window, cx)
                    })),
            )
            .child(
                button("bar-split-down", IconName::Rows2)
                    .tooltip_with_keys("Split down", key_chord(&SplitDown, cx))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.split(SplitAxis::Vertical, window, cx)
                    })),
            )
            .child(
                button("bar-browser", IconName::Globe)
                    .tooltip_with_keys(
                        "New browser beside this pane",
                        key_chord(&NewBrowserSplit, cx),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.split_with(
                            PaneKindChoice::Browser(None),
                            SplitAxis::Horizontal,
                            window,
                            cx,
                        );
                    })),
            )
            .when(widgets, |row| {
                row.child(
                    button("bar-widgets", IconName::LayoutDashboard)
                        .selected(!hidden)
                        .tooltip(if hidden {
                            "Show harness widgets"
                        } else {
                            "Hide harness widgets"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_widgets(cx))),
                )
            })
            .child(div().mx(px(8.0)).w(px(1.0)).h(px(16.0)).bg(theme.border))
            .into_any_element()
    }

    /// The search field that opens the command palette; a single icon button when the bar is narrow.
    fn render_search(&self, full: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let keys = key_chord(&TogglePalette, cx);
        if !full {
            return div()
                .flex_none()
                .occlude()
                .child(
                    Button::new("title-palette", "")
                        .icon(IconName::Search)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Toolbar)
                        .tooltip_with_keys("Search commands, tabs and pages", keys)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_palette(window, cx)),
                        ),
                )
                .into_any_element();
        }
        let dark = theme.surface.l < 0.5;
        let well = if dark {
            gpui::black().opacity(0.22)
        } else {
            gpui::black().opacity(0.045)
        };
        let well_hover = if dark {
            gpui::black().opacity(0.30)
        } else {
            gpui::black().opacity(0.07)
        };
        let inset = BoxShadow {
            color: gpui::black().opacity(if dark { 0.35 } else { 0.08 }),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
            inset: true,
        };
        let (border, border_hover) = (theme.border_subtle, theme.border);
        let (placeholder, placeholder_hover) = (theme.text_subtle, theme.text_muted);
        div()
            .id("title-palette")
            .debug_selector(|| "title-palette".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .h(px(28.0))
            .w(px(bar::SEARCH_FULL))
            .pl(px(9.0))
            .pr(px(5.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(border)
            .bg(well)
            .shadow(vec![inset])
            .text_size(Theme::TEXT_MD)
            .text_color(placeholder)
            .occlude()
            .cursor_text()
            .hover(move |s| {
                s.bg(well_hover)
                    .border_color(border_hover)
                    .text_color(placeholder_hover)
            })
            .tooltip(|_, cx| Tooltip::view("Search commands, tabs and pages", cx))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx)))
            .child(
                Icon::new(IconName::Search)
                    .size(IconSize::Sm)
                    .color(theme.text_subtle),
            )
            .child(div().flex_1().min_w_0().truncate().child("Search commands"))
            .children(keys.map(|keys| Keycap::new(keys).into_div(theme)))
            .into_any_element()
    }

    /// The card under the tab the pointer rests on: what runs in it, where, on what branch, and for the harness
    /// its model, effort, what it is doing, how full its context is, what it cost and how many steps it took.
    pub(super) fn render_tab_card(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tab_id = self.title_bar.card?;
        if cx.has_active_drag() || self.deck.fan_open() {
            return None;
        }
        let index = self.tab_index(tab_id)?;
        let tab = &self.tabs[index];
        let pane = tab.focused()?;
        let theme = Theme::of(cx);
        let pitch = self.title_bar.pitch.get();
        let width = f32::from(window.viewport_size().width);
        let tab_left = bar::INSET + index as f32 * pitch - self.title_bar.scroll.get();
        let left = tab_left.clamp(8.0, (width - CARD_WIDTH - 8.0).max(8.0));
        let status = self.status_of(tab, cx);
        let home = home_dir();
        let pane_count = tab.tree.panes().len();
        let subtle = theme.text_subtle;
        let muted = theme.text_muted;

        let header = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(tab_glyph(
                ("card-spinner", tab_id.0),
                pane.kind(),
                status,
                true,
                true,
                ambient_enabled(window, cx),
                theme.overlay.alpha(1.0),
                &theme,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(Theme::TEXT_MD)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text)
                    .child(tab.title()),
            );
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .w(px(CARD_WIDTH))
            .rounded(Theme::RADIUS_LG)
            .border_1()
            .border_color(theme.border)
            .bg(theme.overlay)
            .shadow(vec![
                BoxShadow {
                    color: gpui::black().opacity(0.28),
                    offset: point(px(0.0), px(8.0)),
                    blur_radius: px(24.0),
                    spread_radius: px(-4.0),
                    inset: false,
                },
                BoxShadow {
                    color: gpui::black().opacity(0.12),
                    offset: point(px(0.0), px(1.0)),
                    blur_radius: px(3.0),
                    spread_radius: px(0.0),
                    inset: false,
                },
            ])
            .text_size(Theme::TEXT_SM)
            .text_color(muted)
            .child(header);

        let chip = |icon: IconName, label: String| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.0))
                .child(Icon::new(icon).size(IconSize::Xs).color(subtle))
                .child(label)
        };
        let divider = || div().h(px(1.0)).w_full().bg(theme.border_subtle);

        match &pane.body {
            PaneBody::Browser(browser) => {
                let page = browser.view.status();
                card = card.child(divider()).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_color(theme.text)
                                .truncate()
                                .child(page.title.unwrap_or_else(|| "Untitled page".to_owned())),
                        )
                        .child(
                            div()
                                .text_size(Theme::TEXT_XS)
                                .text_color(subtle)
                                .truncate()
                                .child(page.url.unwrap_or_else(|| "about:blank".to_owned())),
                        ),
                );
            }
            PaneBody::Terminal(view) => {
                let cwd = pane.cwd.clone();
                if let Some(cwd) = &cwd {
                    card = card.child(
                        div()
                            .truncate()
                            .text_color(muted)
                            .child(tilde_path(cwd, home.as_deref())),
                    );
                }
                let git = cwd.as_deref().and_then(|cwd| self.git_state(cwd, cx));
                let facts = div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .children(git.map(|git| {
                        chip(IconName::GitBranch, git.branch.clone()).when(git.dirty, |chip| {
                            chip.child(div().size(px(6.0)).rounded_full().bg(theme.warning))
                        })
                    }))
                    .child(chip(
                        IconName::Layers,
                        if pane_count == 1 {
                            "1 pane".to_owned()
                        } else {
                            format!("{pane_count} panes")
                        },
                    ))
                    .children(
                        pane.live
                            .program()
                            .map(|p| chip(kind_icon(program_kind(p)), p.to_owned())),
                    );
                card = card.child(facts);
                let deck = self.tab_deck(tab, cx);
                if !deck.is_empty() {
                    card = card.child(chip(IconName::Sparkles, deck.summary_label()));
                }
                let terminal = view.read(cx);
                if let Some(harness) = terminal.harness_status() {
                    let steps = terminal
                        .harness_cards()
                        .iter()
                        .filter(|c| c.kind == "tool")
                        .count();
                    let busy = !harness.busy.is_empty();
                    let doing = if busy {
                        harness.busy.clone()
                    } else {
                        attention_label(status.attention)
                            .unwrap_or("Ready for your next message")
                            .to_owned()
                    };
                    let pct = (harness.context_window > 0).then(|| {
                        ((harness.context_used as f64 / harness.context_window as f64).min(1.0)
                            * 100.0)
                            .round() as u32
                    });
                    let model = harness
                        .model
                        .split_once('/')
                        .map_or(harness.model.as_str(), |(_, m)| m)
                        .to_owned();
                    let stat = |value: String, label: &'static str| {
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_size(Theme::TEXT_MD)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text)
                                    .child(value),
                            )
                            .child(
                                div()
                                    .text_size(Theme::TEXT_XS)
                                    .text_color(subtle)
                                    .child(label),
                            )
                    };
                    let meter_color = match pct {
                        Some(p) if p >= 85 => theme.danger,
                        Some(p) if p >= 60 => theme.warning,
                        _ => theme.accent,
                    };
                    card = card
                        .child(divider())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(div().size(px(7.0)).rounded_full().bg(theme.agent[0]))
                                .child(
                                    div()
                                        .text_color(theme.text)
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(model),
                                )
                                .when(!harness.thinking.is_empty(), |row| {
                                    row.child(div().text_color(subtle).child("·")).child(
                                        div()
                                            .flex_none()
                                            .child(format!("{} effort", harness.thinking)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_color(if busy { theme.text } else { muted })
                                .when(!busy, |row| {
                                    row.when_some(
                                        attention_color(status.attention, &theme),
                                        |row, dot| {
                                            row.child(div().size(px(6.0)).rounded_full().bg(dot))
                                        },
                                    )
                                })
                                .when(busy, |row| {
                                    row.child(
                                        Icon::new(IconName::Loader)
                                            .size(IconSize::Xs)
                                            .color(theme.accent),
                                    )
                                })
                                .child(div().min_w_0().truncate().child(doing)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(8.0))
                                .child(stat(
                                    pct.map_or_else(|| "—".to_owned(), |p| format!("{p}%")),
                                    "Context",
                                ))
                                .child(stat(format_cost(harness.cost_micros), "Cost"))
                                .child(stat(
                                    steps.to_string(),
                                    if steps == 1 { "Step" } else { "Steps" },
                                )),
                        )
                        .children(pct.map(|p| {
                            div()
                                .h(px(3.0))
                                .w_full()
                                .rounded_full()
                                .bg(theme.border_subtle)
                                .child(
                                    div()
                                        .h_full()
                                        .rounded_full()
                                        .bg(meter_color)
                                        .w(px((CARD_WIDTH - 26.0) * p as f32 / 100.0)),
                                )
                        }));
                } else if let Some(label) = attention_label(status.attention) {
                    card = card.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when_some(attention_color(status.attention, &theme), |row, dot| {
                                row.child(div().size(px(6.0)).rounded_full().bg(dot))
                            })
                            .child(label),
                    );
                }
            }
        }
        let generation = self.title_bar.card_generation;
        Some(
            div()
                .absolute()
                .top(Theme::TITLE_BAR_HEIGHT + px(4.0))
                .child(card)
                .with_animation(
                    ("tab-card-in", generation),
                    Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint),
                    |el, t| el.opacity(t).mt(px(-4.0 * (1.0 - t))),
                )
                .with_spring(
                    ("tab-card-x", generation),
                    SpringAnimation::new(SPRING_SNAPPY).to(px(left)),
                    |el, x| el.map_element(|el| el.left(x)),
                )
                .into_any_element(),
        )
    }
}

/// Where a closing tab's ghost sits as it shrinks toward its middle, relative to its slot.
fn ghost_x_for(width: f32, t: f32) -> f32 {
    width * t / 2.0
}

/// The dashed accent slot where a dragged tab or pane would land, showing what it is.
fn tab_placeholder(
    id: impl Into<gpui::ElementId>,
    icon: IconName,
    title: SharedString,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(TAB_ROW))
        .pl(px(10.0))
        .pr(px(8.0))
        .overflow_hidden()
        .rounded(Theme::RADIUS_MD)
        .border_1()
        .border_dashed()
        .border_color(theme.accent)
        .bg(theme.accent.alpha(0.12))
        .text_size(Theme::TEXT_MD)
        .text_color(theme.accent)
        .child(Icon::new(icon).size(IconSize::Sm).color(theme.accent))
        .child(div().min_w_0().truncate().child(title))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_new_tab_menu_offers_a_shell_a_harness_session_and_a_browser() {
        let labels: Vec<&str> = NEW_TAB_MENU.iter().map(|(_, label)| *label).collect();
        assert_eq!(
            labels,
            ["New Shell Tab", "New Harness Session", "New Browser Tab"]
        );
        let kinds: Vec<NewTabKind> = NEW_TAB_MENU.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(
            kinds,
            [NewTabKind::Shell, NewTabKind::Harness, NewTabKind::Browser]
        );
    }

    #[test]
    fn every_kind_of_pane_has_its_own_icon() {
        let kinds = [
            ProgramKind::Agent,
            ProgramKind::Shell,
            ProgramKind::Browser,
            ProgramKind::Editor,
            ProgramKind::Monitor,
            ProgramKind::Git,
            ProgramKind::App,
        ];
        let icons: std::collections::HashSet<IconName> = kinds.into_iter().map(kind_icon).collect();
        assert_eq!(icons.len(), kinds.len());
        assert_eq!(kind_icon(ProgramKind::Agent), IconName::Sparkles);
    }

    #[test]
    fn costs_read_as_money() {
        assert_eq!(format_cost(0), "$0.00");
        assert_eq!(format_cost(1_234_567), "$1.23");
        assert_eq!(format_cost(4_200), "$0.004");
    }

    #[test]
    fn this_process_has_no_foreground_child_or_a_named_one() {
        // A process with no children has nothing in its foreground.
        let none = foreground_program(std::process::id());
        assert!(none.is_none_or(|name| !name.is_empty()));
    }
}
