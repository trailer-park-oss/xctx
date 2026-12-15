//! The window-free rules behind the title bar: what a tab's status dot says, what kind of program a pane runs,
//! how the folder path of the focused pane is cut into a breadcrumb, how wide tabs are and where they sit while
//! one is dragged, and what `git status` says about a folder. Everything here is plain data so it can be tested
//! without a window.

use std::path::{Path, PathBuf};

/// What a pane wants from the user, shown as a dot on its tab until the tab is shown. Ordered by how much it
/// matters: a tab shows the strongest of its panes'.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Attention {
    /// Nothing new.
    #[default]
    None,
    /// A shell printed something while its tab was in the background.
    Unread,
    /// The program rang the bell while its tab was in the background.
    Bell,
    /// The harness finished a turn while its tab was in the background: it waits for the user.
    NeedsYou,
    /// The harness finished a turn with a failed step while its tab was in the background.
    Error,
}

/// One look at a terminal pane, taken each time its view changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Observation {
    /// The session's output generation: it changes with every change to the screen.
    pub(crate) generation: u64,
    /// The harness runs in the pane.
    pub(crate) harness: bool,
    /// The harness is working on a turn.
    pub(crate) busy: bool,
    /// The harness's latest step failed.
    pub(crate) failed: bool,
    /// The pane's tab is the one shown.
    pub(crate) visible: bool,
}

/// What a pane did while the user was not looking: a small state machine fed by [`Observation`]s and bells, and
/// cleared when its tab is shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PaneActivity {
    attention: Attention,
    /// The output generation last seen, `None` before the first look.
    seen: Option<u64>,
    /// Whether the harness was busy at the last look.
    busy: bool,
}

impl PaneActivity {
    /// What the pane wants from the user now.
    pub(crate) fn attention(&self) -> Attention {
        self.attention
    }

    /// Whether the harness was working at the last look.
    pub(crate) fn busy(&self) -> bool {
        self.busy
    }

    /// Take a look at the pane. A shown tab never collects anything; in the background a harness turn that ends
    /// asks for the user (or reports its failure), and a shell's new output is unread. A harness that starts
    /// working again no longer waits for the user.
    pub(crate) fn observe(&mut self, look: Observation) {
        let busy = look.harness && look.busy;
        let was_busy = std::mem::replace(&mut self.busy, busy);
        let changed = self.seen.is_some_and(|seen| seen != look.generation);
        self.seen = Some(look.generation);
        if look.visible {
            self.attention = Attention::None;
            return;
        }
        if busy && self.attention == Attention::NeedsYou {
            self.attention = Attention::None;
        }
        if was_busy && !busy && look.harness {
            self.raise(if look.failed {
                Attention::Error
            } else {
                Attention::NeedsYou
            });
        } else if changed && !look.harness {
            self.raise(Attention::Unread);
        }
    }

    /// The program rang the bell; it counts only while the tab is in the background.
    pub(crate) fn bell(&mut self, visible: bool) {
        if !visible {
            self.raise(Attention::Bell);
        }
    }

    /// The user looked at the pane's tab: nothing is new any more.
    pub(crate) fn seen(&mut self) {
        self.attention = Attention::None;
    }

    fn raise(&mut self, attention: Attention) {
        self.attention = self.attention.max(attention);
    }
}

/// What a tab's icon shows: a spinner while any of its panes' harness works, and the strongest dot of its panes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TabStatus {
    pub(crate) busy: bool,
    pub(crate) attention: Attention,
}

/// The status of a tab whose panes report `(busy, attention)`.
pub(crate) fn tab_status(panes: impl IntoIterator<Item = (bool, Attention)>) -> TabStatus {
    panes
        .into_iter()
        .fold(TabStatus::default(), |status, (busy, attention)| {
            TabStatus {
                busy: status.busy || busy,
                attention: status.attention.max(attention),
            }
        })
}

/// What a pane runs, for the icon its tab shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ProgramKind {
    /// The xctx harness, or another coding agent.
    Agent,
    /// The shell, at its prompt or running a command that prints and ends.
    Shell,
    /// A web page.
    Browser,
    /// A text editor.
    Editor,
    /// A system monitor.
    Monitor,
    /// A git interface.
    Git,
    /// Another full-screen program, shown by its name.
    App,
}

