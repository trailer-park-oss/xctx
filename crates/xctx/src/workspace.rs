//! The main window's root view: a row of tabs over the focused tab's split panes, over the status bar, with the
//! command palette above all of it. Every pane runs a terminal; new panes and tabs start a login shell in the
//! working directory of the pane that had the focus.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    Action, Animation, AnimationExt, AnyElement, App, Bounds, Context, DragMoveEvent, Entity,
    FocusHandle, Focusable, FontWeight, IntoElement, ParentElement, Pixels, Render, SharedString,
    StyleRefinement, Styled, Subscription, Task, Window, WindowAppearance,
    WindowBackgroundAppearance, canvas, div, prelude::*, px,
};
use xctx_core::palette::{PaletteItem, PaletteKind};
use xctx_layout::{DropEdge, FocusDirection, PaneId, PaneKind, PaneTree, SplitAxis, SplitId};
use xctx_term::{TerminalConfig, TerminalLinkKind};
use xctx_term_view::{TerminalFont, TerminalTheme, TerminalView, TerminalViewEvent};
use xctx_ui::command_palette::{CommandPalette, PaletteEvent};
use xctx_ui::motion::{
    SPRING_BOUNCY, SPRING_SNAPPY, SpringAnimation, ease_out_expo, lerp_unclamped, spring_animation,
};
use xctx_ui::{
    BannerKind, Button, ButtonSize, ButtonVariant, DragPreview, DraggedPane, DraggedTab, Icon,
    IconName, IconSize, MotionSettings, PaneView, SplitView, StatusBanner, Theme, Tone, keycap,
    offset_px, opacity_for, window_drag_area,
};

use crate::browser::BrowserPane;
use crate::keymap::{
    ActivateTab, AskAgainTypedOmp, ClosePane, CloseTab, CloseWindow, FocusAddress, FocusDown,
    FocusLeft, FocusNext, FocusPrev, FocusRight, FocusUp, NewBrowserSplit, NewBrowserTab,
    NewOmpSplit, NewOmpSplitDown, NewOmpTab, NewOmpTerminalSplit, NewTab, NextTab, PrevTab, Quit,
    ReloadPage, ResizeDown, ResizeLeft, ResizeRight, ResizeUp, SplitDown, SplitRight,
    SwitchOmpView, TogglePalette, ToggleTranslucency, ToggleZoom, WORKSPACE_CONTEXT, key_chord,
    with_key_chord,
};
use crate::omp::OmpPane;
use crate::tabs::{self, BarTarget, TabId};
use crate::theme::{terminal_theme, theme_for};
use crate::ui_prefs::{UiPrefs, prefs_path};

/// What a new pane runs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PaneKindChoice {
    /// The login shell.
    Shell,
    /// An omp agent in xctx's native view.
    Omp,
    /// An omp agent in omp's own terminal UI.
    OmpTerminal,
    /// A browser, on this page (the start page when `None`).
    Browser(Option<String>),
}

/// How often the shown tab's shells are checked for the program in their foreground.
const FOREGROUND_CHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// How far one resize key press moves a divider, as a fraction of its split.
const RESIZE_STEP: f32 = 0.05;

/// What runs in a pane.
pub(crate) enum PaneBody {
    /// A terminal running a shell.
    Terminal(Entity<TerminalView>),
    /// An omp agent drawn natively.
    Omp(Box<OmpPane>),
    /// A web page.
    Browser(Box<BrowserPane>),
}

/// One pane of a tab.
pub(crate) struct Pane {
    pub(crate) body: PaneBody,
    /// The title the program set (OSC 0/2), if any.
    title: Option<String>,
    /// The working directory last read from the terminal (an omp pane's never changes), for the title when the
    /// program set none and for new panes split from this one.
    pub(crate) cwd: Option<PathBuf>,
    /// A terminal pane xctx started on omp's own terminal UI, which can switch to the native view.
    pub(crate) runs_omp: bool,
    /// The program in the foreground of its terminal when it is not the shell (such as `omp` typed at the
    /// prompt), as last checked.
    foreground: Option<String>,
    _subscription: Option<Subscription>,
}

impl Pane {
    /// A pane showing `body`, working in `cwd`.
    pub(crate) fn new(body: PaneBody, cwd: Option<PathBuf>) -> Self {
        Pane {
            body,
            title: None,
            cwd,
            runs_omp: false,
            foreground: None,
            _subscription: None,
        }
    }

    /// Whether omp's terminal UI runs in it: started so by xctx, or typed at its shell's prompt.
    pub(crate) fn shows_omp_terminal(&self) -> bool {
        self.runs_omp || self.foreground.as_deref() == Some("omp")
    }

    /// The icon it shows in its tab: what runs in it, with omp's terminal UI counted as omp.
    fn icon(&self) -> IconName {
        match &self.body {
            PaneBody::Omp(_) => IconName::Writer,
            PaneBody::Terminal(_) if self.shows_omp_terminal() => IconName::Writer,
            PaneBody::Browser(_) => IconName::Globe,
            PaneBody::Terminal(_) => IconName::Terminal,
        }
    }

    /// Stop handling its terminal's events, so the terminal can be stopped without its exit closing the pane.
    pub(crate) fn detach_events(&mut self) {
        self._subscription = None;
    }

    /// The terminal it runs, when it is a terminal pane.
    fn terminal(&self) -> Option<&Entity<TerminalView>> {
        match &self.body {
            PaneBody::Terminal(view) => Some(view),
            PaneBody::Omp(_) | PaneBody::Browser(_) => None,
        }
    }

    /// Its working directory now: read from the terminal's foreground process, else the last one known.
    fn current_cwd(&self, cx: &gpui::App) -> Option<PathBuf> {
        self.terminal()
            .and_then(|view| view.read(cx).session().working_directory())
            .or_else(|| self.cwd.clone())
    }

    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        match &self.body {
            PaneBody::Terminal(view) => view.focus_handle(cx),
            PaneBody::Omp(omp) => omp.view.focus_handle(cx),
            PaneBody::Browser(browser) => browser.focus.clone(),
        }
    }
}

/// What is being dragged over the tab strip: what the gap it opens shows, and the tab, if it is one.
#[derive(Debug, Clone, PartialEq)]
struct DragGhost {
    icon: IconName,
    title: SharedString,
    tab: Option<TabId>,
}

/// A tab: a tree of split panes, each running a terminal.
pub(crate) struct Tab<P = Pane> {
    /// Stable for the tab's life, so a tab is found after other tabs close or move.
    pub(crate) id: TabId,
    pub(crate) tree: PaneTree,
    pub(crate) panes: HashMap<PaneId, P>,
}

impl Tab {
    /// The pane with the focus.
    fn focused(&self) -> Option<&Pane> {
        self.panes.get(&self.tree.focused())
    }

    /// Its id, stable for its life.
    pub(crate) fn id(&self) -> TabId {
        self.id
    }

    /// Its panes, in layout order.
    pub(crate) fn pane_ids(&self) -> Vec<PaneId> {
        self.tree.panes()
    }

    /// What runs in pane `pane`.
    pub(crate) fn pane_body(&self, pane: PaneId) -> Option<&PaneBody> {
        self.panes.get(&pane).map(|pane| &pane.body)
    }

    /// What runs in each of its panes.
    pub(crate) fn pane_bodies(&self) -> impl Iterator<Item = &PaneBody> {
        self.panes.values().map(|pane| &pane.body)
    }

    /// The icon its tab shows: its focused pane's.
    fn icon(&self) -> IconName {
        self.focused().map_or(IconName::Terminal, Pane::icon)
    }

    /// The tab's title: its focused pane's.
    fn title(&self) -> String {
        self.focused()
            .map_or_else(|| "shell".to_owned(), pane_title)
    }
}

/// What a pane's header and its tab show: the program's title, else its working directory's name.
fn pane_title(pane: &Pane) -> String {
    if pane.runs_omp || matches!(pane.body, PaneBody::Omp(_)) {
        let dir = pane.cwd.as_deref().map(directory_label);
        return dir.map_or_else(|| "omp".to_owned(), |dir| format!("omp · {dir}"));
    }
    if let PaneBody::Browser(browser) = &pane.body {
        return browser.title();
    }
    if let Some(title) = pane.title.as_deref().filter(|t| !t.trim().is_empty()) {
        return title.to_owned();
    }
    pane.cwd
        .as_deref()
        .map_or_else(|| "shell".to_owned(), directory_label)
}

