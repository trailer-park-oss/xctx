//! The main window's root view: a row of tabs over the focused tab's split panes, over the status bar, with the
//! command palette above all of it. Every pane runs a terminal; new panes and tabs start a login shell in the
//! working directory of the pane that had the focus.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    Action, Animation, AnimationExt, AnyElement, App, Bounds, Context, DragMoveEvent, Entity,
    FocusHandle, Focusable, FontWeight, IntoElement, MouseButton, ParentElement, Pixels, Render,
    SharedString, StyleRefinement, Styled, Subscription, Task, Window, WindowAppearance,
    WindowBackgroundAppearance, canvas, div, prelude::*, px,
};
use xctx_core::palette::{PaletteItem, PaletteKind};
use xctx_layout::{DropEdge, FocusDirection, PaneId, PaneKind, PaneTree, SplitAxis, SplitId};
use xctx_term::{TerminalConfig, TerminalLinkKind};
use xctx_term_view::{PreviewTarget, TerminalFont, TerminalTheme, TerminalView, TerminalViewEvent};
use xctx_ui::command_palette::{CommandPalette, PaletteEvent};
use xctx_ui::components::Tooltip;
use xctx_ui::gpui_component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use xctx_ui::motion::{
    SPRING_BOUNCY, SPRING_SNAPPY, SpringAnimation, ease_out_expo, spring_animation,
};
use xctx_ui::{
    BannerKind, Button, ButtonSize, ButtonVariant, DragPreview, DraggedPane, DraggedTab, Icon,
    IconName, IconSize, MotionSettings, PaneView, SplitView, StatusBanner, Theme, Tone, offset_px,
    opacity_for, window_drag_area,
};

use crate::browser::BrowserPane;
use crate::keymap::{
    ActivateTab, CloseDeckPeek, ClosePane, CloseTab, CloseWindow, DeckCycleNext, DeckCyclePrev,
    FocusAddress, FocusDown, FocusLeft, FocusNext, FocusPrev, FocusRight, FocusUp,
    ImportBrowserData, InstallTools, NewBrowserSplit, NewBrowserTab, NewHypomnemaTab, NewTab,
    NextTab, PeekDeckCard, PinDeckCard, PrevTab, Quit, ReloadPage, ResizeDown, ResizeLeft,
    ResizeRight, ResizeUp, SplitDown, SplitRight, ToggleDonePile, TogglePalette,
    ToggleTranslucency, ToggleZoom, WORKSPACE_CONTEXT, key_chord,
};
use crate::tabs::{self, BarTarget, TabId};
use crate::theme::{terminal_theme, theme_for};
use crate::ui_prefs::{UiPrefs, prefs_path};

/// The title bar: live tabs, the breadcrumb, the buttons and the tab hover card.
#[path = "title_bar.rs"]
mod title_bar;

/// The per-tab subagent Deck: state spines, hover fan, live attached peek sheet, drag-to-pin,
/// `needs-you` attention pop, and keyboard navigation.
#[path = "deck_ui.rs"]
mod deck_ui;

/// What a new pane runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PaneKindChoice {
    /// The login shell.
    Shell,
    /// A browser, on this page (the start page when `None`).
    Browser(Option<String>),
    /// A command from the app's bundled `shell/bin`, run in the login shell. The pane closes when it exits.
    Script(&'static str),
    /// Like [`PaneKindChoice::Script`], for a command built at run time.
    Command(String),
}

/// The share of a split a new preview pane takes, beside the pane whose link was clicked.
const PREVIEW_SHARE: f32 = 0.45;