/// The kind of the program named `name` (a process name such as `nvim` or `-zsh`), `Shell` for a shell.
pub(crate) fn program_kind(name: &str) -> ProgramKind {
    let name = name.trim_start_matches('-');
    let name = name.rsplit('/').next().unwrap_or(name);
    match name {
        "zsh" | "bash" | "fish" | "sh" | "dash" | "ksh" | "tcsh" | "csh" | "nu" | "login"
        | "xonsh" | "elvish" => ProgramKind::Shell,
        "vim" | "nvim" | "vi" | "nano" | "emacs" | "hx" | "helix" | "micro" | "kak" | "pico"
        | "joe" | "ne" => ProgramKind::Editor,
        "htop" | "btop" | "top" | "btm" | "glances" | "atop" | "gotop" | "nvtop" | "bpytop"
        | "bashtop" | "zenith" | "procs" => ProgramKind::Monitor,
        "lazygit" | "tig" | "gitui" | "git" | "lazydocker" => ProgramKind::Git,
        "harness" | "claude" | "codex" | "aider" | "gemini" | "opencode" | "goose" | "amp"
        | "cursor-agent" => ProgramKind::Agent,
        _ => ProgramKind::App,
    }
}

/// The name a foreground program is shown by in its tab, `None` for a shell or a short-lived helper that would
/// only flicker by (the tab keeps its folder name then).
pub(crate) fn program_label(name: &str) -> Option<String> {
    let name = name.trim_start_matches('-');
    let name = name.rsplit('/').next().unwrap_or(name);
    if name.is_empty() || program_kind(name) == ProgramKind::Shell {
        return None;
    }
    // Plumbing a prompt or a plugin runs for a moment; showing it would make the tab blink.
    const TRANSIENT: &[&str] = &[
        "git",
        "starship",
        "gitstatusd",
        "zoxide",
        "sleep",
        "cat",
        "ls",
        "lsd",
        "sed",
        "awk",
        "grep",
        "head",
        "tail",
        "wc",
        "tr",
        "date",
        "env",
        "dirname",
        "basename",
        "uname",
        "id",
        "ps",
        "stty",
        "tput",
        "which",
        "fzf-tmux",
    ];
    (!TRANSIENT.contains(&name)).then(|| name.to_owned())
}

/// `path` with the home directory written `~`.
pub(crate) fn tilde_path(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home
        && let Ok(rest) = path.strip_prefix(home)
    {
        return if rest.as_os_str().is_empty() {
            "~".to_owned()
        } else {
            format!("~/{}", rest.display())
        };
    }
    path.display().to_string()
}

/// One step of the breadcrumb: its label and the folder it opens (`None` for the `…` that stands for the folders
/// left out).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Crumb {
    pub(crate) label: String,
    pub(crate) path: Option<PathBuf>,
}

/// The characters a separator between two crumbs takes, counted with the crumbs against the budget.
const CRUMB_SEPARATOR_CHARS: usize = 3;

/// The breadcrumb of folder `path` in at most about `max_chars` characters: `~` (or `/`) and each folder down to
/// it, each opening its own folder. When it is too long the first crumb and as many of the last ones as fit stay,
/// with `…` between them, and a last folder too long by itself is cut in its middle.
pub(crate) fn breadcrumb(path: &Path, home: Option<&Path>, max_chars: usize) -> Vec<Crumb> {
    let mut crumbs = Vec::new();
    let (root, rest) = match home.and_then(|home| Some((home, path.strip_prefix(home).ok()?))) {
        Some((home, rest)) => (
            Crumb {
                label: "~".to_owned(),
                path: Some(home.to_path_buf()),
            },
            rest.to_path_buf(),
        ),
        None => (
            Crumb {
                label: "/".to_owned(),
                path: Some(PathBuf::from("/")),
            },
            path.strip_prefix("/").unwrap_or(path).to_path_buf(),
        ),
    };
    let mut walked = root.path.clone().unwrap_or_default();
    crumbs.push(root);
    for part in rest.components() {
        walked.push(part);
        crumbs.push(Crumb {
            label: part.as_os_str().to_string_lossy().into_owned(),
            path: Some(walked.clone()),
        });
    }
    let width = |crumbs: &[Crumb]| -> usize {
        crumbs
            .iter()
            .map(|c| c.label.chars().count())
            .sum::<usize>()
            + crumbs.len().saturating_sub(1) * CRUMB_SEPARATOR_CHARS
    };
    let count = crumbs.len();
    let mut out = if width(&crumbs) <= max_chars || count <= 2 {
        crumbs
    } else {
        // Keep the first crumb and the last, then take crumbs from the end while they fit beside the `…`.
        let ellipsis = Crumb {
            label: "…".to_owned(),
            path: None,
        };
        let mut tail = vec![crumbs[count - 1].clone()];
        for crumb in crumbs[1..count - 1].iter().rev() {
            let mut candidate = vec![crumbs[0].clone(), ellipsis.clone(), crumb.clone()];
            candidate.extend(tail.iter().cloned());
            if width(&candidate) > max_chars {
                break;
            }
            tail.insert(0, crumb.clone());
        }
        let mut out = vec![crumbs[0].clone()];
        if tail.len() < count - 1 {
            out.push(ellipsis);
        }
        out.extend(tail);
        out
    };
    // The last crumb takes what the others leave, cut in its middle when that is not enough.
    let others = width(&out) - out.last().map_or(0, |c| c.label.chars().count());
    if let Some(last) = out.last_mut() {
        last.label = truncate_middle(&last.label, max_chars.saturating_sub(others).max(8));
    }
    out
}