/// A short label for directory `path`: `~` for the home directory, else its last component.
fn directory_label(path: &Path) -> String {
    if home_dir().is_some_and(|home| home == path) {
        return "~".to_owned();
    }
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The root view of the main window.
pub(crate) struct Workspace {
    focus_handle: FocusHandle,
    tabs: Vec<Tab>,
    /// Index into `tabs` of the tab shown.
    active: usize,
    /// The next id for a tab or a pane; ids are never reused in a run.
    next_id: u64,
    /// The tab a dragged tab or pane is over in the tab bar, and what dropping there would do.
    tab_drop: Option<BarTarget>,
    /// Where each tab is laid out in the frame on screen, by id, for working out what a drag over the strip is on.
    tab_bounds: Rc<RefCell<HashMap<TabId, Bounds<Pixels>>>>,
    /// What is being dragged over the tab strip, for the gap it opens.
    drag_ghost: Option<DragGhost>,
    /// The tab being dragged, when the drag brought up a neighbouring tab so that its panes can take the drop;
    /// it is shown again if the drag ends without a drop.
    restore_tab: Option<TabId>,
    /// Shows the tab a drag has waited over, when it fires; dropped (cancelled) when the drag moves away.
    hover_switch: Option<(TabId, Task<()>)>,
    /// Why the last shell could not start, shown when there is no tab left to show.
    start_error: Option<String>,
    banner: Option<StatusBanner>,
    banner_generation: u64,
    banner_task: Option<Task<()>>,
    terminal_font: TerminalFont,
    terminal_theme: TerminalTheme,
    pub(crate) prefs: UiPrefs,
    /// The dialog asking where omp typed in a shell should run, while it is open.
    pub(crate) omp_choice: Option<crate::omp_choice::OmpChoice>,
    data_dir: Option<PathBuf>,
    palette: Entity<CommandPalette>,
    palette_open: bool,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The id prefix of the palette's tab items, `tab:<tab id>`; an action's item id is the action's name.
const TAB: &str = "tab:";

/// A command the palette offers: the action it dispatches, its title and the words it is also found by.
struct PaletteCommand {
    action: Box<dyn Action>,
    title: &'static str,
    keywords: &'static [&'static str],
}

impl PaletteCommand {
    fn new(action: impl Action, title: &'static str, keywords: &'static [&'static str]) -> Self {
        Self {
            action: Box::new(action),
            title,
            keywords,
        }
    }
}

impl Workspace {
    /// The workspace with one tab running a login shell in the home directory, drawn with the look `prefs` chose.
    pub(crate) fn new(
        prefs: UiPrefs,
        data_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = theme_for(window.appearance(), prefs.translucent);
        cx.set_global(theme);
        xctx_ui::sync_kit_theme(theme, window.appearance(), cx);
        let palette = cx.new(|cx| CommandPalette::new(window, cx));
        let subscriptions = vec![
            // Ambient motion (the loading sweep) pauses while the window is inactive; restart it on activation.
            xctx_ui::motion::notify_on_activation(window, cx),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.apply_theme(window.appearance(), cx);
            }),
            cx.subscribe_in(
                &palette,
                window,
                |this, _, event: &PaletteEvent, window, cx| match event {
                    PaletteEvent::Run(id) => this.run_palette_item(id, window, cx),
                    PaletteEvent::Dismissed => this.palette_closed(window, cx),
                },
            ),
        ];
        let mut workspace = Workspace {
            focus_handle: cx.focus_handle(),
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            tab_drop: None,
            tab_bounds: Rc::default(),
            drag_ghost: None,
            restore_tab: None,
            hover_switch: None,
            start_error: None,
            banner: None,
            banner_generation: 0,
            banner_task: None,
            terminal_font: TerminalFont::default(),
            terminal_theme: terminal_theme(&theme),
            prefs,
            data_dir,
            palette,
            palette_open: false,
            omp_choice: None,
            _subscriptions: subscriptions,
        };
        workspace.new_tab_in(home_dir(), window, cx);
        workspace.watch_foreground(window, cx);
        workspace
    }

    /// Once a second, see which program runs in front of each shell of the shown tab, so a pane where `omp` was
    /// typed offers its native view.
    /// When omp starts in front of a shell, [`Workspace::typed_omp_started`] decides what happens.
    fn watch_foreground(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(FOREGROUND_CHECK).await;
                let checked = this.update_in(cx, |this, window, cx| {
                    let Some(tab) = this.tabs.get_mut(this.active) else {
                        return;
                    };
                    let mut changed = false;
                    let mut omp_started = Vec::new();
                    for (id, pane) in &mut tab.panes {
                        let Some(view) = pane.terminal() else {
                            continue;
                        };
                        let now = view.read(cx).session().foreground_program();
                        if now != pane.foreground {
                            if now.as_deref() == Some("omp") && !pane.runs_omp {
                                omp_started.push(*id);
                            }
                            pane.foreground = now;
                            changed = true;
                        }
                    }
                    for pane in omp_started {
                        this.typed_omp_started(pane, window, cx);
                    }
                    if changed {
                        cx.notify();
                    }
                });
                if checked.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn fresh_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn tab_index(&self, tab_id: TabId) -> Option<usize> {
        tabs::index_of(&self.tabs, tab_id)
    }

    /// The position of the tab holding `pane` now, which may not be the tab it started in.
    fn locate(&self, pane: PaneId) -> Option<usize> {
        tabs::locate(&self.tabs, pane)
    }

    /// Every open tab, in order.
    pub(crate) fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub(crate) fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// The working directory of the focused pane of the shown tab, for a new pane or tab to start in.
    fn focused_cwd(&self, cx: &gpui::App) -> Option<PathBuf> {
        self.active_tab()?.focused()?.current_cwd(cx)
    }

    /// Pane `pane`, in whichever tab it is, if it is still open.
    pub(crate) fn pane(&self, pane: PaneId) -> Option<&Pane> {
        self.tabs.get(self.locate(pane)?)?.panes.get(&pane)
    }

    /// Pane `pane`, in whichever tab it is, if it is still open.
    pub(crate) fn pane_mut(&mut self, pane: PaneId) -> Option<&mut Pane> {
        let index = self.locate(pane)?;
        self.tabs[index].panes.get_mut(&pane)
    }

    /// Put `new` in place of pane `pane` (stopping what ran there), and give it the keys when it is the shown
    /// tab's focused pane.
    pub(crate) fn replace_pane(
        &mut self,
        pane: PaneId,
        new: Pane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.locate(pane) else {
            return;
        };
        let tab = &mut self.tabs[index];
        let focused = tab.tree.focused() == pane;
        tab.panes.insert(pane, new);
        if index == self.active && focused {
            self.focus_active_pane(window, cx);
        }
        cx.notify();
    }

    /// Open a browser on `url` beside the focused pane (in a new tab when there is none).
    pub(crate) fn split_browser_at(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = PaneKindChoice::Browser(Some(url));
        self.split_with(kind, SplitAxis::Horizontal, window, cx);
    }

    /// Start a login shell in `cwd` (the shell's default when `None` or not a directory) as pane `pane`. Shows the
    /// error and returns `None` when it cannot start.
    fn spawn_pane(
        &mut self,
        pane: PaneId,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Pane> {
        let config = TerminalConfig::login_shell();
        self.spawn_terminal(pane, config, cwd, false, window, cx)
    }

    /// omp's own terminal UI with `args` as pane `pane`, working in `cwd`.
    pub(crate) fn spawn_omp_terminal(
        &mut self,
        pane: PaneId,
        cwd: Option<PathBuf>,
        args: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Pane> {
        let (shell, shell_args) = crate::omp::terminal_command(args);
        let config = TerminalConfig::new(shell).args(shell_args);
        let cwd = cwd.or_else(home_dir);
        self.spawn_terminal(pane, config, cwd, true, window, cx)
    }

    /// Start `config` in `cwd` (its default when `None` or not a directory) as pane `pane`. Shows the error and
    /// returns `None` when it cannot start; with no tab open, the empty state says why too.
    fn spawn_terminal(
        &mut self,
        pane: PaneId,
        mut config: TerminalConfig,
        cwd: Option<PathBuf>,
        runs_omp: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Pane> {
        let cwd = cwd.filter(|dir| dir.is_dir());
        if let Some(dir) = &cwd {
            config = config.cwd(dir.clone());
        }
        let program = if runs_omp {
            "omp".to_owned()
        } else {
            config.program.clone()
        };
        let view = match TerminalView::spawn(
            config,
            self.terminal_font.clone(),
            self.terminal_theme,
            window,
            cx,
        ) {
            Ok(view) => view,
            Err(e) => {
                let message = format!("could not start {program}: {e}");
                if self.tabs.is_empty() {
                    self.start_error = Some(message.clone());
                }
                self.error(message, cx);
                return None;
            }
        };
        let subscription = cx.subscribe_in(
            &view,
            window,
            move |this, _, event: &TerminalViewEvent, window, cx| {
                this.on_terminal_event(pane, event, window, cx);
            },
        );
        Some(Pane {
            body: PaneBody::Terminal(view),
            title: None,
            cwd,
            runs_omp,
            foreground: None,
            _subscription: Some(subscription),
        })
    }

    /// Open a new tab with a shell in `cwd` after the shown one, and show it.
    fn new_tab_in(&mut self, cwd: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        self.new_tab_of(PaneKindChoice::Shell, cwd, window, cx);
    }

    /// Open a new tab with a pane of `kind` in `cwd` after the shown one, and show it.
    fn new_tab_of(
        &mut self,
        kind: PaneKindChoice,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = TabId(self.fresh_id());
        let pane_id = PaneId(self.fresh_id());
        let Some(pane) = self.spawn_kind(kind, pane_id, cwd, window, cx) else {
            return;
        };
        let tab = Tab {
            id: tab_id,
            tree: PaneTree::new(pane_id),
            panes: HashMap::from([(pane_id, pane)]),
        };
        let index = if self.tabs.is_empty() {
            0
        } else {
            self.active + 1
        };
        self.tabs.insert(index, tab);
        self.active = index;
        self.start_error = None;
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Start a pane of `kind` as pane `pane` in `cwd`.
    fn spawn_kind(
        &mut self,
        kind: PaneKindChoice,
        pane: PaneId,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Pane> {
        match kind {
            PaneKindChoice::Shell => self.spawn_pane(pane, cwd, window, cx),
            PaneKindChoice::Omp => {
                let cwd = cwd
                    .filter(|dir| dir.is_dir())
                    .or_else(home_dir)
                    .unwrap_or_else(|| PathBuf::from("/"));
                Some(self.spawn_omp(pane, cwd, Vec::new(), window, cx))
            }
            PaneKindChoice::OmpTerminal => self.spawn_omp_terminal(pane, cwd, &[], window, cx),
            PaneKindChoice::Browser(url) => self.spawn_browser(pane, url, window, cx),
        }
    }

    /// The directory a new pane starts in: the focused pane's, else the home directory.
    fn new_pane_cwd(&self, cx: &gpui::App) -> Option<PathBuf> {
        self.focused_cwd(cx).or_else(home_dir)
    }

    /// The shown tab's focused pane, when it is a browser.
    fn focused_browser(&self) -> Option<PaneId> {
        let tab = self.active_tab()?;
        let pane = tab.tree.focused();
        matches!(tab.pane_body(pane)?, PaneBody::Browser(_)).then_some(pane)
    }

    /// ⌘L: edit the focused browser's address. Elsewhere the key goes on to the pane.
    fn focus_focused_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.focused_browser() {
            Some(pane) => self.focus_address(pane, window, cx),
            None => cx.propagate(),
        }
    }

    /// ⌘R: reload the focused browser's page. Elsewhere the key goes on to the pane.
    fn reload_focused_page(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self.focused_browser() else {
            cx.propagate();
            return;
        };
        if let Some(Pane {
            body: PaneBody::Browser(browser),
            ..
        }) = self.pane(pane)
        {
            browser.view.reload();
        }
    }

    /// ⌘⇧T: a new tab with an omp agent in the focused pane's directory.
    fn new_omp_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.new_pane_cwd(cx);
        self.new_tab_of(PaneKindChoice::Omp, cwd, window, cx);
    }

    /// ⌘T: a new tab in the focused pane's directory.
    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.new_pane_cwd(cx);
        self.new_tab_in(cwd, window, cx);
    }

    /// Show tab `tab_id`, if it is still open.
    fn show_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tab_index(tab_id) {
            self.show_index(index, window, cx);
        }
    }

    /// Show the tab at `index` in the strip, if there is one.
    fn show_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.active = index;
        self.refresh_cwds(cx);
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Show the tab `step` places after (or, negative, before) the shown one, wrapping around.
    fn cycle_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.tabs.len() as isize;
        if len == 0 {
            return;
        }
        let index = (self.active as isize + step).rem_euclid(len) as usize;
        self.show_index(index, window, cx);
    }

    /// Put every pane of tab `source` beside pane `target` of tab `dest`, on `edge` of it, and show `dest`. The
    /// source tab is gone afterwards; its terminals and pages keep running.
    fn merge_tab(
        &mut self,
        source: TabId,
        dest: TabId,
        target: PaneId,
        edge: DropEdge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let merged = tabs::merge(&mut self.tabs, source, dest, target, edge);
        if merged.is_ok() {
            self.restore_tab = None;
        }
        self.show_after_move(merged, window, cx);
    }

    /// Show tab `moved`'s position after a merge or a pane move, or say why it did not happen. A drop on the tab
    /// the dragged thing is already in is not a failure, only nothing to do.
    fn show_after_move(
        &mut self,
        moved: Result<usize, tabs::MergeError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match moved {
            Ok(index) => {
                self.active = index;
                self.focus_active_pane(window, cx);
                cx.notify();
            }
            Err(tabs::MergeError::SameTab) => {}
            Err(error) => self.error(format!("cannot move it: {error}"), cx),
        }
    }

    /// A tab was dropped on the tab strip: into the gap it opened, or onto the tab it was over, joining that
    /// tab's layout beside its focused pane.
    fn drop_tab_on_bar(&mut self, source: TabId, window: &mut Window, cx: &mut Context<Self>) {
        match self.tab_drop.take() {
            Some(BarTarget::Slot(slot)) => {
                tabs::move_tab_to_slot(&mut self.tabs, &mut self.active, source, slot);
                // A reordered tab is shown again in its new place, even if the drag brought up its neighbour.
                if self.restore_tab.take().is_some() {
                    self.show_tab(source, window, cx);
                }
                cx.notify();
            }
            Some(BarTarget::Join(dest)) => {
                let Some(target) = self
                    .tab_index(dest)
                    .map(|index| self.tabs[index].tree.focused())
                else {
                    return;
                };
                self.merge_tab(source, dest, target, DropEdge::Right, window, cx);
            }
            None => {}
        }
    }

    /// A pane was dropped on the tab strip: into the gap it opened, where it becomes a tab of its own, or onto the
    /// tab it was over, which it joins beside that tab's focused pane.
    fn drop_pane_on_bar(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        match self.tab_drop.take() {
            Some(BarTarget::Slot(slot)) => {
                let new_id = TabId(self.fresh_id());
                let moved = tabs::detach_pane(&mut self.tabs, &mut self.active, pane, new_id, slot);
                self.show_after_move(moved, window, cx);
            }
            Some(BarTarget::Join(dest)) => {
                let Some(target) = self
                    .tab_index(dest)
                    .map(|index| self.tabs[index].tree.focused())
                else {
                    return;
                };
                let moved = tabs::move_pane(&mut self.tabs, pane, dest, target, DropEdge::Right);
                self.show_after_move(moved, window, cx);
            }
            None => {}
        }
    }

    /// The pointer moved over the tab strip with something dragged: `hit` is what it is over (`None` in a gap,
    /// which keeps the target; `Some(None)` off the strip or on a target that would change nothing). Shows the
    /// target, and a drag that waits over a tab that is not shown brings it up after a moment, so the dragged
    /// thing can then be dropped on that tab's panes.
    fn note_bar_drag(
        &mut self,
        hit: Option<Option<BarTarget>>,
        ghost: DragGhost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A tab cannot be dropped on its own panes, so dragging the shown tab brings up its neighbour (the one to
        // its left, or to its right for the first tab) at once: its panes are then ready to take the tab.
        if let Some(dragged) = ghost.tab
            && self.restore_tab.is_none()
            && self.tabs.len() > 1
            && self.active_tab().map(Tab::id) == Some(dragged)
        {
            let neighbour = if self.active > 0 {
                self.active - 1
            } else {
                self.active + 1
            };
            self.restore_tab = Some(dragged);
            self.show_index(neighbour, window, cx);
        }
        let next = hit.unwrap_or(self.tab_drop);
        if next != self.tab_drop || self.drag_ghost.as_ref() != Some(&ghost) {
            self.tab_drop = next;
            self.drag_ghost = Some(ghost);
            cx.notify();
        }
        let shown = self.active_tab().map(Tab::id);
        let waiting = match next {
            Some(BarTarget::Join(tab)) if Some(tab) != shown => Some(tab),
            _ => None,
        };
        if self.hover_switch.as_ref().map(|(tab, _)| *tab) == waiting {
            return;
        }
        self.hover_switch = waiting.map(|tab| {
            let task = cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(HOVER_SWITCH_DELAY).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.tab_drop == Some(BarTarget::Join(tab)) && cx.has_active_drag() {
                        this.show_tab(tab, window, cx);
                    }
                });
            });
            (tab, task)
        });
    }

    /// Where the pointer at `x` lands on the tab strip for a drag of tab `tab` or pane `pane`, from where the tabs
    /// were drawn: see [`Workspace::note_bar_drag`] for the two levels of `None`.
    fn bar_hit(
        &self,
        x: f32,
        tab: Option<TabId>,
        pane: Option<PaneId>,
    ) -> Option<Option<BarTarget>> {
        let bounds = self.tab_bounds.borrow();
        let spans: Vec<(TabId, f32, f32)> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let b = bounds.get(&tab.id)?;
                Some((tab.id, f32::from(b.origin.x), f32::from(b.size.width)))
            })
            .collect();
        drop(bounds);
        let hit = tabs::bar_target(&spans, x)?;
        let useful = match hit {
            BarTarget::Join(dest) => {
                Some(dest) != tab && pane.is_none_or(|pane| !self.pane_is_in_tab(pane, dest))
            }
            BarTarget::Slot(slot) => {
                let lone_pane_tab = pane.and_then(|pane| {
                    self.tabs
                        .iter()
                        .find(|t| t.tree.contains(pane) && t.tree.panes().len() == 1)
                        .map(|t| t.id)
                });
                let moving_tab = tab.or(lone_pane_tab);
                !moving_tab.is_some_and(|id| tabs::slot_keeps_tab(&self.tabs, id, slot))
            }
        };
        Some(useful.then_some(hit))
    }

    /// Whether `pane` is in tab `tab_id`, which a pane cannot be dropped on.
    fn pane_is_in_tab(&self, pane: PaneId, tab_id: TabId) -> bool {
        self.tab_index(tab_id)
            .is_some_and(|index| self.tabs[index].tree.contains(pane))
    }

    /// Close tab `tab_id` and stop its terminals; closing the last tab closes the window.
    fn close_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tab_index(tab_id) else {
            return;
        };
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            window.remove_window();
            return;
        }
        if index < self.active || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Close `pane`, stopping its terminal; the last pane of a tab closes the tab.
    pub(crate) fn close_pane_in(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.locate(pane) else {
            return;
        };
        let tab = &mut self.tabs[index];
        if tab.tree.panes().len() <= 1 {
            let tab_id = tab.id;
            self.close_tab(tab_id, window, cx);
            return;
        }
        if tab.tree.close(pane).is_ok() {
            tab.panes.remove(&pane);
        }
        if index == self.active {
            self.focus_active_pane(window, cx);
        }
        cx.notify();
    }

    fn close_focused_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.active_tab().map(|tab| tab.tree.focused()) {
            self.close_pane_in(pane, window, cx);
        }
    }

    /// Close the shown tab.
    fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.active_tab().map(Tab::id) {
            self.close_tab(tab_id, window, cx);
        }
    }

    /// Split the focused pane along `axis` with a new shell in its directory.
    fn split(&mut self, axis: SplitAxis, window: &mut Window, cx: &mut Context<Self>) {
        self.split_with(PaneKindChoice::Shell, axis, window, cx);
    }

    /// Split the focused pane along `axis` with a new pane of `kind` in its directory.
    fn split_with(
        &mut self,
        kind: PaneKindChoice,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab() else {
            let cwd = self.new_pane_cwd(cx);
            self.new_tab_of(kind, cwd, window, cx);
            return;
        };
        let target = tab.tree.focused();
        let cwd = self.new_pane_cwd(cx);
        let pane_id = PaneId(self.fresh_id());
        let Some(pane) = self.spawn_kind(kind, pane_id, cwd, window, cx) else {
            return;
        };
        let tab = &mut self.tabs[self.active];
        match tab.tree.split(target, axis, pane_id, 0.5) {
            Ok(_) => {
                tab.panes.insert(pane_id, pane);
            }
            Err(e) => self.error(format!("cannot split the pane: {e}"), cx),
        }
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Run `change` on the shown tab's tree, then give the keys to its focused pane.
    fn change_tree(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut PaneTree),
    ) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        change(&mut tab.tree);
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    pub(crate) fn focus_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        self.change_tree(window, cx, |tree| {
            let _ = tree.focus(pane);
        });
    }

    fn resize_focused(
        &mut self,
        axis: SplitAxis,
        delta: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_tree(window, cx, |tree| {
            // A pane with no split along that axis has nothing to resize.
            let _ = tree.resize(tree.focused(), axis, delta * RESIZE_STEP);
        });
    }

    fn toggle_zoom_of(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        self.change_tree(window, cx, |tree| {
            let zoomed = tree.zoomed() == Some(pane);
            let _ = tree.set_zoom((!zoomed).then_some(pane));
        });
    }

    fn set_split_ratio(&mut self, split: SplitId, ratio: f32, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.active)
            && tab.tree.set_split_ratio(split, ratio).is_ok()
        {
            cx.notify();
        }
    }

    fn drop_pane(
        &mut self,
        pane: PaneId,
        target: PaneId,
        edge: DropEdge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if pane == target {
            return;
        }
        // A pane dragged from another tab, whose tab the pointer waited over until it showed: move it across.
        if let Some(tab) = self.active_tab()
            && !tab.tree.contains(pane)
        {
            let dest = tab.id;
            let moved = tabs::move_pane(&mut self.tabs, pane, dest, target, edge);
            self.show_after_move(moved, window, cx);
            return;
        }
        let mut failure = None;
        self.change_tree(window, cx, |tree| {
            failure = tree.drop_pane(pane, target, edge).err();
        });
        if let Some(e) = failure {
            self.error(format!("cannot move the pane: {e}"), cx);
        }
    }

    /// Give keyboard focus to the shown tab's focused terminal.
    fn focus_active_pane(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_tab().and_then(Tab::focused) {
            Some(pane) => pane.focus_handle(cx).focus(window, cx),
            None => self.focus_handle.focus(window, cx),
        }
    }

    /// Read the working directory of every pane of the shown tab again, for their titles.
    fn refresh_cwds(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        for pane in tab.panes.values_mut() {
            if let Some(cwd) = pane
                .terminal()
                .and_then(|view| view.read(cx).session().working_directory())
            {
                pane.cwd = Some(cwd);
            }
        }
    }

    fn on_terminal_event(
        &mut self,
        pane_id: PaneId,
        event: &TerminalViewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.locate(pane_id) else {
            return;
        };
        match event {
            TerminalViewEvent::TitleChanged(title) => {
                if let Some(pane) = self.tabs[index].panes.get_mut(&pane_id) {
                    pane.title = (!title.is_empty()).then(|| title.clone());
                }
            }
            // A shell that exits takes its pane with it, as in any terminal multiplexer. omp's terminal UI that
            // fails stays on screen, so its error can be read.
            TerminalViewEvent::Exited(code) => {
                let failed_omp = self.tabs[index]
                    .panes
                    .get(&pane_id)
                    .is_some_and(|pane| pane.runs_omp)
                    && *code != Some(0);
                if failed_omp {
                    let code = code.map_or_else(|| "a signal".to_owned(), |c| c.to_string());
                    let close = key_chord(&ClosePane, cx)
                        .map_or_else(String::new, |keys| format!(" with {keys}"));
                    self.error(format!("omp exited ({code}); close the pane{close}"), cx);
                } else {
                    self.close_pane_in(pane_id, window, cx);
                    return;
                }
            }
            TerminalViewEvent::Focused => {
                let tab = &mut self.tabs[index];
                if tab.tree.focused() != pane_id {
                    let _ = tab.tree.focus(pane_id);
                }
                if let Some(pane) = tab.panes.get_mut(&pane_id)
                    && let Some(cwd) = pane
                        .terminal()
                        .and_then(|view| view.read(cx).session().working_directory())
                {
                    pane.cwd = Some(cwd);
                }
            }
            TerminalViewEvent::OpenLink {
                target,
                kind,
                working_dir,
            } => {
                self.open_link(target, kind, working_dir.as_deref(), window, cx);
                return;
            }
            TerminalViewEvent::Bell => return,
        }
        cx.notify();
    }

    /// ⌘-click on a link in a terminal: open a web link in the tab's browser pane, and a path that exists with its default
    /// app (resolved against the terminal's directory).
    fn open_link(
        &mut self,
        target: &str,
        kind: &TerminalLinkKind,
        working_dir: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match kind {
            // Web links open in the tab's browser pane (one opens beside the terminal when there is none).
            TerminalLinkKind::Url | TerminalLinkKind::Osc8 => {
                if target.starts_with("http://") || target.starts_with("https://") {
                    self.open_in_browser(target, window, cx);
                }
            }
            TerminalLinkKind::Path { path, .. } => {
                let path = expand_home(path);
                let resolved = match working_dir {
                    Some(dir) if path.is_relative() => dir.join(&path),
                    _ => path,
                };
                self.open_path(resolved, cx);
            }
        }
    }

    /// Open the file or folder at `path` with its default app, in the background; a missing path or a failure is
    /// shown in the status bar.
    pub(crate) fn open_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let shown = path.display().to_string();
            let opened = executor
                .spawn(async move { open_with_default_app(&path) })
                .await;
            let _ = this.update(cx, |this, cx| match opened {
                Ok(()) => {}
                Err(OpenFailure::Missing) => this.info(format!("Not found: {shown}"), cx),
                Err(OpenFailure::Failed(e)) => {
                    this.error(format!("could not open {shown}: {e}"), cx)
                }
            });
        })
        .detach();
    }

    /// Set the theme for `appearance` (translucent or not, as chosen) and restyle every terminal.
    fn apply_theme(&mut self, appearance: WindowAppearance, cx: &mut Context<Self>) {
        let theme = theme_for(appearance, self.prefs.translucent);
        cx.set_global(theme);
        xctx_ui::sync_kit_theme(theme, appearance, cx);
        self.terminal_theme = terminal_theme(&theme);
        let terminal_theme = self.terminal_theme;
        for view in self
            .tabs
            .iter()
            .flat_map(|tab| tab.panes.values())
            .filter_map(Pane::terminal)
        {
            view.update(cx, |terminal, cx| terminal.set_theme(terminal_theme, cx));
        }
        cx.notify();
    }

    /// Make the window translucent or opaque again; the choice is kept for the next run.
    fn toggle_translucency(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs.translucent = !self.prefs.translucent;
        window.set_background_appearance(if self.prefs.translucent {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Opaque
        });
        self.apply_theme(window.appearance(), cx);
        self.save_prefs(cx);
    }

    /// Save the window preferences in the background; a failure is shown, the choice stays for this run.
    pub(crate) fn save_prefs(&self, cx: &mut Context<Self>) {
        let Some(dir) = self.data_dir.clone() else {
            return;
        };
        let prefs = self.prefs;
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .spawn(async move { prefs.save(&prefs_path(&dir)) })
                .await;
            if let Err(e) = result {
                let _ = this.update(cx, |this, cx| this.error(e, cx));
            }
        })
        .detach();
    }

    /// Show a message in the status bar; info messages clear themselves and never replace an error.
    fn set_banner(&mut self, banner: StatusBanner, cx: &mut Context<Self>) {
        if !banner_replaces(self.banner.as_ref(), &banner) {
            return;
        }
        self.banner_generation += 1;
        let generation = self.banner_generation;
        self.banner_task = banner.auto_clear_after().map(|delay| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |this, cx| {
                    if this.banner_generation == generation {
                        this.banner = None;
                        cx.notify();
                    }
                });
            })
        });
        self.banner = Some(banner);
        cx.notify();
    }

    pub(crate) fn info(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.set_banner(StatusBanner::info(message), cx);
    }

    pub(crate) fn error(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.set_banner(StatusBanner::error(message), cx);
    }

    fn dismiss_banner(&mut self, cx: &mut Context<Self>) {
        self.banner = None;
        self.banner_task = None;
        cx.notify();
    }

    /// ⌘K: open the command palette, or close it.
    fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            self.palette
                .update(cx, |palette, cx| palette.close(window, cx));
            self.palette_closed(window, cx);
            return;
        }
        let items = self.palette_items(cx);
        self.palette_open = true;
        self.palette
            .update(cx, |palette, cx| palette.open(items, window, cx));
        cx.notify();
    }

    fn palette_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = false;
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// The commands the palette offers, in the order it lists them.
    fn palette_commands(&self) -> Vec<PaletteCommand> {
        const OMP: &[&str] = &["agent", "ai", "omp", "oh-my-pi", "split"];
        let mut commands = vec![
            PaletteCommand::new(NewTab, "New tab", &["shell", "terminal"]),
            PaletteCommand::new(NewOmpSplit, "New omp agent beside this pane", OMP),
            PaletteCommand::new(NewOmpSplitDown, "New omp agent below this pane", OMP),
            PaletteCommand::new(
                NewOmpTerminalSplit,
                "New omp agent in its terminal UI beside this pane",
                &["agent", "ai", "omp", "oh-my-pi", "tui", "terminal"],
            ),
            PaletteCommand::new(
                SwitchOmpView,
                "Switch omp between native view and terminal UI",
                &["agent", "omp", "tui", "terminal", "native"],
            ),
            PaletteCommand::new(
                FocusAddress,
                "Go to address bar",
                &["browser", "url", "web"],
            ),
            PaletteCommand::new(ReloadPage, "Reload page", &["browser", "refresh"]),
            PaletteCommand::new(
                NewOmpTab,
                "New omp agent tab",
                &["agent", "ai", "omp", "oh-my-pi"],
            ),
            PaletteCommand::new(
                NewBrowserSplit,
                "New browser beside this pane",
                &["web", "browser", "page", "url", "localhost", "split"],
            ),
            PaletteCommand::new(
                NewBrowserTab,
                "New browser tab",
                &["web", "browser", "page", "url", "localhost"],
            ),
            PaletteCommand::new(CloseTab, "Close tab", &[]),
            PaletteCommand::new(NextTab, "Next tab", &[]),
            PaletteCommand::new(PrevTab, "Previous tab", &[]),
            PaletteCommand::new(
                SplitRight,
                "Split pane right",
                &["shell", "terminal", "vertical"],
            ),
            PaletteCommand::new(
                SplitDown,
                "Split pane down",
                &["shell", "terminal", "horizontal"],
            ),
            PaletteCommand::new(ClosePane, "Close pane", &[]),
            PaletteCommand::new(ToggleZoom, "Zoom pane", &["maximize", "focus"]),
            PaletteCommand::new(FocusNext, "Focus next pane", &[]),
            PaletteCommand::new(FocusPrev, "Focus previous pane", &[]),
            PaletteCommand::new(
                ToggleTranslucency,
                if self.prefs.translucent {
                    "Make window opaque"
                } else {
                    "Make window translucent"
                },
                &["blur", "transparent", "vibrancy", "appearance"],
            ),
        ];
        if let Some(choice) = self.prefs.typed_omp {
            commands.push(PaletteCommand::new(
                AskAgainTypedOmp,
                match choice {
                    crate::omp_choice::TypedOmp::Native => {
                        "Ask again where omp typed in a shell opens (now: native view)"
                    }
                    crate::omp_choice::TypedOmp::Terminal => {
                        "Ask again where omp typed in a shell opens (now: terminal UI)"
                    }
                },
                &["omp", "native", "terminal", "remember", "choice", "reset"],
            ));
        }
        commands.push(PaletteCommand::new(Quit, "Quit xctx", &["exit"]));
        commands
    }

    /// Everything the palette offers: the commands with the keys bound to them, and every tab.
    fn palette_items(&self, cx: &App) -> Vec<PaletteItem> {
        let mut items: Vec<PaletteItem> = self
            .palette_commands()
            .into_iter()
            .map(|command| {
                let item =
                    PaletteItem::new(command.action.name(), PaletteKind::Action, command.title)
                        .with_keywords(command.keywords.iter().copied());
                match key_chord(command.action.as_ref(), cx) {
                    Some(keys) => item.with_key_chord(keys),
                    None => item,
                }
            })
            .collect();
        for (index, tab) in self.tabs.iter().enumerate() {
            let mut item =
                PaletteItem::new(format!("{TAB}{}", tab.id), PaletteKind::Tab, tab.title())
                    .with_subtitle(format!(
                        "tab {} · {} panes",
                        index + 1,
                        tab.tree.panes().len()
                    ));
            if let Some(keys) = key_chord(&ActivateTab(index), cx) {
                item = item.with_key_chord(keys);
            }
            items.push(item);
        }
        items
    }

    /// Run the palette item `id`: show its tab, or dispatch its action to the pane the keys went back to, as if
    /// its key had been pressed there.
    fn run_palette_item(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_closed(window, cx);
        if let Some(tab_id) = id.strip_prefix(TAB).and_then(|id| id.parse().ok()) {
            self.show_tab(TabId(tab_id), window, cx);
            return;
        }
        if let Some(command) = self
            .palette_commands()
            .into_iter()
            .find(|command| command.action.name() == id)
        {
            window.dispatch_action(command.action, cx);
        }
    }

    /// The title bar row: room for the traffic lights, the tabs, a new tab button and the palette pill. Its empty
    /// parts move the window.
    fn render_tab_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let reduced = MotionSettings::is_reduced(cx);
        // Only while something is being dragged: a left-over from a drag that ended elsewhere shows nothing.
        let drop = cx.has_active_drag().then_some(self.tab_drop).flatten();
        let ghost = cx
            .has_active_drag()
            .then(|| self.drag_ghost.clone())
            .flatten();
        // Filled again as the tabs drawn in this frame are laid out; tabs that closed or merged leave nothing.
        self.tab_bounds.borrow_mut().clear();
        let tabs =
            self.tabs
                .iter()
                .enumerate()
                .map(|(index, tab)| {
                    let active = index == self.active;
                    let tab_id = tab.id;
                    let joining = drop == Some(BarTarget::Join(tab_id));
                    let lifted = ghost
                        .as_ref()
                        .is_some_and(|ghost| ghost.tab == Some(tab_id));
                    let tab_bounds = self.tab_bounds.clone();
                    let pane_count = tab.tree.panes().len();
                    let hover = theme.hover;
                    let (accent, accent_wash) = (theme.accent, theme.accent.alpha(0.16));
                    let close_button = Button::new(("tab-close", tab_id.0), "")
                        .icon(IconName::Close)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Compact)
                        .tooltip(with_key_chord("Close tab", &CloseTab, cx))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(tab_id, window, cx);
                        }));
                    // Inactive tabs show their close button only while the pointer is over the tab; the button stays
                    // clickable, and the pointer is always over the tab when it is clicked.
                    let close_slot = div().flex_none().child(close_button).when(!active, |slot| {
                        slot.opacity(0.0)
                            .group_hover("tab", |style| style.opacity(1.0))
                    });
                    let element = div()
                        .id(("tab", tab_id.0))
                        .debug_selector(move || format!("tab-{index}"))
                        .group("tab")
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(Theme::SPACE_1)
                        .h(px(28.0))
                        .min_w(px(96.0))
                        .max_w(px(220.0))
                        .pl(Theme::SPACE_2)
                        .pr(Theme::SPACE_1)
                        .rounded(Theme::RADIUS_MD)
                        .cursor_pointer()
                        .occlude()
                        .text_size(Theme::TEXT_SM)
                        .when(active, |tab| {
                            tab.bg(theme.raised)
                                .border_1()
                                .border_color(theme.border)
                                .text_color(theme.text)
                                .font_weight(FontWeight::MEDIUM)
                        })
                        .when(!active, |tab| {
                            tab.text_color(theme.text_muted)
                                .hover(move |style| style.bg(hover))
                        })
                        .child(Icon::new(tab.icon()).size(IconSize::Xs).color(if active {
                            theme.accent
                        } else {
                            theme.text_subtle
                        }))
                        .child(div().flex_1().min_w_0().truncate().child(tab.title()))
                        .children(key_chord(&ActivateTab(index), cx).map(|keys| {
                            div().flex_none().text_color(theme.text_subtle).child(keys)
                        }))
                        .child(close_slot)
                        .when(active, |el| {
                            el.child(tab_indicator(tab_id, theme.accent, reduced))
                        })
                        .when(joining, |el| {
                            el.bg(accent_wash)
                                .border_1()
                                .border_color(accent)
                                .shadow(vec![Theme::glow(accent.alpha(0.35), 1.0)])
                        })
                        // The tab being dragged leaves a dashed outline where it was.
                        .when(lifted, |el| {
                            el.bg(gpui::transparent_black())
                                .border_1()
                                .border_dashed()
                                .border_color(theme.border_strong)
                                .text_color(theme.text_subtle)
                        })
                        .on_drag(
                            DraggedTab {
                                id: tab_id.0,
                                title: tab.title().into(),
                                icon: tab.icon(),
                                detail: if pane_count == 1 {
                                    SharedString::from("Tab · 1 pane")
                                } else {
                                    format!("Tab · {pane_count} panes").into()
                                },
                            },
                            |tab, _, _, cx| {
                                cx.new(|_| {
                                    DragPreview::new(tab.icon, tab.title.clone())
                                        .detail(tab.detail.clone())
                                })
                            },
                        )
                        // Each tab records where it is laid out in this frame, before any drag event reads it, so the
                        // strip judges the pointer against where the tabs really are now (after a gap opened or the
                        // tabs moved), not where a previous event saw them.
                        .child(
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
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show_tab(tab_id, window, cx);
                        }));
                    if reduced {
                        element.into_any_element()
                    } else {
                        // Keyed by the tab's stable id, so only a tab that was not drawn last frame plays it.
                        element
                            .with_animation(
                                ("tab-enter", tab_id.0),
                                spring_animation(SPRING_BOUNCY),
                                |el, delta| {
                                    el.opacity(opacity_for(delta.min(1.0)))
                                        .left(offset_px(TAB_ENTER_OFFSET_PX, delta))
                                },
                            )
                            .into_any_element()
                    }
                })
                .collect::<Vec<_>>();
        let mut tabs = tabs;
        if let (Some(BarTarget::Slot(slot)), Some(ghost)) = (drop, ghost.as_ref()) {
            tabs.insert(slot.min(tabs.len()), tab_gap(slot, ghost, &theme, reduced));
        }
        let hover = theme.hover;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(Theme::SPACE_1)
            .w_full()
            .h(Theme::TITLE_BAR_HEIGHT)
            .pl(Theme::TRAFFIC_LIGHT_INSET)
            .pr(Theme::SPACE_2)
            .border_b_1()
            .border_color(theme.border_subtle)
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
            .on_drop(cx.listener(|this, dragged: &DraggedTab, window, cx| {
                this.drop_tab_on_bar(TabId(dragged.id), window, cx)
            }))
            .on_drop(cx.listener(|this, dragged: &DraggedPane, window, cx| {
                this.drop_pane_on_bar(dragged.pane, window, cx)
            }))
            .child(
                div()
                    .id("tab-strip")
                    .flex()
                    .min_w_0()
                    .flex_shrink_1()
                    .h_full()
                    .items_center()
                    .gap(Theme::SPACE_1)
                    .overflow_hidden()
                    .children(tabs),
            )
            .child(
                div().flex().flex_none().items_center().occlude().child(
                    Button::new("tab-new", "")
                        .icon(IconName::Plus)
                        .variant(ButtonVariant::Ghost)
                        .tooltip(with_key_chord("New tab", &NewTab, cx))
                        .selector("tab-new")
                        .on_click(cx.listener(|this, _, window, cx| this.new_tab(window, cx))),
                ),
            )
            .child(window_drag_area("title-drag"))
            .child(
                div()
                    .id("title-palette")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(Theme::SPACE_1)
                    .h(px(26.0))
                    .pl(Theme::SPACE_2)
                    .pr(Theme::SPACE_1)
                    .rounded(Theme::RADIUS_MD)
                    .border_1()
                    .border_color(theme.border_subtle)
                    .cursor_pointer()
                    .occlude()
                    .hover(move |style| style.bg(hover))
                    .child(
                        Icon::new(IconName::Search)
                            .size(IconSize::Xs)
                            .color(theme.text_subtle),
                    )
                    .child(
                        div()
                            .text_size(Theme::TEXT_SM)
                            .text_color(theme.text_subtle)
                            .child("Commands"),
                    )
                    .children(key_chord(&TogglePalette, cx).map(|keys| keycap(keys, &theme)))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_palette(window, cx))),
            )
            .into_any_element()
    }

    /// The split view of the shown tab's panes.
    fn render_split(&self, tab: &Tab, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let panes = tab
            .tree
            .panes()
            .into_iter()
            .filter_map(|id| {
                let pane = tab.panes.get(&id)?;
                Some(match &pane.body {
                    PaneBody::Terminal(view) => {
                        // Cached: the terminal redraws when it notifies (its output, its theme), not every time
                        // the workspace does.
                        let content = div()
                            .size_full()
                            .pl(Theme::SPACE_2)
                            .pt(Theme::SPACE_1)
                            .child(view.clone().cached(StyleRefinement::default().size_full()));
                        let view = PaneView::new(id, pane_title(pane), content);
                        if pane.shows_omp_terminal() {
                            view.kind(PaneKind::Agent)
                                .accessories(self.omp_switch_button(
                                    id,
                                    IconName::Writer,
                                    "Native view",
                                    "Open this session in xctx's native omp view",
                                    cx,
                                ))
                        } else {
                            view.kind(PaneKind::Shell)
                        }
                    }
                    PaneBody::Omp(omp) => {
                        PaneView::new(id, pane_title(pane), self.render_omp(omp, cx))
                            .kind(PaneKind::Agent)
                            .accessories(self.omp_switch_button(
                                id,
                                IconName::Terminal,
                                "Terminal UI",
                                "Open this session in omp's own terminal UI",
                                cx,
                            ))
                    }
                    PaneBody::Browser(browser) => PaneView::new(
                        id,
                        pane_title(pane),
                        // The page draws over everything, so it stays hidden while the palette is open.
                        self.render_browser(
                            browser,
                            !self.palette_open && !self.omp_choice_open(),
                            window,
                            cx,
                        ),
                    )
                    .kind(PaneKind::Browser)
                    .icon(IconName::Globe)
                    .header(self.browser_header(id, browser, window, cx)),
                })
            })
            .collect();
        let entity = cx.entity().downgrade();
        let tab_id = tab.id;
        // A header button's handler: run `run` on the workspace with the button's pane.
        let on_pane = |run: fn(&mut Self, PaneId, &mut Window, &mut Context<Self>)| {
            let entity = entity.clone();
            move |pane: PaneId, window: &mut Window, cx: &mut App| {
                let _ = entity.update(cx, |this, cx| run(this, pane, window, cx));
            }
        };
        let (on_focus, on_zoom, on_close) = (
            on_pane(Self::focus_pane),
            on_pane(Self::toggle_zoom_of),
            on_pane(Self::close_pane_in),
        );
        let (on_resize, on_drop) = (entity.clone(), entity.clone());
        SplitView::new(
            SharedString::from(format!("split-{tab_id}")),
            &tab.tree,
            panes,
        )
        .on_focus(on_focus)
        .on_zoom(on_zoom)
        .on_close(on_close)
        .on_resize(move |split, ratio, _, cx| {
            let _ = on_resize.update(cx, |this, cx| this.set_split_ratio(split, ratio, cx));
        })
        .on_drop_pane(move |pane, target, edge, window, cx| {
            let _ = on_drop.update(cx, |this, cx| {
                this.drop_pane(pane, target, edge, window, cx)
            });
        })
        .on_drop_tab(tab_id.0, move |dragged, target, edge, window, cx| {
            let _ = entity.update(cx, |this, cx| {
                this.merge_tab(TabId(dragged.id), tab_id, target, edge, window, cx)
            });
        })
        .into_any_element()
    }

    /// What shows when no shell could start.
    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let reduced = MotionSettings::is_reduced(cx);
        let element = div()
            .id("workspace-empty")
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap(Theme::SPACE_3)
            .text_color(theme.text_muted)
            .child(
                self.start_error
                    .clone()
                    .unwrap_or_else(|| "No terminal is open".to_owned()),
            )
            .child(
                Button::new("empty-new-tab", "New tab")
                    .icon(IconName::Plus)
                    .on_click(cx.listener(|this, _, window, cx| this.new_tab(window, cx))),
            );
        if reduced {
            element.into_any_element()
        } else {
            element
                .with_animation(
                    "workspace-empty-enter",
                    Animation::new(EMPTY_FADE_DURATION).with_easing(ease_out_expo),
                    |el, delta| el.opacity(opacity_for(delta)),
                )
                .into_any_element()
        }
    }

    /// The header button of an omp pane that moves its session between the native view and omp's terminal UI.
    fn omp_switch_button(
        &self,
        pane: PaneId,
        icon: IconName,
        label: &'static str,
        tooltip: &'static str,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(("omp-switch", pane.0), label)
            .icon(icon)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Compact)
            .tooltip(tooltip)
            .on_click(
                cx.listener(move |this, _, window, cx| this.switch_omp_view(pane, window, cx)),
            )
    }

    /// The message showing, as a pill floating over the bottom-right of the panes; errors stay until dismissed.
    fn render_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let banner = self.banner.clone()?;
        let theme = Theme::of(cx);
        let error = banner.kind == BannerKind::Error;
        let colors = theme.tone(if error { Tone::Danger } else { Tone::Accent });
        let reduced = MotionSettings::is_reduced(cx);
        let generation = self.banner_generation;
        let pill = div()
            .id(("banner", generation))
            .absolute()
            .right(Theme::SPACE_3)
            .bottom(Theme::SPACE_3)
            .max_w(px(560.0))
            .flex()
            .items_center()
            .gap(Theme::SPACE_2)
            .pl(Theme::SPACE_3)
            .pr(Theme::SPACE_1)
            .py(Theme::SPACE_1)
            .rounded(Theme::RADIUS_FULL)
            .border_1()
            .border_color(colors.border)
            .bg(theme.raised)
            .shadow_md()
            .text_size(Theme::TEXT_SM)
            .text_color(if error { theme.danger } else { theme.text })
            .occlude()
            .child(
                Icon::new(if error {
                    IconName::Error
                } else {
                    IconName::Check
                })
                .size(IconSize::Xs)
                .color(colors.fg),
            )
            .child(div().min_w_0().truncate().child(banner.message))
            .child(
                Button::new("banner-dismiss", "")
                    .icon(IconName::Close)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(|this, _, _, cx| this.dismiss_banner(cx))),
            );
        if reduced {
            return Some(pill.into_any_element());
        }
        // Keyed by the banner generation, so every new message rises in, while redraws of the same one do not.
        Some(
            pill.with_animation(
                ("banner-enter", generation),
                spring_animation(SPRING_BOUNCY),
                |el, delta| {
                    el.opacity(opacity_for((delta * 2.0).min(1.0)))
                        .bottom(Theme::SPACE_3 - offset_px(BANNER_RISE_PX, delta))
                },
            )
            .into_any_element(),
        )
    }
}