/// What a preview pane runs for `target`: a pager on a text file (the bundled `bat`, else `less`) with the line
/// highlighted and in view, a browser on an image's `file://` URL, a listing of a folder, or a pager on a card's
/// body written to a temporary file.
fn preview_kind(target: &PreviewTarget) -> std::io::Result<PaneKindChoice> {
    Ok(match target {
        PreviewTarget::Text { path, line } => {
            PaneKindChoice::Command(pager_command(&path.to_string_lossy(), *line, None))
        }
        PreviewTarget::Image { path } => PaneKindChoice::Browser(Some(file_url(path))),
        PreviewTarget::Directory { path } => {
            let path = shell_single_quote(&path.to_string_lossy());
            PaneKindChoice::Command(format!("{{ CLICOLOR_FORCE=1 ls -laG {path}; }} | less -R"))
        }
        PreviewTarget::Card {
            id,
            title,
            body,
            diff,
        } => {
            let dir = std::env::temp_dir().join("xctx-preview");
            std::fs::create_dir_all(&dir)?;
            let safe: String = id
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            let file = dir.join(format!(
                "card-{safe}.{}",
                if *diff { "diff" } else { "txt" }
            ));
            std::fs::write(&file, body)?;
            let language = if *diff { "diff" } else { "txt" };
            PaneKindChoice::Command(pager_command(
                &file.to_string_lossy(),
                None,
                Some((language, title)),
            ))
        }
    })
}

/// A shell command paging `path` with line numbers: `bat` when it is on the PATH (the app bundles it), else
/// `less -N`. With `line`, that line is highlighted (bat) and the pager opens a third of the way above it.
/// `card` gives the language and the header's name for a card's body.
fn pager_command(path: &str, line: Option<usize>, card: Option<(&str, &str)>) -> String {
    let quoted = shell_single_quote(path);
    let mut bat = String::from("bat --paging=always --style=numbers,header");
    let mut less = String::from("less -N");
    if let Some(n) = line {
        // bat's header is one line above the file's first.
        bat.push_str(&format!(
            " --highlight-line {n} --pager {}",
            shell_single_quote(&format!("less -R -j.3 +{}g", n + 1))
        ));
        less.push_str(&format!(" -j.3 +{n}g"));
    }
    if let Some((language, name)) = card {
        bat.push_str(&format!(
            " -l {language} --file-name {}",
            shell_single_quote(name)
        ));
        less.insert_str(0, "LESS=-R ");
    }
    format!("if command -v bat >/dev/null 2>&1; then {bat} -- {quoted}; else {less} {quoted}; fi")
}

/// `path` as a `file://` URL, its bytes outside the unreserved set and `/` percent-encoded.
fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                url.push(byte as char)
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

/// The command a popped-out widgets pane runs: the harness's live view of the widget store in `dir`. If it fails,
/// the pane stays open until Enter so the error can be read.
fn widgets_watch_command(dir: &str) -> String {
    format!(
        "harness ui watch --dir {} || {{ printf '\\nharness ui watch exited with an error; press Enter to close.'; read _; }}",
        shell_single_quote(dir)
    )
}

/// `text` as one word for a POSIX shell: single-quoted, with each `'` written as `'\''`.
fn shell_single_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// What a Hypomnema pane runs in the login shell. If it fails, the pane stays open until Enter so the error can
/// be read; the shell closes the pane when it exits.
const HYPOMNEMA_COMMAND: &str =
    "hypomnema || { printf '\\nhypomnema exited with an error; press Enter to close.'; read _; }";

/// The script that installs Homebrew, if it is missing, and the tools in the bundled Brewfile. It waits for
/// Enter itself before it exits.
const SETUP_COMMAND: &str = "xctx-setup";

/// How often, at most, a terminal's working directory is read again while it prints, for its tab's name.
const CWD_RECHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// How far one resize key press moves a divider, as a fraction of its split.
const RESIZE_STEP: f32 = 0.05;

/// What runs in a pane.
pub(crate) enum PaneBody {
    /// A terminal running a shell.
    Terminal(Entity<TerminalView>),
    /// A web page.
    Browser(Box<BrowserPane>),
}