/// `text` cut to at most `max` characters by taking out its middle, which `…` stands for.
pub(crate) fn truncate_middle(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    if max <= 1 {
        return "…".to_owned();
    }
    let keep = max - 1;
    let front = keep.div_ceil(2);
    let back = keep - front;
    let head: String = text.chars().take(front).collect();
    let tail: String = text.chars().skip(count - back).collect();
    format!("{head}…{tail}")
}

/// The title bar's measures, in points.
pub(crate) mod bar {
    /// Room for the traffic lights at the left of the bar.
    pub(crate) const INSET: f32 = 78.0;
    /// The space after the last control at the right.
    pub(crate) const PAD_RIGHT: f32 = 8.0;
    /// The space between groups of controls (the strip, the `+`, the breadcrumb, the buttons).
    pub(crate) const GROUP_GAP: f32 = 8.0;
    /// The space between two tabs.
    pub(crate) const TAB_GAP: f32 = 2.0;
    /// The narrowest a tab gets before the strip scrolls.
    pub(crate) const TAB_MIN: f32 = 96.0;
    /// The widest a tab gets.
    pub(crate) const TAB_MAX: f32 = 216.0;
    /// The narrowest tabs get before the breadcrumb gives up its room to them.
    pub(crate) const TAB_COMFORT: f32 = 132.0;
    /// The new tab button.
    pub(crate) const PLUS: f32 = 28.0;
    /// An icon button at the right.
    pub(crate) const ACTION: f32 = 28.0;
    /// The space between two icon buttons.
    pub(crate) const ACTION_GAP: f32 = 2.0;
    /// The rule between the icon buttons and the search field, with its margins.
    pub(crate) const RULE: f32 = 17.0;
    /// The search field, in full.
    pub(crate) const SEARCH_FULL: f32 = 208.0;
    /// The search field as a single icon button.
    pub(crate) const SEARCH_COMPACT: f32 = 28.0;
    /// The least room the breadcrumb is shown in.
    pub(crate) const CRUMB_MIN: f32 = 230.0;
    /// The most room the breadcrumb asks for; a longer one is cut in its middle.
    pub(crate) const CRUMB_MAX: f32 = 460.0;
    /// The bar is at least this wide for the search field to show in full.
    pub(crate) const SEARCH_FULL_FROM: f32 = 900.0;
    /// The bar is at least this wide for the icon buttons to show.
    pub(crate) const ACTIONS_FROM: f32 = 640.0;
    /// The bar is at least this wide for the breadcrumb to show.
    pub(crate) const CRUMB_FROM: f32 = 760.0;
}

/// How the title bar lays out at one width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BarLayout {
    /// Every tab's width.
    pub(crate) tab_width: f32,
    /// The width of the visible part of the tab strip.
    pub(crate) strip_width: f32,
    /// The width of all the tabs side by side, more than `strip_width` when they scroll.
    pub(crate) content_width: f32,
    /// The tabs do not all fit and the strip scrolls.
    pub(crate) overflow: bool,
    /// The room left for the breadcrumb; `0` hides it.
    pub(crate) crumb_width: f32,
    /// The icon buttons at the right show.
    pub(crate) actions: bool,
    /// The search field shows in full, else as one icon button.
    pub(crate) search_full: bool,
}