/// How far, in pixels, the banner rises into place; the bouncy spring overshoots it.
const BANNER_RISE_PX: f32 = 28.0;

/// How far, in pixels, a newly opened tab starts to the left of its place; the bouncy spring overshoots past it.
const TAB_ENTER_OFFSET_PX: f32 = -18.0;

/// Horizontal inset of each end of the active tab's underline once it has settled.
const TAB_INDICATOR_INSET_PX: f32 = 8.0;
/// Where each end of the underline starts as it grows outwards from the middle of the tab.
const TAB_INDICATOR_START_INSET_PX: f32 = 28.0;

/// The empty state's fade-in.
const EMPTY_FADE_DURATION: std::time::Duration = std::time::Duration::from_millis(360);

/// How long a dragged tab or pane waits over a tab before that tab is shown.
const HOVER_SWITCH_DELAY: std::time::Duration = std::time::Duration::from_millis(550);

/// How wide the gap a drag opens in the tab strip grows.
const TAB_GAP_WIDTH_PX: f32 = 132.0;

/// The gap a drag opens in the tab strip where the dragged tab or pane would land, showing what it is. Keyed by the
/// gap's position, so a gap that moves grows again in its new place while the tabs beside it slide over.
fn tab_gap(slot: usize, ghost: &DragGhost, theme: &Theme, reduced: bool) -> AnyElement {
    let gap = div()
        .id(("tab-gap", slot))
        .flex()
        .flex_none()
        .items_center()
        .gap(Theme::SPACE_1)
        .h(px(28.0))
        .px(Theme::SPACE_2)
        .overflow_hidden()
        .rounded(Theme::RADIUS_MD)
        .border_1()
        .border_dashed()
        .border_color(theme.accent)
        .bg(theme.accent.alpha(0.12))
        .text_size(Theme::TEXT_SM)
        .text_color(theme.accent)
        .child(Icon::new(ghost.icon).size(IconSize::Xs).color(theme.accent))
        .child(div().min_w_0().truncate().child(ghost.title.clone()));
    let width = px(TAB_GAP_WIDTH_PX);
    if reduced {
        return gap.w(width).into_any_element();
    }
    gap.with_spring(
        ("tab-gap-open", slot),
        SpringAnimation::new(SPRING_SNAPPY).to(width).from(px(0.0)),
        |gap, width| gap.w(width),
    )
    .into_any_element()
}