/// One pane of a tab.
pub(crate) struct Pane {
    pub(crate) body: PaneBody,
    /// The title the program set (OSC 0/2), if any.
    title: Option<String>,
    /// The working directory last read from the terminal, for the title when the program set none and for new
    /// panes split from this one.
    pub(crate) cwd: Option<PathBuf>,
    /// Whether the xctx harness is running in it, as its terminal last reported; the tab is named for it then.
    harness: bool,
    /// When `cwd` was last read from the terminal by the output watcher.
    cwd_checked: Option<std::time::Instant>,
    /// Whether it is its tab's preview pane, which file links clicked under the harness show in.
    pub(crate) preview: bool,
    /// Validated UUID of the subagent attached in this pane when pinned from a tab's Deck.
    pub(crate) pinned_agent_id: Option<String>,
    /// Display name of the pinned subagent, for the pane header and tab title.
    pub(crate) pinned_agent_name: Option<String>,
    /// What its tab's status dot and icon show: what it did in the background and what program runs in it.
    pub(crate) live: title_bar::PaneLive,
    _subscriptions: Vec<Subscription>,
}

impl Pane {
    /// A pane showing `body`, working in `cwd`.
    pub(crate) fn new(body: PaneBody, cwd: Option<PathBuf>) -> Self {
        Pane {
            body,
            title: None,
            cwd,
            harness: false,
            cwd_checked: None,
            preview: false,
            pinned_agent_id: None,
            pinned_agent_name: None,
            live: Default::default(),
            _subscriptions: Vec::new(),
        }
    }

    /// The icon it shows in its tab: what runs in it.
    fn icon(&self) -> IconName {
        title_bar::kind_icon(self.kind())
    }