/// The width `count` tabs of `tab_width` take side by side.
pub(crate) fn strip_span(count: usize, tab_width: f32) -> f32 {
    if count == 0 {
        return 0.0;
    }
    count as f32 * tab_width + (count - 1) as f32 * bar::TAB_GAP
}

/// Lay out a title bar `width` wide holding `tabs` tabs and, when they show, `actions` icon buttons. Tabs share
/// what is left evenly between [`bar::TAB_MIN`] and [`bar::TAB_MAX`]; the breadcrumb takes the rest while tabs can
/// stay comfortably wide (up to the `crumb_want` it would like, `0` when there is no breadcrumb), and gives its
/// room up to them otherwise. Past the narrowest the strip scrolls.
pub(crate) fn bar_layout(width: f32, tabs: usize, actions: usize, crumb_want: f32) -> BarLayout {
    let search_full = width >= bar::SEARCH_FULL_FROM;
    let show_actions = width >= bar::ACTIONS_FROM && actions > 0;
    let mut right = if search_full {
        bar::SEARCH_FULL
    } else {
        bar::SEARCH_COMPACT
    };
    if show_actions {
        right += actions as f32 * bar::ACTION + (actions - 1) as f32 * bar::ACTION_GAP + bar::RULE;
    }
    let middle =
        (width - bar::INSET - bar::PAD_RIGHT - bar::PLUS - 2.0 * bar::GROUP_GAP - right).max(0.0);
    let n = tabs.max(1) as f32;
    let gaps = (n - 1.0) * bar::TAB_GAP;
    let share = |crumb: f32| ((middle - crumb - bar::GROUP_GAP - gaps) / n).min(bar::TAB_MAX);
    let wanted = share(crumb_want.clamp(bar::CRUMB_MIN, bar::CRUMB_MAX));
    let (tab_width, crumb) = if width < bar::CRUMB_FROM || crumb_want <= 0.0 {
        (
            ((middle - gaps) / n).clamp(bar::TAB_MIN, bar::TAB_MAX),
            false,
        )
    } else if wanted >= bar::TAB_COMFORT {
        (wanted, true)
    } else if share(bar::CRUMB_MIN) >= bar::TAB_COMFORT {
        (bar::TAB_COMFORT, true)
    } else {
        (
            ((middle - gaps) / n).clamp(bar::TAB_MIN, bar::TAB_MAX),
            false,
        )
    };
    let tab_width = tab_width.floor();
    let content_width = strip_span(tabs, tab_width);
    let strip_width = content_width.min(middle);
    let crumb_width = if crumb {
        (middle - strip_width - bar::GROUP_GAP).max(0.0)
    } else {
        0.0
    };
    BarLayout {
        tab_width,
        strip_width,
        content_width,
        overflow: content_width > middle + 0.5,
        crumb_width,
        actions: show_actions,
        search_full,
    }
}

/// Where the tabs of a strip of `count` sit, in tab-sized slots, while tab `lifted` is dragged and a gap is
/// open before the tab at `gap` (`count` is the gap after the last one). A dragged tab leaves its place, the
/// others close up and the gap opens where it would land, the dragged tab's own slot showing the gap; a pane
/// dragged in (`lifted` is `None`) opens a gap of its own and pushes the tabs after it aside. Returns each tab's
/// slot, the gap's slot and how many slots there are.
pub(crate) fn strip_slots(
    count: usize,
    lifted: Option<usize>,
    gap: Option<usize>,
) -> (Vec<usize>, Option<usize>, usize) {
    let Some(gap) = gap.map(|gap| gap.min(count)) else {
        return ((0..count).collect(), None, count);
    };
    match lifted.filter(|&lifted| lifted < count) {
        Some(lifted) => {
            let at = (0..gap).filter(|&index| index != lifted).count();
            let mut slots = Vec::with_capacity(count);
            let mut next = 0;
            for index in 0..count {
                if index == lifted {
                    slots.push(at);
                    continue;
                }
                if next == at {
                    next += 1;
                }
                slots.push(next);
                next += 1;
            }
            (slots, Some(at), count)
        }
        None => {
            let slots = (0..count)
                .map(|index| if index >= gap { index + 1 } else { index })
                .collect();
            (slots, Some(gap), count + 1)
        }
    }
}