/// The accent underline of the active tab. Keyed by the tab id and only drawn while the tab is active, so its
/// element state is dropped when another tab takes over and it grows in again each time this tab becomes active.
fn tab_indicator(tab_id: TabId, accent: gpui::Hsla, reduced: bool) -> AnyElement {
    let bar = div()
        .id(("tab-indicator", tab_id.0))
        .absolute()
        .bottom(px(1.0))
        .left(px(TAB_INDICATOR_INSET_PX))
        .right(px(TAB_INDICATOR_INSET_PX))
        .h(px(2.0))
        .rounded(Theme::RADIUS_FULL)
        .bg(accent);
    if reduced {
        return bar.into_any_element();
    }
    bar.with_animation(
        ("tab-indicator-enter", tab_id.0),
        spring_animation(SPRING_SNAPPY),
        |el, delta| {
            let inset =
                px(
                    lerp_unclamped(TAB_INDICATOR_START_INSET_PX, TAB_INDICATOR_INSET_PX, delta)
                        .max(0.0),
                );
            el.opacity(opacity_for(delta.min(1.0)))
                .left(inset)
                .right(inset)
        },
    )
    .into_any_element()
}

/// Run `action` on the workspace with the window, for an `on_action` listener.
macro_rules! listen {
    ($cx:expr, $action:ty, |$this:ident, $window:ident, $cx2:ident| $body:expr) => {
        $cx.listener(|$this, _: &$action, $window, $cx2| $body)
    };
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.tab_drop = None;
            self.hover_switch = None;
            self.drag_ghost = None;
            // The drag that brought up a neighbouring tab ended without a drop: show the dragged tab again.
            if let Some(dragged) = self.restore_tab.take()
                && let Some(index) = self.tab_index(dragged)
            {
                self.active = index;
                self.focus_active_pane(window, cx);
            }
        }
        let theme = Theme::of(cx);
        let body = match self.active_tab() {
            Some(tab) => self.render_split(tab, window, cx),
            None => self.render_empty(cx),
        };
        div()
            .key_context(WORKSPACE_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(listen!(cx, Quit, |_this, _w, cx| cx.quit()))
            .on_action(listen!(cx, CloseWindow, |_this, window, _cx| window.remove_window()))
            .on_action(listen!(cx, ClosePane, |this, window, cx| this
                .close_focused_pane(window, cx)))
            .on_action(listen!(cx, NewTab, |this, window, cx| this.new_tab(window, cx)))
            .on_action(listen!(cx, FocusAddress, |this, window, cx| this
                .focus_focused_address(window, cx)))
            .on_action(listen!(cx, ReloadPage, |this, _w, cx| this.reload_focused_page(cx)))
            .on_action(listen!(cx, NewOmpTerminalSplit, |this, window, cx| this
                .split_with(
                    PaneKindChoice::OmpTerminal,
                    SplitAxis::Horizontal,
                    window,
                    cx
                )))
            .on_action(listen!(cx, NewBrowserSplit, |this, window, cx| this
                .split_with(
                    PaneKindChoice::Browser(None),
                    SplitAxis::Horizontal,
                    window,
                    cx
                )))
            .on_action(listen!(cx, NewOmpTab, |this, window, cx| this
                .new_omp_tab(window, cx)))
            .on_action(listen!(cx, NewOmpSplit, |this, window, cx| this
                .split_with(
                    PaneKindChoice::Omp,
                    SplitAxis::Horizontal,
                    window,
                    cx
                )))
            .on_action(listen!(cx, CloseTab, |this, window, cx| this
                .close_active_tab(window, cx)))
            .on_action(listen!(cx, NextTab, |this, window, cx| this
                .cycle_tab(1, window, cx)))
            .on_action(listen!(cx, PrevTab, |this, window, cx| this
                .cycle_tab(-1, window, cx)))
            .on_action(cx.listener(|this, action: &ActivateTab, window, cx| {
                this.show_index(action.0, window, cx)
            }))
            .on_action(listen!(cx, SplitRight, |this, window, cx| this.split(
                SplitAxis::Horizontal,
                window,
                cx
            )))
            .on_action(listen!(cx, SplitDown, |this, window, cx| this.split(
                SplitAxis::Vertical,
                window,
                cx
            )))
            .on_action(listen!(cx, FocusLeft, |this, window, cx| this.change_tree(
                window,
                cx,
                |tree| {
                    tree.move_focus(FocusDirection::Left);
                }
            )))
            .on_action(listen!(cx, FocusRight, |this, window, cx| this
                .change_tree(window, cx, |tree| {
                    tree.move_focus(FocusDirection::Right);
                })))
            .on_action(listen!(cx, FocusUp, |this, window, cx| this.change_tree(
                window,
                cx,
                |tree| {
                    tree.move_focus(FocusDirection::Up);
                }
            )))
            .on_action(listen!(cx, FocusDown, |this, window, cx| this.change_tree(
                window,
                cx,
                |tree| {
                    tree.move_focus(FocusDirection::Down);
                }
            )))
            .on_action(listen!(cx, FocusNext, |this, window, cx| this.change_tree(
                window,
                cx,
                |tree| {
                    tree.focus_next();
                }
            )))
            .on_action(listen!(cx, FocusPrev, |this, window, cx| this.change_tree(
                window,
                cx,
                |tree| {
                    tree.focus_prev();
                }
            )))
            .on_action(listen!(cx, ResizeLeft, |this, window, cx| this
                .resize_focused(SplitAxis::Horizontal, -1.0, window, cx)))
            .on_action(listen!(cx, ResizeRight, |this, window, cx| this
                .resize_focused(SplitAxis::Horizontal, 1.0, window, cx)))
            .on_action(listen!(cx, ResizeUp, |this, window, cx| this
                .resize_focused(SplitAxis::Vertical, -1.0, window, cx)))
            .on_action(listen!(cx, ResizeDown, |this, window, cx| this
                .resize_focused(SplitAxis::Vertical, 1.0, window, cx)))
            .on_action(listen!(cx, ToggleZoom, |this, window, cx| this
                .change_tree(window, cx, |tree| {
                    tree.toggle_zoom();
                })))
            .on_action(listen!(cx, TogglePalette, |this, window, cx| this
                .toggle_palette(window, cx)))
            .on_action(listen!(cx, ToggleTranslucency, |this, window, cx| this
                .toggle_translucency(window, cx)))
            .on_action(listen!(cx, NewOmpSplitDown, |this, window, cx| this
                .split_with(PaneKindChoice::Omp, SplitAxis::Vertical, window, cx)))
            .on_action(listen!(cx, SwitchOmpView, |this, window, cx| {
                if let Some(pane) = this.active_tab().map(|tab| tab.tree.focused()) {
                    this.switch_omp_view(pane, window, cx);
                }
            }))
            .on_action(listen!(cx, NewBrowserTab, |this, window, cx| this
                .new_tab_of(PaneKindChoice::Browser(None), None, window, cx)))
            .on_action(listen!(cx, AskAgainTypedOmp, |this, _w, cx| this
                .forget_typed_omp(cx)))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.chrome)
            .text_color(theme.text)
            .text_size(Theme::TEXT_MD)
            .child(self.render_tab_bar(cx))
            // Edge to edge: the panes take everything under the tab row.
            .child(div().flex_1().min_h_0().child(body))
            .children(self.render_banner(cx))
            .children(self.render_omp_choice(cx))
            .child(self.palette.clone())
            // Last, so it runs after every browser pane placed its page this frame: hide the pages none placed.
            .child(self.browser_frame_end())
    }
}