    /// The terminal it runs, when it is a terminal pane.
    fn terminal(&self) -> Option<&Entity<TerminalView>> {
        match &self.body {
            PaneBody::Terminal(view) => Some(view),
            PaneBody::Browser(_) => None,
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

/// The menu a right click on tab `tab_id` opens.
fn tab_menu(
    menu: PopupMenu,
    workspace: gpui::WeakEntity<Workspace>,
    tab_id: TabId,
    only_tab: bool,
) -> PopupMenu {
    let run = |run: fn(&mut Workspace, TabId, &mut Window, &mut Context<Workspace>)| {
        let workspace = workspace.clone();
        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            let _ = workspace.update(cx, |this, cx| run(this, tab_id, window, cx));
        }
    };
    menu.item(
        PopupMenuItem::new("New Tab").on_click(run(|this, _, window, cx| this.new_tab(window, cx))),
    )
    .separator()
    .item(PopupMenuItem::new("Close Tab").on_click(run(Workspace::close_tab)))
    .item(
        PopupMenuItem::new("Close Other Tabs")
            .disabled(only_tab)
            .on_click(run(Workspace::close_other_tabs)),
    )
}

/// What a pane's header and its tab show: see [`tabs::terminal_title`]; a browser shows its page's title.
fn pane_title(pane: &Pane) -> String {
    if let PaneBody::Browser(browser) = &pane.body {
        return browser.title();
    }
    if let Some(name) = &pane.pinned_agent_name {
        return format!("agent · {name}");
    }
    tabs::program_title(
        pane.title.as_deref(),
        pane.live.program(),
        pane.harness,
        pane.cwd.as_deref(),
        home_dir().as_deref(),
    )
}

/// A short label for directory `path`: `~` for the home directory, else its last component.
#[cfg(test)]
fn directory_label(path: &Path) -> String {
    tabs::directory_label(path, home_dir().as_deref())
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
    data_dir: Option<PathBuf>,
    /// The control socket programs in the terminals reach the app through (`XCTX_CONTROL`), when it opened.
    control_path: Option<PathBuf>,
    /// The browser pages the coding agent opened and may drive.
    pub(crate) agent_pages: crate::agent_browser::AgentPages,
    palette: Entity<CommandPalette>,
    palette_open: bool,
    /// The title bar's own state: its scroll, the hover card, closing tabs and the git status it shows.
    title_bar: title_bar::TitleBarState,
    /// The per-tab subagent Deck UI state: fan, live attached peek sheet, needs-you pop and keyboard cycling.
    deck: deck_ui::DeckUiState,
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
        let (control_path, control_requests) = match crate::control::start() {
            Ok((path, requests)) => (Some(path), Some(requests)),
            Err(e) => {
                eprintln!("xctx: the control socket could not open: {e}");
                (None, None)
            }
        };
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
            control_path,
            agent_pages: Default::default(),
            palette,
            palette_open: false,
            title_bar: Default::default(),
            deck: Default::default(),
            _subscriptions: subscriptions,
        };
        // Put the bundled agent skills (Hypomnema) into the coding agents installed on this Mac.
        if let (Some(bundled), Some(home)) = (xctx_shell::bundled_dir(), home_dir())
            && let Err(e) = xctx_shell::install_skills(&bundled, &home)
        {
            workspace.error(format!("agent skills: {e}"), cx);
        }
        if let Some(mut requests) = control_requests {
            cx.spawn_in(window, async move |this, cx| {
                while let Some(request) = futures::StreamExt::next(&mut requests).await {
                    let handled = this.update_in(cx, |this, window, cx| {
                        this.handle_control(request, window, cx)
                    });
                    if handled.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        workspace.offer_tools(cx);
        workspace.start_title_bar(cx);
        workspace.new_tab_in(home_dir(), window, cx);
        workspace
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
    pub(crate) fn locate(&self, pane: PaneId) -> Option<usize> {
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
        let config = self.shell_config(cx);
        self.spawn_terminal(pane, config, cwd, window, cx)
    }

    /// The login shell, set up to load the app's plugins (`plugins.yml`) instead of the user's own zsh files. If the
    /// setup cannot be made, say why and return the plain shell.
    fn shell_config(&mut self, cx: &mut Context<Self>) -> TerminalConfig {
        // The shell sends Tab completions to the terminal view, which shows them in its own popup.
        let mut config = TerminalConfig::login_shell().env("XCTX_NATIVE_COMPLETION", "1");
        // Programs in the terminal reach the app (to drive the browser pane) through this socket, and anything
        // that wants to show a web page opens it there.
        if let Some(path) = &self.control_path {
            config = config
                .env("XCTX_CONTROL", path.to_string_lossy())
                .env("BROWSER", "harness browser open");
        }
        let setup = xctx_core::store::data_dir()
            .map_err(|e| e.to_string())
            .and_then(|dir| {
                xctx_shell::prepare(&dir, xctx_shell::bundled_dir().as_deref())
                    .map_err(|e| e.to_string())
            });
        match setup {
            Ok(zdotdir) => config = config.env("ZDOTDIR", zdotdir.to_string_lossy()),
            Err(message) => self.error(format!("shell plugins: {message}"), cx),
        }
        config
    }

    /// Open a tab that installs Homebrew, if it is missing, and the recommended tools.
    fn install_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_banner(cx);
        self.new_tab_of(PaneKindChoice::Script(SETUP_COMMAND), None, window, cx);
    }

    /// Once, on the first launch where a tool in the bundled Brewfile is missing (or Homebrew is), offer to install
    /// them. Later launches stay quiet; the command palette still has the command.
    fn offer_tools(&mut self, cx: &mut Context<Self>) {
        let (Some(dir), Some(bundled)) = (self.data_dir.clone(), xctx_shell::bundled_dir()) else {
            return;
        };
        let offered = dir.join("tools-offered");
        if offered.exists() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let missing = cx
                .background_executor()
                .spawn(async move {
                    xctx_shell::tools_missing(xctx_shell::brew_path().as_deref(), &bundled)
                })
                .await;
            if !missing {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                let _ = std::fs::create_dir_all(&dir);
                let _ = xctx_core::store::write_atomic(&offered, b"");
                this.set_banner(
                    StatusBanner::offer(
                        "Some recommended terminal tools are not installed.",
                        "Install",
                    ),
                    cx,
                );
            });
        })
        .detach();
    }

    /// Start `command` (see [`PaneKindChoice::Script`]) as pane `pane`. Shows the error and returns `None` when it
    /// cannot start.
    fn spawn_script(
        &mut self,
        pane: PaneId,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Pane> {
        let config = self.shell_config(cx).args(["-l", "-c", command]);
        self.spawn_terminal(pane, config, None, window, cx)
    }

    /// Start `config` in `cwd` (its default when `None` or not a directory) as pane `pane`. Shows the error and
    /// returns `None` when it cannot start; with no tab open, the empty state says why too.
    fn spawn_terminal(
        &mut self,
        pane: PaneId,
        mut config: TerminalConfig,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Pane> {
        let cwd = cwd.filter(|dir| dir.is_dir());
        if let Some(dir) = &cwd {
            config = config.cwd(dir.clone());
        }
        let program = config.program.clone();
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
        Some(self.wrap_terminal_pane(pane, view, cwd, None, window, cx))
    }

    /// Wraps a live [`TerminalView`] into a [`Pane`] with all workspace subscriptions and
    /// observers (reused by both fresh terminal spawns and pinned Deck agents).
    fn wrap_terminal_pane(
        &mut self,
        pane: PaneId,
        view: Entity<TerminalView>,
        cwd: Option<PathBuf>,
        pinned_agent: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Pane {
        let subscription = cx.subscribe_in(
            &view,
            window,
            move |this, _, event: &TerminalViewEvent, window, cx| {
                this.on_terminal_event(pane, event, window, cx);
            },
        );
        // The harness reports itself by notifying the view, not with an event: watch for it starting and stopping
        // (a cheap check on each notify) so the tab and header can be named for it.
        // The working directory is read again at most every `CWD_RECHECK` of output, so a tab follows `cd`.
        let observer = cx.observe(&view, move |this, view, cx| {
            let running = view.read(cx).harness_running();
            let Some(pane) = this.pane_mut(pane) else {
                return;
            };
            let now = std::time::Instant::now();
            let recheck = pane
                .cwd_checked
                .is_none_or(|checked| now.duration_since(checked) >= CWD_RECHECK);
            if pane.harness == running && !recheck {
                return;
            }
            let mut changed = pane.harness != running;
            pane.harness = running;
            if recheck || changed {
                pane.cwd_checked = Some(now);
                if let Some(cwd) = view.read(cx).session().working_directory()
                    && pane.cwd.as_ref() != Some(&cwd)
                {
                    pane.cwd = Some(cwd);
                    changed = true;
                }
            }
            if changed {
                cx.notify();
            }
        });
        // Each change to the terminal is a look at what it did, for its tab's status dot and Deck.
        let activity = cx.observe(&view, move |this, _, cx| this.observe_activity(pane, cx));
        let (pinned_agent_id, pinned_agent_name) = match pinned_agent {
            Some((id, name)) => (Some(id), Some(name)),
            None => (None, None),
        };
        Pane {
            body: PaneBody::Terminal(view),
            title: None,
            cwd,
            harness: false,
            cwd_checked: None,
            preview: false,
            pinned_agent_id,
            pinned_agent_name,
            live: Default::default(),
            _subscriptions: vec![subscription, observer, activity],
        }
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
            PaneKindChoice::Browser(url) => self.spawn_browser(pane, url, window, cx),
            PaneKindChoice::Script(command) => self.spawn_script(pane, command, window, cx),
            PaneKindChoice::Command(command) => self.spawn_script(pane, &command, window, cx),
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

    /// ⌘T: a new tab in the focused pane's directory.
    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.new_pane_cwd(cx);
        self.new_tab_in(cwd, window, cx);
    }

    /// Show tab `tab_id`, if it is still open.
    pub(crate) fn show_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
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
        self.note_tab_closing(index);
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            window.remove_window();
            return;
        }
        if index < self.active || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.reconcile_deck(window, cx);
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Close every tab but `tab_id`, and show it.
    fn close_other_tabs(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_index(tab_id).is_none() {
            return;
        }
        self.tabs.retain(|tab| tab.id == tab_id);
        self.active = 0;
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
        self.reconcile_deck(window, cx);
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
    pub(crate) fn split_with(
        &mut self,
        kind: PaneKindChoice,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PaneId> {
        self.split_with_ratio(kind, axis, 0.5, window, cx)
    }

    /// Like [`Workspace::split_with`], with the focused pane keeping `ratio` of the space.
    pub(crate) fn split_with_ratio(
        &mut self,
        kind: PaneKindChoice,
        axis: SplitAxis,
        ratio: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PaneId> {
        let Some(tab) = self.active_tab() else {
            let cwd = self.new_pane_cwd(cx);
            self.new_tab_of(kind, cwd, window, cx);
            return None;
        };
        let target = tab.tree.focused();
        let cwd = self.new_pane_cwd(cx);
        let pane_id = PaneId(self.fresh_id());
        let pane = self.spawn_kind(kind, pane_id, cwd, window, cx)?;
        let tab = &mut self.tabs[self.active];
        let split = tab.tree.split(target, axis, pane_id, ratio);
        match &split {
            Ok(_) => {
                tab.panes.insert(pane_id, pane);
            }
            Err(e) => self.error(format!("cannot split the pane: {e}"), cx),
        }
        self.focus_active_pane(window, cx);
        cx.notify();
        split.ok().map(|_| pane_id)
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
            // A shell that exits takes its pane with it, as in any terminal multiplexer.
            TerminalViewEvent::Exited(_) => {
                self.close_pane_in(pane_id, window, cx);
                return;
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
            TerminalViewEvent::OpenWidgets { dir } => {
                self.open_widgets_pane(index, pane_id, dir, window, cx);
                return;
            }
            TerminalViewEvent::OpenPreview { target } => {
                self.open_preview(index, pane_id, target, window, cx);
                return;
            }
            TerminalViewEvent::Bell => {
                self.note_bell(pane_id, cx);
                return;
            }
        }
        cx.notify();
    }

    /// Pop a terminal's harness widgets out: split its pane side by side with one running `harness ui watch` on
    /// the widget store in `dir`, and focus it.
    fn open_widgets_pane(
        &mut self,
        tab_index: usize,
        pane_id: PaneId,
        dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dir.is_empty() {
            self.error(
                "the harness did not say where its widgets are kept".to_owned(),
                cx,
            );
            return;
        }
        // The click went to the widget card, not the terminal, so the pane may not have the focus yet: split the
        // pane that was clicked.
        self.active = tab_index;
        let _ = self.tabs[tab_index].tree.focus(pane_id);
        let kind = PaneKindChoice::Command(widgets_watch_command(dir));
        self.split_with(kind, SplitAxis::Horizontal, window, cx);
    }

    /// Show `target` in the preview pane of tab `tab_index`: the one it already has, made to show it, or a new
    /// one split beside `pane_id` with [`PREVIEW_SHARE`] of the space. Text files and card bodies page in a
    /// terminal, images open in a browser on their `file://` URL.
    fn open_preview(
        &mut self,
        tab_index: usize,
        pane_id: PaneId,
        target: &PreviewTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = match preview_kind(target) {
            Ok(kind) => kind,
            Err(e) => {
                self.error(format!("could not open the preview: {e}"), cx);
                return;
            }
        };
        self.active = tab_index;
        let tab = &self.tabs[tab_index];
        let existing = tab
            .pane_ids()
            .into_iter()
            .find(|id| *id != pane_id && tab.panes.get(id).is_some_and(|p| p.preview));
        let Some(preview) = existing else {
            let _ = self.tabs[tab_index].tree.focus(pane_id);
            if let Some(new) =
                self.split_with_ratio(kind, SplitAxis::Horizontal, 1.0 - PREVIEW_SHARE, window, cx)
                && let Some(pane) = self.pane_mut(new)
            {
                pane.preview = true;
            }
            return;
        };
        // A browser preview navigates to the next image; anything else gets a new body in the same place.
        if let PaneKindChoice::Browser(Some(url)) = &kind
            && matches!(
                self.pane(preview).map(|p| &p.body),
                Some(PaneBody::Browser(_))
            )
        {
            self.browser_go(preview, url, cx);
            self.focus_pane(preview, window, cx);
            return;
        }
        let cwd = self.pane(pane_id).and_then(|p| p.cwd.clone());
        let Some(mut pane) = self.spawn_kind(kind, preview, cwd, window, cx) else {
            return;
        };
        pane.preview = true;
        self.tabs[tab_index].panes.insert(preview, pane);
        self.focus_pane(preview, window, cx);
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
        if let Some(view) = self.deck.peek_view() {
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
        vec![
            PaletteCommand::new(NewTab, "New tab", &["shell", "terminal"]),
            PaletteCommand::new(
                FocusAddress,
                "Go to address bar",
                &["browser", "url", "web"],
            ),
            PaletteCommand::new(ReloadPage, "Reload page", &["browser", "refresh"]),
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
            PaletteCommand::new(
                NewHypomnemaTab,
                "Search agent history (Hypomnema)",
                &[
                    "hypomnema",
                    "history",
                    "sessions",
                    "standup",
                    "resume",
                    "agent",
                ],
            ),
            PaletteCommand::new(
                InstallTools,
                "Install recommended tools (Homebrew)",
                &[
                    "brew",
                    "homebrew",
                    "setup",
                    "zoxide",
                    "fzf",
                    "starship",
                    "dependencies",
                ],
            ),
            PaletteCommand::new(
                ImportBrowserData,
                "Import cookies from other browsers",
                &[
                    "import", "login", "sign in", "session", "chrome", "safari", "firefox", "arc",
                    "brave", "edge", "browser",
                ],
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
                DeckCycleNext,
                "Cycle subagent Deck",
                &["agent", "subagent", "deck", "peek"],
            ),
            PaletteCommand::new(
                ToggleDonePile,
                "Toggle Deck done pile",
                &["agent", "subagent", "deck", "finished", "done"],
            ),
            PaletteCommand::new(
                PinDeckCard,
                "Pin subagent as split",
                &["agent", "subagent", "deck", "split"],
            ),
            PaletteCommand::new(
                CloseDeckPeek,
                "Close subagent peek sheet",
                &["agent", "subagent", "deck", "dismiss"],
            ),
            PaletteCommand::new(
                ToggleTranslucency,
                if self.prefs.translucent {
                    "Make window opaque"
                } else {
                    "Make window translucent"
                },
                &["blur", "transparent", "vibrancy", "appearance"],
            ),
            PaletteCommand::new(Quit, "Quit xctx", &["exit"]),
        ]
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
                        PaneView::new(id, pane_title(pane), content).kind(PaneKind::Shell)
                    }
                    PaneBody::Browser(browser) => PaneView::new(
                        id,
                        pane_title(pane),
                        // The page draws over everything, so it stays hidden while the palette is open.
                        self.render_browser(browser, !self.palette_open, window, cx),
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
        let (on_resize, on_drop, on_drop_agent) = (entity.clone(), entity.clone(), entity.clone());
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
        .on_drop_agent(move |dragged, target, edge, window, cx| {
            let _ = on_drop_agent.update(cx, |this, cx| {
                this.drop_agent_on_pane(dragged, target, edge, window, cx)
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
            .child(crate::logo::logo(px(96.0)))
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
            .children(banner.action.map(|label| {
                Button::new("banner-action", label)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Compact)
                    .on_click(cx.listener(|this, _, window, cx| this.install_tools(window, cx)))
            }))
            .child(
                Button::new("banner-dismiss", "")
                    .icon(IconName::Close)
                    .tooltip("Dismiss")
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

/// The empty state's fade-in.
const EMPTY_FADE_DURATION: std::time::Duration = std::time::Duration::from_millis(360);

/// How long a dragged tab or pane waits over a tab before that tab is shown.
const HOVER_SWITCH_DELAY: std::time::Duration = std::time::Duration::from_millis(550);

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
            .on_action(listen!(cx, NewBrowserSplit, |this, window, cx| {
                this.split_with(
                    PaneKindChoice::Browser(None),
                    SplitAxis::Horizontal,
                    window,
                    cx,
                );
            }))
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
            .on_action(listen!(cx, NewBrowserTab, |this, window, cx| this
                .new_tab_of(PaneKindChoice::Browser(None), None, window, cx)))
            .on_action(listen!(cx, NewHypomnemaTab, |this, window, cx| this
                .new_tab_of(
                    PaneKindChoice::Script(HYPOMNEMA_COMMAND),
                    None,
                    window,
                    cx
                )))
            .on_action(listen!(cx, InstallTools, |this, window, cx| this
                .install_tools(window, cx)))
            .on_action(listen!(cx, ImportBrowserData, |this, window, cx| this
                .import_browser_data(window, cx)))
            .on_action(listen!(cx, DeckCycleNext, |this, window, cx| this
                .deck_cycle(1, window, cx)))
            .on_action(listen!(cx, DeckCyclePrev, |this, window, cx| this
                .deck_cycle(-1, window, cx)))
            .on_action(listen!(cx, ToggleDonePile, |this, window, cx| this
                .deck_toggle_done_pile(window, cx)))
            .on_action(cx.listener(|this, action: &PeekDeckCard, window, cx| {
                this.deck_peek_shortcut(action.0, window, cx)
            }))
            .on_action(listen!(cx, PinDeckCard, |this, window, cx| this
                .pin_active_deck_card(window, cx)))
            .on_action(listen!(cx, CloseDeckPeek, |this, window, cx| this
                .close_deck_peek(window, cx)))
            .on_key_down(cx.listener(Self::deck_on_key_down))
            .on_modifiers_changed(cx.listener(Self::deck_on_modifiers_changed))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.chrome)
            .text_color(theme.text)
            .text_size(Theme::TEXT_MD)
            .child(self.render_title_bar(window, cx))
            // Edge to edge: the panes take everything under the tab row.
            .child(div().flex_1().min_h_0().child(body))
            .children(self.render_deck_peek(window, cx))
            .children(self.render_banner(cx))
            .children(self.render_tab_card(window, cx))
            .children(self.render_deck_fan(window, cx))
            .children(self.render_needs_you_pop(window, cx))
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
    fn previews_page_text_with_bat_and_show_images_in_the_browser() {
        let text = preview_kind(&PreviewTarget::Text {
            path: "/tmp/a b.rs".into(),
            line: Some(12),
        })
        .unwrap();
        assert_eq!(
            text,
            PaneKindChoice::Command(
                "if command -v bat >/dev/null 2>&1; then bat --paging=always --style=numbers,header \
                 --highlight-line 12 --pager 'less -R -j.3 +13g' -- '/tmp/a b.rs'; \
                 else less -N -j.3 +12g '/tmp/a b.rs'; fi"
                    .to_owned()
            )
        );
        assert_eq!(
            preview_kind(&PreviewTarget::Image {
                path: "/Users/me/my shot.png".into()
            })
            .unwrap(),
            PaneKindChoice::Browser(Some("file:///Users/me/my%20shot.png".to_owned()))
        );
        let card = preview_kind(&PreviewTarget::Card {
            id: "c/1".into(),
            title: "edit · src/a.rs".into(),
            body: "-a\n+b\n".into(),
            diff: true,
        })
        .unwrap();
        let file = std::env::temp_dir().join("xctx-preview/card-c_1.diff");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "-a\n+b\n");
        let PaneKindChoice::Command(command) = card else {
            panic!("a card pages in a terminal");
        };
        assert!(
            command.contains("-l diff --file-name 'edit · src/a.rs'"),
            "{command}"
        );
        assert!(command.contains(&*file.to_string_lossy()));
    }

    #[test]
    fn the_widgets_pane_runs_harness_ui_watch_on_the_quoted_dir() {
        assert_eq!(shell_single_quote("/tmp/a b"), "'/tmp/a b'");
        assert_eq!(shell_single_quote("it's"), "'it'\\''s'");
        let command = widgets_watch_command("/Users/me/it's here");
        assert!(
            command.starts_with("harness ui watch --dir '/Users/me/it'\\''s here' || "),
            "{command}"
        );
    }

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