/// The strip's scroll offset after bringing the item `left..left + width` into a `viewport` wide view of
/// `content`, keeping `margin` clear at either edge (the fades), from `scroll`; it moves as little as it can.
pub(crate) fn reveal(
    scroll: f32,
    viewport: f32,
    content: f32,
    left: f32,
    width: f32,
    margin: f32,
) -> f32 {
    let max = (content - viewport).max(0.0);
    let mut scroll = scroll.clamp(0.0, max);
    if left - margin < scroll {
        scroll = left - margin;
    } else if left + width + margin > scroll + viewport {
        scroll = left + width + margin - viewport;
    }
    scroll.clamp(0.0, max)
}

/// What `git status` says about a working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitState {
    /// The branch checked out, or a short commit id when the head is detached.
    pub(crate) branch: String,
    /// Some file is changed, staged or untracked.
    pub(crate) dirty: bool,
    /// Commits not pushed and not pulled.
    pub(crate) ahead: u32,
    pub(crate) behind: u32,
}

/// Read `git status --porcelain=v1 --branch` output. `None` when it holds no branch line.
pub(crate) fn parse_git_status(output: &str) -> Option<GitState> {
    let mut lines = output.lines();
    let head = lines.next()?.strip_prefix("## ")?;
    let (names, tracking) = match head.split_once(" [") {
        Some((names, rest)) => (names, rest.trim_end_matches(']')),
        None => (head, ""),
    };
    let branch = names
        .strip_prefix("No commits yet on ")
        .or_else(|| names.strip_prefix("Initial commit on "))
        .unwrap_or(names);
    let branch = branch.split("...").next().unwrap_or(branch).trim();
    let branch = if branch.starts_with("HEAD (no branch)") {
        "detached".to_owned()
    } else {
        branch.to_owned()
    };
    let count = |key: &str| -> u32 {
        tracking
            .split(", ")
            .find_map(|part| part.strip_prefix(key))
            .and_then(|n| n.trim().parse().ok())
            .unwrap_or(0)
    };
    Some(GitState {
        branch,
        dirty: lines.any(|line| !line.trim().is_empty()),
        ahead: count("ahead "),
        behind: count("behind "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(generation: u64, harness: bool, busy: bool, visible: bool) -> Observation {
        Observation {
            generation,
            harness,
            busy,
            failed: false,
            visible,
        }
    }

    #[test]
    fn background_shell_output_is_unread_until_the_tab_is_shown() {
        let mut pane = PaneActivity::default();
        pane.observe(look(1, false, false, true));
        assert_eq!(pane.attention(), Attention::None);
        // The same screen, looked at again in the background, is nothing new.
        pane.observe(look(1, false, false, false));
        assert_eq!(pane.attention(), Attention::None);
        pane.observe(look(2, false, false, false));
        assert_eq!(pane.attention(), Attention::Unread);
        pane.observe(look(3, false, false, true));
        assert_eq!(pane.attention(), Attention::None);
    }

    #[test]
    fn the_first_look_is_never_unread() {
        let mut pane = PaneActivity::default();
        pane.observe(look(7, false, false, false));
        assert_eq!(pane.attention(), Attention::None);
    }

    #[test]
    fn a_harness_turn_ending_in_the_background_needs_the_user() {
        let mut pane = PaneActivity::default();
        pane.observe(look(1, true, true, false));
        assert!(pane.busy());
        // Its output while it works is not "unread": the spinner says it is working.
        pane.observe(look(2, true, true, false));
        assert_eq!(pane.attention(), Attention::None);
        pane.observe(look(3, true, false, false));
        assert!(!pane.busy());
        assert_eq!(pane.attention(), Attention::NeedsYou);
        // Working again, it no longer waits.
        pane.observe(look(4, true, true, false));
        assert_eq!(pane.attention(), Attention::None);
    }

    #[test]
    fn a_failed_turn_shows_an_error_and_a_shown_turn_shows_nothing() {
        let mut pane = PaneActivity::default();
        pane.observe(look(1, true, true, false));
        pane.observe(Observation {
            failed: true,
            ..look(2, true, false, false)
        });
        assert_eq!(pane.attention(), Attention::Error);
        let mut shown = PaneActivity::default();
        shown.observe(look(1, true, true, true));
        shown.observe(look(2, true, false, true));
        assert_eq!(shown.attention(), Attention::None);
    }

    #[test]
    fn bells_count_in_the_background_and_the_strongest_signal_wins() {
        let mut pane = PaneActivity::default();
        pane.bell(true);
        assert_eq!(pane.attention(), Attention::None);
        pane.observe(look(1, false, false, false));
        pane.observe(look(2, false, false, false));
        assert_eq!(pane.attention(), Attention::Unread);
        pane.bell(false);
        assert_eq!(pane.attention(), Attention::Bell);
        // More output does not lower it.
        pane.observe(look(3, false, false, false));
        assert_eq!(pane.attention(), Attention::Bell);
        pane.seen();
        assert_eq!(pane.attention(), Attention::None);
    }

    #[test]
    fn a_tab_spins_if_any_pane_works_and_shows_its_strongest_dot() {
        assert_eq!(tab_status([]), TabStatus::default());
        let status = tab_status([
            (false, Attention::Unread),
            (true, Attention::None),
            (false, Attention::NeedsYou),
        ]);
        assert!(status.busy);
        assert_eq!(status.attention, Attention::NeedsYou);
        assert!(Attention::Error > Attention::NeedsYou && Attention::Bell > Attention::Unread);
    }

    #[test]
    fn programs_are_sorted_into_kinds_and_shells_have_no_label() {
        assert_eq!(program_kind("-zsh"), ProgramKind::Shell);
        assert_eq!(program_kind("/bin/bash"), ProgramKind::Shell);
        assert_eq!(program_kind("nvim"), ProgramKind::Editor);
        assert_eq!(program_kind("htop"), ProgramKind::Monitor);
        assert_eq!(program_kind("lazygit"), ProgramKind::Git);
        assert_eq!(program_kind("claude"), ProgramKind::Agent);
        assert_eq!(program_kind("k9s"), ProgramKind::App);
        assert_eq!(program_label("-zsh"), None);
        assert_eq!(
            program_label("git"),
            None,
            "a prompt's git call would flicker"
        );
        assert_eq!(program_label("vim").as_deref(), Some("vim"));
        assert_eq!(program_label("/usr/local/bin/k9s").as_deref(), Some("k9s"));
    }

    #[test]
    fn paths_under_home_are_written_with_a_tilde() {
        let home = Path::new("/Users/me");
        assert_eq!(tilde_path(Path::new("/Users/me"), Some(home)), "~");
        assert_eq!(
            tilde_path(Path::new("/Users/me/src/x"), Some(home)),
            "~/src/x"
        );
        assert_eq!(
            tilde_path(Path::new("/Users/meg"), Some(home)),
            "/Users/meg"
        );
        assert_eq!(tilde_path(Path::new("/tmp"), None), "/tmp");
    }

    fn labels(crumbs: &[Crumb]) -> Vec<&str> {
        crumbs.iter().map(|c| c.label.as_str()).collect()
    }

    #[test]
    fn a_breadcrumb_has_a_crumb_per_folder_each_opening_its_own_folder() {
        let home = Path::new("/Users/me");
        let crumbs = breadcrumb(Path::new("/Users/me/src/xctx"), Some(home), 80);
        assert_eq!(labels(&crumbs), ["~", "src", "xctx"]);
        assert_eq!(crumbs[0].path.as_deref(), Some(home));
        assert_eq!(
            crumbs[2].path.as_deref(),
            Some(Path::new("/Users/me/src/xctx"))
        );
        let outside = breadcrumb(Path::new("/usr/local/bin"), Some(home), 80);
        assert_eq!(labels(&outside), ["/", "usr", "local", "bin"]);
        assert_eq!(outside[2].path.as_deref(), Some(Path::new("/usr/local")));
        assert_eq!(labels(&breadcrumb(home, Some(home), 80)), ["~"]);
    }

    #[test]
    fn a_long_breadcrumb_keeps_its_ends_and_cuts_its_middle() {
        let home = Path::new("/Users/me");
        let path = Path::new("/Users/me/Documents/projects/xctx/crates/xctx-ui/src");
        let crumbs = breadcrumb(path, Some(home), 28);
        let shown = labels(&crumbs);
        assert_eq!(shown[0], "~");
        assert_eq!(shown[1], "…");
        assert_eq!(*shown.last().unwrap_or(&""), "src");
        assert!(shown.contains(&"xctx-ui"), "{shown:?}");
        assert!(!shown.contains(&"Documents"), "{shown:?}");
        assert_eq!(crumbs[1].path, None, "the ellipsis opens nothing");
        let width: usize = shown.iter().map(|l| l.chars().count()).sum::<usize>()
            + (shown.len() - 1) * CRUMB_SEPARATOR_CHARS;
        assert!(width <= 28, "{shown:?} is {width} wide");
        // However tight, the first and last crumbs stay.
        assert_eq!(labels(&breadcrumb(path, Some(home), 4)), ["~", "…", "src"]);
    }

    #[test]
    fn a_folder_name_too_long_by_itself_is_cut_in_its_middle() {
        assert_eq!(truncate_middle("abcdefghij", 10), "abcdefghij");
        assert_eq!(truncate_middle("abcdefghij", 5), "ab…ij");
        assert_eq!(truncate_middle("abcdefghij", 6), "abc…ij");
        assert_eq!(truncate_middle("abc", 1), "…");
        let home = Path::new("/Users/me");
        let long = Path::new("/Users/me/a-really-long-folder-name-that-goes-on-and-on");
        let crumbs = breadcrumb(long, Some(home), 20);
        let last = &crumbs.last().map(|c| c.label.clone()).unwrap_or_default();
        assert!(last.contains('…') && last.chars().count() <= 20, "{last}");
        assert!(last.starts_with("a-real") && last.ends_with("on"), "{last}");
    }

    #[test]
    fn tabs_share_the_bar_evenly_and_the_breadcrumb_gives_way() {
        // A wide window: tabs at their widest, the breadcrumb in the rest.
        let wide = bar_layout(1400.0, 2, 3, 300.0);
        assert_eq!(wide.tab_width, bar::TAB_MAX);
        assert!(wide.crumb_width >= bar::CRUMB_MIN, "{wide:?}");
        assert!(wide.actions && wide.search_full && !wide.overflow);
        assert_eq!(wide.content_width, 2.0 * bar::TAB_MAX + bar::TAB_GAP);
        // More tabs shrink evenly, still beside the breadcrumb.
        let six = bar_layout(1400.0, 5, 3, 300.0);
        assert!(
            six.tab_width < bar::TAB_MAX && six.tab_width >= bar::TAB_COMFORT,
            "{six:?}"
        );
        assert!(six.crumb_width > 0.0);
        // Then the breadcrumb gives its room up, and past the narrowest the strip scrolls.
        let ten = bar_layout(1400.0, 10, 3, 300.0);
        assert_eq!(ten.crumb_width, 0.0);
        assert!(ten.tab_width < bar::TAB_COMFORT && ten.tab_width >= bar::TAB_MIN);
        let many = bar_layout(1400.0, 30, 3, 300.0);
        assert_eq!(many.tab_width, bar::TAB_MIN);
        assert!(many.overflow && many.strip_width < many.content_width);
        // Every layout fits the bar.
        for width in [500.0, 700.0, 1000.0, 1400.0, 2400.0] {
            for tabs in [1, 3, 8, 20] {
                let layout = bar_layout(width, tabs, 3, 300.0);
                assert!(layout.tab_width >= bar::TAB_MIN && layout.tab_width <= bar::TAB_MAX);
                assert!(layout.strip_width <= layout.content_width);
                assert!(
                    layout.strip_width + layout.crumb_width <= width,
                    "{width} {tabs}"
                );
            }
        }
    }

    #[test]
    fn a_narrow_bar_drops_the_breadcrumb_then_the_buttons_then_the_search_label() {
        let medium = bar_layout(820.0, 1, 3, 300.0);
        assert!(medium.actions && !medium.search_full);
        let narrow = bar_layout(600.0, 1, 3, 300.0);
        assert_eq!(narrow.crumb_width, 0.0);
        assert!(!narrow.actions && !narrow.search_full);
        assert!(
            !bar_layout(1400.0, 1, 0, 300.0).actions,
            "no buttons to show"
        );
        assert_eq!(
            bar_layout(1400.0, 1, 3, 0.0).crumb_width,
            0.0,
            "nothing to show"
        );
    }

    #[test]
    fn a_dragged_tab_leaves_its_place_and_the_others_close_up_around_the_gap() {
        // Nothing dragged: every tab in its place.
        assert_eq!(strip_slots(3, None, None), (vec![0, 1, 2], None, 3));
        // Tab 0 dragged to the end (gap 3): 1 and 2 close up, tab 0's slot is the gap at the end.
        assert_eq!(
            strip_slots(3, Some(0), Some(3)),
            (vec![2, 0, 1], Some(2), 3)
        );
        // Tab 2 dragged to the front.
        assert_eq!(
            strip_slots(3, Some(2), Some(0)),
            (vec![1, 2, 0], Some(0), 3)
        );
        // Tab 0 dragged into the gap after tab 1.
        assert_eq!(
            strip_slots(4, Some(0), Some(2)),
            (vec![1, 0, 2, 3], Some(1), 4)
        );
        // Either gap beside the dragged tab leaves it where it was.
        assert_eq!(
            strip_slots(3, Some(1), Some(1)),
            (vec![0, 1, 2], Some(1), 3)
        );
        assert_eq!(
            strip_slots(3, Some(1), Some(2)),
            (vec![0, 1, 2], Some(1), 3)
        );
        // A pane dragged in opens a slot of its own.
        assert_eq!(strip_slots(3, None, Some(1)), (vec![0, 2, 3], Some(1), 4));
        assert_eq!(strip_slots(2, None, Some(9)), (vec![0, 1], Some(2), 3));
    }

    #[test]
    fn every_drop_target_index_matches_where_the_tab_lands() {
        // The gap a dragged tab shows in is where `move_tab_to_slot` puts it.
        for count in 1..6 {
            for lifted in 0..count {
                for gap in 0..=count {
                    let (slots, at, total) = strip_slots(count, Some(lifted), Some(gap));
                    assert_eq!(total, count);
                    let to = if lifted < gap { gap - 1 } else { gap };
                    assert_eq!(at, Some(to), "{count} tabs, {lifted} into {gap}");
                    let mut sorted = slots.clone();
                    sorted.sort_unstable();
                    assert_eq!(sorted, (0..count).collect::<Vec<_>>());
                }
            }
        }
    }

    #[test]
    fn revealing_a_tab_scrolls_as_little_as_it_can() {
        // Already in view: no move.
        assert_eq!(reveal(0.0, 300.0, 1000.0, 100.0, 96.0, 16.0), 0.0);
        // Off to the right: scrolled until it shows with the margin.
        assert_eq!(reveal(0.0, 300.0, 1000.0, 400.0, 100.0, 16.0), 216.0);
        // Off to the left.
        assert_eq!(reveal(500.0, 300.0, 1000.0, 200.0, 100.0, 16.0), 184.0);
        // Never past either end.
        assert_eq!(reveal(0.0, 300.0, 1000.0, 950.0, 50.0, 16.0), 700.0);
        assert_eq!(reveal(50.0, 300.0, 200.0, 0.0, 100.0, 16.0), 0.0);
    }

    #[test]
    fn git_status_gives_the_branch_whether_it_is_dirty_and_how_far_it_is_ahead() {
        let clean = parse_git_status("## main...origin/main\n").unwrap_or_else(|| panic!());
        assert_eq!(clean.branch, "main");
        assert!(!clean.dirty);
        let dirty =
            parse_git_status("## feat/x...origin/feat/x [ahead 2, behind 1]\n M a.rs\n?? b\n")
                .unwrap_or_else(|| panic!());
        assert_eq!(
            (
                dirty.branch.as_str(),
                dirty.dirty,
                dirty.ahead,
                dirty.behind
            ),
            ("feat/x", true, 2, 1)
        );
        assert_eq!(
            parse_git_status("## No commits yet on trunk\n").map(|s| s.branch),
            Some("trunk".to_owned())
        );
        assert_eq!(
            parse_git_status("## HEAD (no branch)\n").map(|s| s.branch),
            Some("detached".to_owned())
        );
        assert_eq!(parse_git_status("fatal: not a git repository"), None);
        assert_eq!(parse_git_status(""), None);
    }
}