/// The user's home directory, from `$HOME`; `None` when it is not set.
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// Why a path could not be opened with its default app.
enum OpenFailure {
    /// Nothing is at the path.
    Missing,
    /// `open` could not run or refused, with why.
    Failed(String),
}

/// Open `path` with its default app through `open`. Blocks until `open` returns: run it off the UI thread.
fn open_with_default_app(path: &Path) -> Result<(), OpenFailure> {
    if !path.exists() {
        return Err(OpenFailure::Missing);
    }
    let output = std::process::Command::new("/usr/bin/open")
        .arg("--")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| OpenFailure::Failed(e.to_string()))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let reason = stderr
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map_or_else(
            || format!("open {}", output.status),
            |line| line.trim().to_owned(),
        );
    Err(OpenFailure::Failed(reason))
}

/// `path` with a leading `~/` (or a bare `~`) replaced by the home directory.
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix('~'), home_dir()) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(path),
    }
}

/// Whether `new` may replace the banner showing, `current`: anything replaces nothing or an info message, but only
/// another error replaces an error, so an error stays until the user dismisses it.
fn banner_replaces(current: Option<&StatusBanner>, new: &StatusBanner) -> bool {
    !(new.kind == BannerKind::Info && current.is_some_and(|b| b.kind == BannerKind::Error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_info_banner_does_not_replace_an_error() {
        let info = StatusBanner::info("copied");
        let error = StatusBanner::error("could not start zsh");
        assert!(banner_replaces(None, &info));
        assert!(banner_replaces(Some(&info), &error));
        assert!(banner_replaces(Some(&error), &error));
        assert!(!banner_replaces(Some(&error), &info));
    }

    #[test]
    fn directories_are_labelled_by_their_last_component() {
        assert_eq!(directory_label(Path::new("/usr/local/bin")), "bin");
        assert_eq!(directory_label(Path::new("/")), "/");
    }

    #[test]
    fn a_leading_tilde_expands_to_home() {
        let Some(home) = home_dir() else {
            return;
        };
        assert_eq!(expand_home("~/notes.md"), home.join("notes.md"));
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home("~bob/x"), PathBuf::from("~bob/x"));
        assert_eq!(expand_home("src/main.rs"), PathBuf::from("src/main.rs"));
    }
}
