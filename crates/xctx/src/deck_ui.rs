//! The live per-tab subagent Deck UI: state spines on each tab, hover fan with Active and Done
//! piles, non-focus-stealing `needs-you` attention pop, live attached terminal peek sheet
//! (`harness attach <UUID>`), drag-to-pin into splits/tabs, re-stacking, and keyboard navigation
//! (`⌃\``, `↓`, `⌫`, `⌥1`…`⌥9`, `⌥0`).

use std::cell::Cell;
use std::time::Duration;

use gpui::{BoxShadow, Hsla, KeyDownEvent, ModifiersChangedEvent, ScrollEvent, point};
use xctx_term::{HarnessAgentAction, HarnessAgentState, is_valid_agent_uuid};
use xctx_ui::DraggedAgent;
use xctx_ui::components::Keycap;
use xctx_ui::motion::ease_out_quint;

use super::*;
use crate::deck::{
    DeckAttentionTracker, DeckCard, DeckPile, TabDeck, attach_agent_config, cycle_index, format_usd,
};
use crate::tab_status::bar;

/// How long the fan lingers after the pointer leaves both spines and fan, preventing flicker.
const FAN_LINGER: Duration = Duration::from_millis(180);
/// Width of the fanned Deck popover.
const FAN_WIDTH: f32 = 356.0;
/// Maximum height of the scrollable card list inside the fan.
const FAN_LIST_MAX_HEIGHT: f32 = 360.0;
/// Width of the `needs-you` pop-out attention card.
const POP_WIDTH: f32 = 324.0;
/// Share of the workspace body height taken by the live terminal peek sheet.
const PEEK_HEIGHT_SHARE: f32 = 0.46;

/// Active `⌃\`` keyboard cycling state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DeckCycle {
    tab_id: TabId,
    selected: usize,
}

/// A live attached terminal running `harness attach <UUID>` inside the peek sheet.
struct DeckPeek {
    tab_id: TabId,
    agent_id: String,
    view: Entity<TerminalView>,
    _subscription: Subscription,
    generation: u64,
}

/// Per-window UI state for the subagent Deck.
#[derive(Default)]
pub(crate) struct DeckUiState {
    /// Tab whose Deck is currently fanned out under the title bar.
    fan: Option<TabId>,
    /// Active vs Done pile shown in the fan.
    fan_pile: DeckPile,
    /// Generation counter for fan entrance animation.
    fan_generation: u64,
    /// Whether the pointer is inside the fan overlay.
    fan_hovered: bool,
    /// Tab whose spines are currently under the pointer.
    spine_hovered: Option<TabId>,
    /// Deferred fan close while moving pointer between spines and fan.
    fan_close_task: Option<Task<()>>,
    /// Vertical scroll offset inside the fan's card list.
    fan_scroll: Cell<f32>,
    /// Keyboard `⌃\`` cycling state; releasing `⌃` peeks the selected card.
    cycling: Option<DeckCycle>,
    /// `(tab_id, agent_id)` awaiting confirmation before sending `stop`.
    confirm_stop: Option<(TabId, String)>,
    /// Open live attached terminal peek sheet.
    peek: Option<DeckPeek>,
    peek_generation: u64,
    /// Non-focus-stealing attention pop for a newly `needs-you` agent.
    needs_you_pop: Option<(TabId, String)>,
    /// Tracks previous agent states to detect transitions into `needs-you`.
    attention_tracker: DeckAttentionTracker,
}

impl DeckUiState {
    pub(crate) fn fan_open(&self) -> bool {
        self.fan.is_some()
    }

    pub(crate) fn peek_view(&self) -> Option<&Entity<TerminalView>> {
        self.peek.as_ref().map(|p| &p.view)
    }
}

/// Theme color for a subagent's lifecycle state (working blue, needs-you orange, done green,
/// failed red, stopped muted).
fn state_color(state: HarnessAgentState, theme: &Theme) -> Hsla {
    match state {
        HarnessAgentState::Running => theme.accent,
        HarnessAgentState::NeedsYou => theme.warning,
        HarnessAgentState::Done => theme.success,
        HarnessAgentState::Failed => theme.danger,
        HarnessAgentState::Stopped => theme.text_subtle,
    }
}

/// Compact status pill for cards, attention pops, and the peek header.
fn render_status_badge(state: HarnessAgentState, theme: &Theme) -> AnyElement {
    let color = state_color(state, theme);
    div()
        .flex_none()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(Theme::RADIUS_SM)
        .bg(color.alpha(0.15))
        .border_1()
        .border_color(color.alpha(0.28))
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .child(state.label())
        .into_any_element()
}

/// Compact agent kind pill (`Coding` vs `Research`), collapsing to icon-only on narrow widths.
fn render_type_badge(coding: bool, icon_only: bool, theme: &Theme) -> AnyElement {
    let (icon, label, fg, bg, border) = if coding {
        (
            IconName::Code,
            "Coding",
            theme.accent,
            theme.accent.alpha(0.10),
            theme.accent.alpha(0.24),
        )
    } else {
        (
            IconName::Search,
            "Research",
            theme.text_muted,
            theme.surface.alpha(0.80),
            theme.border_subtle,
        )
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(3.0))
        .px(px(5.0))
        .py(px(1.0))
        .rounded(Theme::RADIUS_SM)
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .child(Icon::new(icon).size(IconSize::Xs).color(fg))
        .when(!icon_only, |el| el.child(label))
        .into_any_element()
}

fn card_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: gpui::black().opacity(0.32),
            offset: point(px(0.0), px(10.0)),
            blur_radius: px(28.0),
            spread_radius: px(-4.0),
            inset: false,
        },
        BoxShadow {
            color: gpui::black().opacity(0.14),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(3.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

impl Workspace {
    /// Aggregates the live Deck of subagents owned by `tab`'s harness panes.
    pub(super) fn tab_deck(&self, tab: &Tab, cx: &App) -> TabDeck {
        TabDeck::from_panes(tab.panes.iter().map(|(&pane_id, pane)| {
            let agents: &[xctx_term::HarnessAgent] = pane
                .terminal()
                .map_or(&[], |view| view.read(cx).harness_agents());
            (pane_id, agents, pane.pinned_agent_id.as_deref())
        }))
    }

    /// Reconciles Deck state whenever a terminal notifies (including `OSC 7772;agents` and
    /// `Clear`), triggering a one-shot `needs-you` pop on new transitions and cleaning up gone
    /// agents.
    pub(super) fn sync_deck_from_terminals(&mut self, cx: &mut Context<Self>) {
        let decks: Vec<(TabId, TabDeck)> = self
            .tabs
            .iter()
            .map(|tab| (tab.id, self.tab_deck(tab, cx)))
            .collect();
        let newly_needs_you = self.deck.attention_tracker.reconcile(&decks);
        let mut changed = false;

        if let Some((tab_id, agent_id)) = newly_needs_you.into_iter().next() {
            // Do not pop if the user is already peeking that exact agent.
            let already_peeking = self
                .deck
                .peek
                .as_ref()
                .is_some_and(|p| p.tab_id == tab_id && p.agent_id == agent_id);
            if !already_peeking {
                self.deck.needs_you_pop = Some((tab_id, agent_id));
                changed = true;
            }
        }

        // Dismiss needs-you pop once the agent is no longer `NeedsYou` or its tab closed.
        if let Some((tab_id, agent_id)) = &self.deck.needs_you_pop {
            let still_needs = decks
                .iter()
                .find(|(id, _)| id == tab_id)
                .and_then(|(_, d)| d.card_by_id(agent_id))
                .is_some_and(|c| c.state() == HarnessAgentState::NeedsYou);
            if !still_needs {
                self.deck.needs_you_pop = None;
                changed = true;
            }
        }

        // Close peek sheet if its tab or agent disappeared.
        if let Some(peek) = &self.deck.peek {
            let still_present = decks
                .iter()
                .find(|(id, _)| *id == peek.tab_id)
                .and_then(|(_, d)| d.card_by_id(&peek.agent_id))
                .is_some();
            if !still_present {
                self.deck.peek = None;
                changed = true;
            }
        }

        // Close fan if its tab closed or has no agents left.
        if let Some(fan_tab) = self.deck.fan {
            let has_agents = decks
                .iter()
                .find(|(id, _)| *id == fan_tab)
                .is_some_and(|(_, d)| !d.is_empty());
            if !has_agents {
                self.deck.fan = None;
                self.deck.cycling = None;
                self.deck.fan_hovered = false;
                self.deck.spine_hovered = None;
                changed = true;
            }
        }

        // Clamp cycling selection if the card count shrank.
        if let Some(cycle) = self.deck.cycling.as_mut() {
            let count = decks
                .iter()
                .find(|(id, _)| *id == cycle.tab_id)
                .map_or(0, |(_, d)| d.ordered_cards().len());
            if count == 0 {
                self.deck.cycling = None;
                changed = true;
            } else if cycle.selected >= count {
                cycle.selected = count - 1;
                changed = true;
            }
        }

        // Clear stale stop confirmation.
        if let Some((tab_id, agent_id)) = &self.deck.confirm_stop {
            let still_active = decks
                .iter()
                .find(|(id, _)| id == tab_id)
                .and_then(|(_, d)| d.card_by_id(agent_id))
                .is_some_and(DeckCard::is_active);
            if !still_active {
                self.deck.confirm_stop = None;
                changed = true;
            }
        }

        if changed {
            cx.notify();
        }
    }

    /// Cleans up Deck UI state after a tab or pane closes, restoring focus if a peek closed.
    pub(super) fn reconcile_deck(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_peek = self.deck.peek.is_some();
        self.sync_deck_from_terminals(cx);
        if had_peek && self.deck.peek.is_none() {
            self.focus_active_pane(window, cx);
        }
    }

    /// Hover handler for a tab's Deck spine strip.
    pub(super) fn deck_spine_hovered(
        &mut self,
        tab_id: TabId,
        hovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if hovered {
            self.deck.spine_hovered = Some(tab_id);
            self.deck.fan_close_task = None;
            if self.deck.fan != Some(tab_id) {
                self.deck.fan = Some(tab_id);
                self.deck.fan_generation += 1;
                self.deck.fan_scroll.set(0.0);
                // Dismiss plain tab hover card so it never collides with the Deck fan.
                self.dismiss_tab_card(cx);
                cx.notify();
            }
        } else if self.deck.spine_hovered == Some(tab_id) {
            self.deck.spine_hovered = None;
            self.schedule_fan_close(window, cx);
        }
    }

    fn deck_fan_hovered(&mut self, hovered: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.deck.fan_hovered = hovered;
        if hovered {
            self.deck.fan_close_task = None;
        } else {
            self.schedule_fan_close(window, cx);
        }
    }

    fn schedule_fan_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.deck.cycling.is_some() {
            return;
        }
        self.deck.fan_close_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(FAN_LINGER).await;
            let _ = this.update(cx, |this, cx| {
                if !this.deck.fan_hovered
                    && this.deck.spine_hovered.is_none()
                    && this.deck.cycling.is_none()
                {
                    this.deck.fan = None;
                    this.deck.confirm_stop = None;
                    cx.notify();
                }
            });
        }));
    }

    /// Closes the Deck fan immediately (e.g. on click, drag start, or tab switch).
    pub(super) fn dismiss_deck_fan(&mut self, cx: &mut Context<Self>) {
        self.deck.fan_close_task = None;
        self.deck.fan_hovered = false;
        self.deck.spine_hovered = None;
        self.deck.cycling = None;
        self.deck.confirm_stop = None;
        if self.deck.fan.take().is_some() {
            cx.notify();
        }
    }

    /// Opens a live attached terminal (`harness attach <UUID>`) in the peek sheet for `(tab_id, agent_id)`.
    pub(super) fn peek_deck_agent(
        &mut self,
        tab_id: TabId,
        agent_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !is_valid_agent_uuid(agent_id) {
            self.error("invalid subagent id".to_owned(), cx);
            return;
        }
        let Some(tab_index) = self.tab_index(tab_id) else {
            return;
        };
        let deck = self.tab_deck(&self.tabs[tab_index], cx);
        let Some(card) = deck.card_by_id(agent_id).cloned() else {
            return;
        };

        // Switch to the owning tab if peeking from another tab's spines.
        if self.active != tab_index {
            self.active = tab_index;
        }

        // Dismiss fan and matching needs-you pop.
        self.dismiss_deck_fan(cx);
        if self
            .deck
            .needs_you_pop
            .as_ref()
            .is_some_and(|(t, id)| *t == tab_id && id == agent_id)
        {
            self.deck.needs_you_pop = None;
        }

        // If already pinned in this tab, focus the pinned pane directly.
        if let Some(pinned) = card.pinned_pane {
            self.close_deck_peek(window, cx);
            self.focus_pane(pinned, window, cx);
            return;
        }

        // If already peeking this exact agent, simply focus it.
        if let Some(existing) = &self.deck.peek
            && existing.tab_id == tab_id
            && existing.agent_id == agent_id
        {
            existing.view.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }

        let Some(mut config) = attach_agent_config(agent_id, self.control_path.as_deref()) else {
            self.error("invalid subagent id".to_owned(), cx);
            return;
        };
        if let Some(cwd) = self
            .pane(card.owner_pane)
            .and_then(|p| p.current_cwd(cx))
            .filter(|d| d.is_dir())
        {
            config = config.cwd(cwd);
        }

        let view = match TerminalView::spawn(
            config,
            self.terminal_font.clone(),
            self.terminal_theme,
            window,
            cx,
        ) {
            Ok(view) => view,
            Err(e) => {
                self.error(format!("could not attach to subagent: {e}"), cx);
                return;
            }
        };

        let target_id = agent_id.to_owned();
        let subscription = cx.subscribe_in(
            &view,
            window,
            move |this, _, event: &TerminalViewEvent, window, cx| {
                if matches!(event, TerminalViewEvent::Exited(_))
                    && this
                        .deck
                        .peek
                        .as_ref()
                        .is_some_and(|p| p.tab_id == tab_id && p.agent_id == target_id)
                {
                    this.close_deck_peek(window, cx);
                }
            },
        );

        view.focus_handle(cx).focus(window, cx);
        self.deck.peek_generation += 1;
        self.deck.peek = Some(DeckPeek {
            tab_id,
            agent_id: agent_id.to_owned(),
            view,
            _subscription: subscription,
            generation: self.deck.peek_generation,
        });
        cx.notify();
    }

    /// Closes the live peek sheet, detaching its `harness attach` terminal, and returns focus.
    pub(super) fn close_deck_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.deck.peek.take().is_some() {
            self.deck.confirm_stop = None;
            self.focus_active_pane(window, cx);
            cx.notify();
        }
    }

    /// Sends a `__xctx_agent__:` bracketed-paste control action (`stop`)
    /// to the owner harness pane of `(tab_id, agent_id)`.
    pub(super) fn send_deck_agent_action(
        &mut self,
        tab_id: TabId,
        agent_id: &str,
        action: HarnessAgentAction,
        cx: &mut Context<Self>,
    ) {
        if !is_valid_agent_uuid(agent_id) {
            self.error("invalid subagent id".to_owned(), cx);
            return;
        }
        let Some(tab_index) = self.tab_index(tab_id) else {
            return;
        };
        let deck = self.tab_deck(&self.tabs[tab_index], cx);
        let Some(card) = deck.card_by_id(agent_id).cloned() else {
            return;
        };
        let sent = self
            .pane(card.owner_pane)
            .and_then(Pane::terminal)
            .is_some_and(|view| view.read(cx).send_agent_action(action, agent_id));
        if !sent {
            self.error(
                format!("could not send {} to subagent owner", action.as_str()),
                cx,
            );
            return;
        }
        self.deck.confirm_stop = None;
        cx.notify();
    }

    /// Requests or confirms stopping `(tab_id, agent_id)` (two-step guard so accidental clicks
    /// or `⌫` presses never kill a running agent without confirmation).
    fn request_or_confirm_stop(&mut self, tab_id: TabId, agent_id: &str, cx: &mut Context<Self>) {
        let key = (tab_id, agent_id.to_owned());
        if self.deck.confirm_stop.as_ref() == Some(&key) {
            self.send_deck_agent_action(tab_id, agent_id, HarnessAgentAction::Stop, cx);
        } else {
            self.deck.confirm_stop = Some(key);
            cx.notify();
        }
    }

    /// Pins a subagent into `dest_tab` beside `target` at `edge`, reusing the live peeked
    /// `TerminalView` when that exact agent is currently peeked (zero restart).
    pub(super) fn pin_agent_to_split(
        &mut self,
        owner_tab_id: TabId,
        agent_id: &str,
        dest_tab_id: TabId,
        target: PaneId,
        edge: DropEdge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !is_valid_agent_uuid(agent_id) {
            self.error("invalid subagent id".to_owned(), cx);
            return;
        }
        let Some(owner_index) = self.tab_index(owner_tab_id) else {
            return;
        };
        let deck = self.tab_deck(&self.tabs[owner_index], cx);
        let Some(card) = deck.card_by_id(agent_id).cloned() else {
            return;
        };
        let Some(dest_index) = self.tab_index(dest_tab_id) else {
            return;
        };

        self.dismiss_deck_fan(cx);

        // If already pinned in the destination tab, focus that pane instead of duplicating it.
        if let Some(existing) = self.tabs[dest_index]
            .panes
            .iter()
            .find_map(|(&id, p)| (p.pinned_agent_id.as_deref() == Some(agent_id)).then_some(id))
        {
            self.active = dest_index;
            self.close_deck_peek(window, cx);
            self.focus_pane(existing, window, cx);
            return;
        }

        let pane_id = PaneId(self.fresh_id());
        let Some(pane) = self.build_attached_agent_pane(pane_id, owner_tab_id, &card, window, cx)
        else {
            return;
        };

        let graft = self.tabs[dest_index]
            .tree
            .graft(target, edge, &PaneTree::new(pane_id));
        match graft {
            Ok(()) => {
                self.tabs[dest_index].panes.insert(pane_id, pane);
                self.active = dest_index;
                self.focus_active_pane(window, cx);
                cx.notify();
            }
            Err(e) => self.error(format!("cannot pin agent into split: {e}"), cx),
        }
    }

    /// Pins a subagent into a new tab at `slot` (or after the active tab when `None`).
    pub(super) fn pin_agent_to_new_tab(
        &mut self,
        owner_tab_id: TabId,
        agent_id: &str,
        slot: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !is_valid_agent_uuid(agent_id) {
            self.error("invalid subagent id".to_owned(), cx);
            return;
        }
        let Some(owner_index) = self.tab_index(owner_tab_id) else {
            return;
        };
        let deck = self.tab_deck(&self.tabs[owner_index], cx);
        let Some(card) = deck.card_by_id(agent_id).cloned() else {
            return;
        };

        self.dismiss_deck_fan(cx);

        let tab_id = TabId(self.fresh_id());
        let pane_id = PaneId(self.fresh_id());
        let Some(pane) = self.build_attached_agent_pane(pane_id, owner_tab_id, &card, window, cx)
        else {
            return;
        };

        let tab = Tab {
            id: tab_id,
            tree: PaneTree::new(pane_id),
            panes: HashMap::from([(pane_id, pane)]),
        };
        let index = slot.map(|s| s.min(self.tabs.len())).unwrap_or_else(|| {
            if self.tabs.is_empty() {
                0
            } else {
                self.active + 1
            }
        });
        self.tabs.insert(index, tab);
        self.active = index;
        self.start_error = None;
        self.focus_active_pane(window, cx);
        cx.notify();
    }

    /// Builds a `Pane` running `harness attach <UUID>`, promoting the live peeked `TerminalView`
    /// if it is already attached to `card.id()`.
    fn build_attached_agent_pane(
        &mut self,
        pane_id: PaneId,
        owner_tab_id: TabId,
        card: &DeckCard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Pane> {
        let cwd = self
            .pane(card.owner_pane)
            .and_then(|p| p.current_cwd(cx))
            .filter(|d| d.is_dir());

        let pinned_meta = Some((card.agent.id.clone(), card.display_name()));

        // Reuse the live peeked TerminalView seamlessly when pinning the currently peeked card.
        if self
            .deck
            .peek
            .as_ref()
            .is_some_and(|p| p.tab_id == owner_tab_id && p.agent_id == card.agent.id)
            && let Some(peek) = self.deck.peek.take()
        {
            return Some(self.wrap_terminal_pane(pane_id, peek.view, cwd, pinned_meta, window, cx));
        }

        let mut config = attach_agent_config(&card.agent.id, self.control_path.as_deref())?;
        if let Some(dir) = &cwd {
            config = config.cwd(dir.clone());
        }
        let view = match TerminalView::spawn(
            config,
            self.terminal_font.clone(),
            self.terminal_theme,
            window,
            cx,
        ) {
            Ok(view) => view,
            Err(e) => {
                self.error(format!("could not attach to subagent: {e}"), cx);
                return None;
            }
        };
        Some(self.wrap_terminal_pane(pane_id, view, cwd, pinned_meta, window, cx))
    }

    /// Handles a `DraggedAgent` dropped onto a pane in the active tab's `SplitView`.
    pub(super) fn drop_agent_on_pane(
        &mut self,
        dragged: &DraggedAgent,
        target: PaneId,
        edge: DropEdge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dest_tab) = self.active_tab().map(Tab::id) else {
            return;
        };
        self.pin_agent_to_split(
            TabId(dragged.tab_id),
            &dragged.agent_id,
            dest_tab,
            target,
            edge,
            window,
            cx,
        );
    }

    /// Handles a `DraggedAgent` dropped onto the tab strip (slot = new tab, join = split in tab).
    pub(super) fn drop_agent_on_bar(
        &mut self,
        dragged: &DraggedAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.tab_drop.take() {
            Some(BarTarget::Slot(slot)) => {
                self.pin_agent_to_new_tab(
                    TabId(dragged.tab_id),
                    &dragged.agent_id,
                    Some(slot),
                    window,
                    cx,
                );
            }
            Some(BarTarget::Join(dest)) => {
                let Some(target) = self
                    .tab_index(dest)
                    .map(|idx| self.tabs[idx].tree.focused())
                else {
                    return;
                };
                self.pin_agent_to_split(
                    TabId(dragged.tab_id),
                    &dragged.agent_id,
                    dest,
                    target,
                    DropEdge::Right,
                    window,
                    cx,
                );
            }
            None => {
                self.pin_agent_to_new_tab(
                    TabId(dragged.tab_id),
                    &dragged.agent_id,
                    None,
                    window,
                    cx,
                );
            }
        }
    }

    /// Re-stacks a pinned subagent pane back into the Deck by closing its attached view cleanly
    /// (the subagent keeps running in its owner harness).
    pub(super) fn restack_agent_pane(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_pinned_agent = self
            .pane(pane_id)
            .is_some_and(|p| p.pinned_agent_id.is_some());
        if is_pinned_agent {
            self.close_pane_in(pane_id, window, cx);
        }
    }

    // ── Keyboard navigation ──────────────────────────────────────────────────────────────────

    /// `⌃\`` / `⌃⇧\``: fan the active tab's Deck and step through its cards.
    pub(super) fn deck_cycle(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let tab_id = tab.id;
        let deck = self.tab_deck(tab, cx);
        let cards = deck.ordered_cards();
        if cards.is_empty() {
            cx.propagate();
            return;
        }
        let current = self
            .deck
            .cycling
            .filter(|c| c.tab_id == tab_id)
            .map(|c| c.selected);
        let Some(selected) = cycle_index(cards.len(), current, delta) else {
            return;
        };
        let selected_pile = if cards[selected].is_finished() {
            DeckPile::Done
        } else {
            DeckPile::Active
        };
        if self.deck.fan != Some(tab_id) {
            self.deck.fan_generation += 1;
        }
        self.deck.fan = Some(tab_id);
        self.deck.fan_pile = selected_pile;
        self.deck.fan_close_task = None;
        self.deck.cycling = Some(DeckCycle { tab_id, selected });
        self.deck.confirm_stop = None;
        self.dismiss_tab_card(cx);
        // Focus workspace root so `↓`, `⌫`, `Esc`, and Ctrl release are received immediately.
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Releasing `⌃` while cycling peeks the highlighted card.
    pub(super) fn deck_on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(cycle) = self.deck.cycling else {
            return;
        };
        if event.modifiers.control {
            return;
        }
        self.deck.cycling = None;
        let agent_id = self
            .tab_index(cycle.tab_id)
            .map(|idx| self.tab_deck(&self.tabs[idx], cx))
            .and_then(|d| {
                d.ordered_cards()
                    .get(cycle.selected)
                    .map(|c| c.agent.id.clone())
            });
        if let Some(id) = agent_id {
            self.peek_deck_agent(cycle.tab_id, &id, window, cx);
        } else {
            self.dismiss_deck_fan(cx);
            self.focus_active_pane(window, cx);
        }
    }

    /// Handles `↓` (pin), `⌫` (stop with confirm), `Enter` (peek), and `Esc` (dismiss) while
    /// cycling the Deck, plus `Esc` to close the peek sheet when workspace has focus.
    pub(super) fn deck_on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        if let Some(cycle) = self.deck.cycling {
            let selected_card = self
                .tab_index(cycle.tab_id)
                .map(|idx| self.tab_deck(&self.tabs[idx], cx))
                .and_then(|d| d.ordered_cards().get(cycle.selected).cloned().cloned());
            match key {
                "down" => {
                    if let Some(card) = selected_card
                        && let Some(target) = self
                            .tab_index(cycle.tab_id)
                            .map(|idx| self.tabs[idx].tree.focused())
                    {
                        self.deck.cycling = None;
                        self.pin_agent_to_split(
                            cycle.tab_id,
                            &card.agent.id,
                            cycle.tab_id,
                            target,
                            DropEdge::Right,
                            window,
                            cx,
                        );
                    }
                    cx.stop_propagation();
                    return;
                }
                "backspace" | "delete" => {
                    if let Some(card) = selected_card
                        && card.is_active()
                    {
                        self.request_or_confirm_stop(cycle.tab_id, &card.agent.id, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "enter" => {
                    if let Some(card) = selected_card {
                        self.deck.cycling = None;
                        self.peek_deck_agent(cycle.tab_id, &card.agent.id, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "escape" => {
                    self.dismiss_deck_fan(cx);
                    self.focus_active_pane(window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        if key == "escape" && self.deck.peek.is_some() {
            self.close_deck_peek(window, cx);
            cx.stop_propagation();
        }
    }

    /// `⌥1`…`⌥9`: peek card `index` of the active tab's Deck (propagates if tab has no deck).
    pub(super) fn deck_peek_shortcut(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab() else {
            cx.propagate();
            return;
        };
        let tab_id = tab.id;
        let deck = self.tab_deck(tab, cx);
        if deck.is_empty() {
            cx.propagate();
            return;
        }
        if let Some(card) = deck.card_at_shortcut(index) {
            let id = card.agent.id.clone();
            self.peek_deck_agent(tab_id, &id, window, cx);
        }
    }

    /// `⌥0`: toggle the Done pile in the active tab's Deck fan (propagates if tab has no deck).
    pub(super) fn deck_toggle_done_pile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab() else {
            cx.propagate();
            return;
        };
        let tab_id = tab.id;
        let deck = self.tab_deck(tab, cx);
        if deck.is_empty() {
            cx.propagate();
            return;
        }
        if self.deck.fan == Some(tab_id) && self.deck.fan_pile == DeckPile::Done {
            self.dismiss_deck_fan(cx);
            self.focus_active_pane(window, cx);
        } else {
            self.deck.fan = Some(tab_id);
            self.deck.fan_pile = DeckPile::Done;
            self.deck.fan_generation += 1;
            self.deck.fan_close_task = None;
            self.dismiss_tab_card(cx);
            cx.notify();
        }
    }

    /// Palette / shortcut action: pin the currently peeked or cycling card as a right split.
    pub(super) fn pin_active_deck_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(peek) = &self.deck.peek {
            let (tab_id, agent_id) = (peek.tab_id, peek.agent_id.clone());
            if let Some(target) = self.tab_index(tab_id).map(|i| self.tabs[i].tree.focused()) {
                self.pin_agent_to_split(
                    tab_id,
                    &agent_id,
                    tab_id,
                    target,
                    DropEdge::Right,
                    window,
                    cx,
                );
            }
            return;
        }
        if let Some(cycle) = self.deck.cycling
            && let Some(idx) = self.tab_index(cycle.tab_id)
        {
            let target = self.tabs[idx].tree.focused();
            let deck = self.tab_deck(&self.tabs[idx], cx);
            if let Some(card) = deck.ordered_cards().get(cycle.selected) {
                let id = card.agent.id.clone();
                self.deck.cycling = None;
                self.pin_agent_to_split(
                    cycle.tab_id,
                    &id,
                    cycle.tab_id,
                    target,
                    DropEdge::Right,
                    window,
                    cx,
                );
            }
        }
    }

    // ── Rendering: Spines on Tab ─────────────────────────────────────────────────────────────

    /// Compact stacked card spines rendered inside a tab when it owns subagents.
    ///
    /// Hovering fans the deck under the tab; clicking toggles the fan; dropping a pinned agent
    /// `DraggedPane` onto the spines re-stacks it back into the deck.
    pub(super) fn render_deck_spines(
        &self,
        tab: &Tab,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let deck = self.tab_deck(tab, cx);
        if deck.is_empty() {
            return None;
        }
        let tab_id = tab.id;
        let spines = deck.spine_order();
        let max_spines = 4;
        let shown_spines: Vec<&DeckCard> = spines
            .iter()
            .rev()
            .take(max_spines)
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let overflow = spines.len().saturating_sub(shown_spines.len());
        let done_count = deck.done_cards().len();
        let failed_count = deck.failed_count();
        let has_active = !deck.active_cards().is_empty();
        let summary = deck.summary_label();
        let fan_open = self.deck.fan == Some(tab_id);
        let spine_border = theme.surface;

        let mut stack = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .px(px(5.0))
            .h(px(20.0))
            .rounded(Theme::RADIUS_SM)
            .border_1()
            .border_color(if fan_open {
                theme.border
            } else {
                theme.border_subtle.alpha(0.75)
            })
            .bg(if fan_open {
                theme.hover
            } else {
                theme.raised.alpha(0.65)
            })
            .hover(|s| s.bg(theme.hover).border_color(theme.border));

        let spine_len = shown_spines.len();
        for (idx, card) in shown_spines.iter().enumerate() {
            let color = state_color(card.state(), theme);
            let from_front = spine_len.saturating_sub(1 + idx);
            let height = match from_front {
                0 => 14.0,
                1 => 12.0,
                _ => 10.0,
            };
            let width = if from_front == 0 { 4.5 } else { 3.5 };
            stack = stack.child(
                div()
                    .w(px(width))
                    .h(px(height))
                    .rounded(px(1.5))
                    .bg(color)
                    .border_1()
                    .border_color(spine_border.alpha(0.55))
                    .when(card.state() == HarnessAgentState::NeedsYou, |el| {
                        el.shadow(vec![Theme::glow(theme.warning.alpha(0.55), 1.0)])
                    }),
            );
        }

        if overflow > 0 {
            stack = stack.child(
                div()
                    .ml(px(1.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_subtle)
                    .child(format!("+{overflow}")),
            );
        }

        if has_active && done_count > 0 {
            let (glyph, badge_color) = if failed_count > 0 {
                (format!("×{failed_count}"), theme.danger)
            } else {
                (format!("✓{done_count}"), theme.success)
            };
            stack = stack.child(
                div()
                    .ml(px(2.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(badge_color)
                    .child(glyph),
            );
        }

        Some(
            div()
                .id(("deck-spines", tab_id.0))
                .flex()
                .flex_none()
                .items_center()
                .cursor_pointer()
                .tooltip(move |_, cx| Tooltip::view(summary.clone(), cx))
                .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                    this.deck_spine_hovered(tab_id, *hovered, window, cx);
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if this.deck.fan == Some(tab_id) {
                        this.dismiss_deck_fan(cx);
                    } else {
                        this.deck_spine_hovered(tab_id, true, window, cx);
                    }
                }))
                .on_drop(cx.listener(move |this, dragged: &DraggedPane, window, cx| {
                    this.restack_agent_pane(dragged.pane, window, cx);
                }))
                .child(stack)
                .into_any_element(),
        )
    }

    // ── Rendering: Hover Fan ─────────────────────────────────────────────────────────────────

    /// The fanned Deck popover anchored under its owning tab.
    pub(super) fn render_deck_fan(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tab_id = self.deck.fan?;
        if cx.has_active_drag() {
            return None;
        }
        let tab_index = self.tab_index(tab_id)?;
        let tab = &self.tabs[tab_index];
        let deck = self.tab_deck(tab, cx);
        if deck.is_empty() {
            return None;
        }

        let theme = Theme::of(cx);
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let height = f32::from(viewport.height);
        let fan_width = (width - 16.0).clamp(240.0, FAN_WIDTH);
        let max_list_h =
            (height - Theme::TITLE_BAR_HEIGHT.as_f32() - 156.0).clamp(112.0, FAN_LIST_MAX_HEIGHT);
        let tab_left = bar::INSET + self.tab_offset(tab_index);
        let left = tab_left.clamp(8.0, (width - fan_width - 8.0).max(8.0));

        let active_cards = deck.active_cards();
        let done_cards = deck.done_cards();
        let needs_you_count = deck.needs_you_count();
        let total_cost = deck.total_cost();
        let effective_pile = match self.deck.fan_pile {
            DeckPile::Active if active_cards.is_empty() && !done_cards.is_empty() => DeckPile::Done,
            DeckPile::Done if done_cards.is_empty() && !active_cards.is_empty() => DeckPile::Active,
            other => other,
        };
        let shown_cards: Vec<&DeckCard> = match effective_pile {
            DeckPile::Active => active_cards.clone(),
            DeckPile::Done => done_cards.clone(),
        };
        let ordered = deck.ordered_cards();
        let cycle_selected_id: Option<&str> = self
            .deck
            .cycling
            .filter(|c| c.tab_id == tab_id)
            .and_then(|c| ordered.get(c.selected))
            .map(|c| c.agent.id.as_str());

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(Theme::SPACE_2)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .min_w_0()
                    .child(
                        Icon::new(IconName::Sparkles)
                            .size(IconSize::Sm)
                            .color(theme.accent),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(Theme::TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(tab.title().to_owned()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(Theme::TEXT_XS)
                            .text_color(theme.text_subtle)
                            .child("Deck"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.0))
                    .when(needs_you_count > 0, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(Theme::RADIUS_SM)
                                .bg(theme.warning.alpha(0.16))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.warning)
                                .child(div().size(px(5.0)).rounded_full().bg(theme.warning))
                                .child(format!("{needs_you_count} needs you")),
                        )
                    })
                    .child(
                        div()
                            .text_size(Theme::TEXT_XS)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if total_cost > 0.0 {
                                theme.meta
                            } else {
                                theme.text_subtle
                            })
                            .child(format_usd(total_cost)),
                    ),
            );

        let pile_tabs = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(Theme::RADIUS_MD)
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border_subtle)
            .child(
                div()
                    .id("deck-pile-active")
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(24.0))
                    .px(px(8.0))
                    .rounded(Theme::RADIUS_SM)
                    .cursor_pointer()
                    .text_size(Theme::TEXT_XS)
                    .font_weight(if effective_pile == DeckPile::Active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if effective_pile == DeckPile::Active {
                        theme.text
                    } else {
                        theme.text_muted
                    })
                    .when(effective_pile == DeckPile::Active, |el| {
                        el.bg(theme.raised)
                            .border_1()
                            .border_color(theme.border_subtle)
                    })
                    .when(effective_pile != DeckPile::Active, |el| {
                        el.hover(|s| s.bg(theme.hover).text_color(theme.text))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.deck.fan_pile = DeckPile::Active;
                        this.deck.fan_scroll.set(0.0);
                        cx.notify();
                    }))
                    .child(format!("Active ({})", active_cards.len())),
            )
            .child(
                div()
                    .id("deck-pile-done")
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(24.0))
                    .px(px(8.0))
                    .rounded(Theme::RADIUS_SM)
                    .cursor_pointer()
                    .text_size(Theme::TEXT_XS)
                    .font_weight(if effective_pile == DeckPile::Done {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if effective_pile == DeckPile::Done {
                        theme.text
                    } else {
                        theme.text_muted
                    })
                    .when(effective_pile == DeckPile::Done, |el| {
                        el.bg(theme.raised)
                            .border_1()
                            .border_color(theme.border_subtle)
                    })
                    .when(effective_pile != DeckPile::Done, |el| {
                        el.hover(|s| s.bg(theme.hover).text_color(theme.text))
                    })
                    .tooltip(|_, cx| Tooltip::with_keys("Toggle done pile", Some("⌥0"), cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.deck.fan_pile = DeckPile::Done;
                        this.deck.fan_scroll.set(0.0);
                        cx.notify();
                    }))
                    .child(format!("Done ({})", done_cards.len())),
            );

        let mut list = div().flex().flex_col().gap(px(6.0));
        if shown_cards.is_empty() {
            list = list.child(
                div()
                    .py(px(16.0))
                    .text_center()
                    .text_size(Theme::TEXT_XS)
                    .text_color(theme.text_subtle)
                    .child("No agents in this pile"),
            );
        } else {
            for card in &shown_cards {
                let shortcut_slot = ordered
                    .iter()
                    .position(|c| c.id() == card.id())
                    .filter(|&pos| pos < 9);
                let highlighted = cycle_selected_id == Some(card.agent.id.as_str());
                list = list.child(self.render_deck_card(
                    tab_id,
                    card,
                    shortcut_slot,
                    highlighted,
                    &theme,
                    cx,
                ));
            }
        }

        let max_scroll = ((shown_cards.len() as f32 * 96.0) - max_list_h).max(0.0);
        let scroll_offset = self.deck.fan_scroll.get().clamp(0.0, max_scroll);
        if (scroll_offset - self.deck.fan_scroll.get()).abs() > f32::EPSILON {
            self.deck.fan_scroll.set(scroll_offset);
        }
        let scrollable_list = div()
            .id("deck-fan-list")
            .relative()
            .max_h(px(max_list_h))
            .overflow_hidden()
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                let dy = f32::from(event.delta.pixel_delta(px(16.0)).y);
                let next = (this.deck.fan_scroll.get() - dy).clamp(0.0, max_scroll);
                this.deck.fan_scroll.set(next);
                cx.stop_propagation();
                cx.notify();
            }))
            .child(div().mt(px(-scroll_offset)).child(list));

        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .pt(px(6.0))
            .border_t_1()
            .border_color(theme.border_subtle)
            .text_size(Theme::TEXT_XS)
            .text_color(theme.text_subtle)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(Keycap::new("⌃`"))
                    .child("cycle")
                    .child(Keycap::new("↓"))
                    .child("pin")
                    .child(Keycap::new("⌫"))
                    .child("stop"),
            )
            .when(fan_width >= 304.0, |el| el.child("Drag to split"));

        let panel = div()
            .id("deck-fan-panel")
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(10.0))
            .w(px(fan_width))
            .rounded(Theme::RADIUS_LG)
            .border_1()
            .border_color(theme.border)
            .bg(theme.overlay)
            .shadow(card_shadow())
            .on_hover(cx.listener(|this, hovered: &bool, window, cx| {
                this.deck_fan_hovered(*hovered, window, cx);
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(pile_tabs)
            .child(scrollable_list)
            .child(footer);

        let wrapped = div()
            .absolute()
            .top(Theme::TITLE_BAR_HEIGHT + px(4.0))
            .left(px(left))
            .occlude()
            .child(panel);

        if MotionSettings::is_reduced(cx) {
            Some(wrapped.into_any_element())
        } else {
            let top = Theme::TITLE_BAR_HEIGHT + px(4.0);
            Some(
                wrapped
                    .with_animation(
                        ("deck-fan", self.deck.fan_generation),
                        Animation::new(Duration::from_millis(150)).with_easing(ease_out_quint),
                        move |el, t| el.opacity(t).top(top - px(6.0 * (1.0 - t))),
                    )
                    .into_any_element(),
            )
        }
    }

    fn render_deck_card(
        &self,
        tab_id: TabId,
        card: &DeckCard,
        shortcut_slot: Option<usize>,
        highlighted: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let color = state_color(card.state(), theme);
        let agent_id = card.agent.id.clone();
        let headline = card.headline();
        let detail = card.detail();
        let cost = format_usd(card.agent.cost);
        let has_cost = card.agent.cost > 0.0;
        let status_label = card.state().label();
        let kind_label = card.kind_label();
        let summary = card.accessible_summary();
        let confirming_stop = self
            .deck
            .confirm_stop
            .as_ref()
            .is_some_and(|(t, id)| *t == tab_id && id == &agent_id);
        let pinned = card.pinned_pane.is_some();
        let needs_you = card.state() == HarnessAgentState::NeedsYou;

        let drag_payload = DraggedAgent {
            tab_id: tab_id.0,
            agent_id: agent_id.clone(),
            title: SharedString::from(headline.clone()),
            detail: SharedString::from(format!("{status_label} · {kind_label} · {cost}")),
        };
        let drag_title = headline.clone();
        let drag_detail = format!("{status_label} · {kind_label} · {cost}");

        let mut meta = div().flex().flex_none().items_center().gap(px(5.0)).child(
            div()
                .text_size(Theme::TEXT_XS)
                .font_weight(FontWeight::MEDIUM)
                .text_color(if has_cost {
                    theme.meta
                } else {
                    theme.text_subtle
                })
                .child(cost),
        );
        if let Some(slot) = shortcut_slot {
            meta = meta.child(Keycap::new(format!("⌥{}", slot + 1)));
        }

        let top_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(px(6.0))
                    .min_w_0()
                    .child(div().size(px(7.0)).flex_none().rounded_full().bg(color))
                    .child(
                        div()
                            .truncate()
                            .text_size(Theme::TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(headline),
                    ),
            )
            .child(meta);

        let badges_row = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(5.0))
            .child(render_status_badge(card.state(), theme))
            .child(render_type_badge(card.is_coding(), false, theme))
            .when_some(card.agent.diff_stat.clone(), |row, stat| {
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(Theme::RADIUS_SM)
                        .bg(theme.surface)
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.meta)
                        .child(stat),
                )
            })
            .when(pinned, |row| {
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(3.0))
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(Theme::RADIUS_SM)
                        .bg(theme.surface)
                        .border_1()
                        .border_color(theme.border)
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_muted)
                        .child(
                            Icon::new(IconName::Columns2)
                                .size(IconSize::Xs)
                                .color(theme.text_muted),
                        )
                        .child("Pinned"),
                )
            });

        let mut primary_actions = div().flex().items_center().gap(px(4.0));

        // Peek / Focus button
        let peek_id = agent_id.clone();
        primary_actions = primary_actions.child(
            Button::new(
                SharedString::from(format!("deck-peek-btn-{agent_id}")),
                if pinned { "Focus" } else { "Peek" },
            )
            .icon(IconName::Terminal)
            .variant(if needs_you && !pinned {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            })
            .size(ButtonSize::Compact)
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.peek_deck_agent(tab_id, &peek_id, window, cx);
            })),
        );

        // Pin split button (when not already pinned)
        if !pinned {
            let pin_id = agent_id.clone();
            primary_actions = primary_actions.child(
                Button::new(
                    SharedString::from(format!("deck-pin-btn-{agent_id}")),
                    "Pin",
                )
                .icon(IconName::Columns2)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Compact)
                .tooltip("Pin as split pane")
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if let Some(target) =
                        this.tab_index(tab_id).map(|i| this.tabs[i].tree.focused())
                    {
                        this.pin_agent_to_split(
                            tab_id,
                            &pin_id,
                            tab_id,
                            target,
                            DropEdge::Right,
                            window,
                            cx,
                        );
                    }
                })),
            );
        }

        let mut trailing_actions = div().flex().items_center().gap(px(4.0));
        if card.is_active() {
            if confirming_stop {
                let stop_id = agent_id.clone();
                trailing_actions = trailing_actions
                    .child(
                        Button::new(
                            SharedString::from(format!("deck-stop-confirm-{agent_id}")),
                            "Confirm stop",
                        )
                        .icon(IconName::Stop)
                        .variant(ButtonVariant::Danger)
                        .size(ButtonSize::Compact)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.send_deck_agent_action(
                                tab_id,
                                &stop_id,
                                HarnessAgentAction::Stop,
                                cx,
                            );
                        })),
                    )
                    .child(
                        Button::new(
                            SharedString::from(format!("deck-stop-cancel-{agent_id}")),
                            "Cancel",
                        )
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Compact)
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.deck.confirm_stop = None;
                            cx.notify();
                        })),
                    );
            } else {
                let stop_id = agent_id.clone();
                trailing_actions = trailing_actions.child(
                    Button::new(
                        SharedString::from(format!("deck-stop-btn-{agent_id}")),
                        "Stop",
                    )
                    .icon(IconName::Stop)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Compact)
                    .tooltip("Stop subagent (asks to confirm)")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.request_or_confirm_stop(tab_id, &stop_id, cx);
                    })),
                );
            }
        }

        let actions = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.0))
            .pt(px(2.0))
            .child(primary_actions)
            .child(trailing_actions);

        let live_activity = card
            .agent
            .activity
            .clone()
            .filter(|_| card.state() == HarnessAgentState::Running);

        let body = div()
            .flex()
            .flex_1()
            .flex_col()
            .min_w_0()
            .gap(px(5.0))
            .child(top_row)
            .child(badges_row)
            .when_some(live_activity, |el, text| {
                el.child(
                    div()
                        .truncate()
                        .text_size(Theme::TEXT_XS)
                        .text_color(theme.accent)
                        .child(format!("▸ {text}")),
                )
            })
            .when_some(detail, |el, text| {
                el.child(
                    div()
                        .truncate()
                        .text_size(Theme::TEXT_XS)
                        .text_color(if needs_you {
                            theme.text
                        } else {
                            theme.text_muted
                        })
                        .child(text),
                )
            })
            .child(actions);

        let click_id = agent_id.clone();
        div()
            .id(SharedString::from(format!("deck-card-{agent_id}")))
            .flex()
            .items_stretch()
            .gap(px(8.0))
            .p(px(8.0))
            .rounded(Theme::RADIUS_MD)
            .border_1()
            .border_color(if highlighted {
                theme.accent
            } else if needs_you {
                theme.warning.alpha(0.65)
            } else if pinned {
                theme.border_subtle
            } else {
                theme.border
            })
            .bg(if highlighted {
                theme.selection
            } else if pinned {
                theme.surface.opacity(0.75)
            } else {
                theme.raised
            })
            .hover(|s| s.bg(theme.hover))
            .cursor_pointer()
            .tooltip(move |_, cx| Tooltip::view(summary.clone(), cx))
            .on_drag(drag_payload, move |_, _, _, cx| {
                let title = drag_title.clone();
                let detail = drag_detail.clone();
                cx.new(|_| DragPreview::new(IconName::Sparkles, title).detail(detail))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.peek_deck_agent(tab_id, &click_id, window, cx);
            }))
            .child(div().w(px(3.0)).flex_none().rounded_full().bg(color))
            .child(body)
            .into_any_element()
    }

    // ── Rendering: Needs-You Attention Pop ───────────────────────────────────────────────────

    /// Non-focus-stealing attention pop when a subagent transitions into `NeedsYou`.
    pub(super) fn render_needs_you_pop(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Don't overlap an open fan or peek sheet.
        if self.deck.fan.is_some() || self.deck.peek.is_some() {
            return None;
        }
        let (tab_id, agent_id) = self.deck.needs_you_pop.as_ref()?;
        let tab_index = self.tab_index(*tab_id)?;
        let deck = self.tab_deck(&self.tabs[tab_index], cx);
        let card = deck.card_by_id(agent_id)?;
        if card.state() != HarnessAgentState::NeedsYou {
            return None;
        }

        let theme = Theme::of(cx);
        let width = f32::from(window.viewport_size().width);
        let pop_width = (width - 16.0).clamp(240.0, POP_WIDTH);
        let tab_left = bar::INSET + self.tab_offset(tab_index);
        let left = tab_left.clamp(8.0, (width - pop_width - 8.0).max(8.0));

        let tab_id = *tab_id;
        let peek_id = card.agent.id.clone();
        let pin_id = card.agent.id.clone();
        let headline = card.headline();
        let detail = card.detail();
        let cost = format_usd(card.agent.cost);
        let has_cost = card.agent.cost > 0.0;

        let pop = div()
            .id("deck-needs-you-pop")
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(10.0))
            .w(px(pop_width))
            .rounded(Theme::RADIUS_LG)
            .border_1()
            .border_color(theme.warning)
            .bg(theme.overlay)
            .shadow(card_shadow())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .gap(px(6.0))
                            .min_w_0()
                            .child(
                                div()
                                    .size(px(8.0))
                                    .flex_none()
                                    .rounded_full()
                                    .bg(theme.warning),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(Theme::TEXT_SM)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text)
                                    .child(headline),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(Theme::TEXT_XS)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if has_cost {
                                theme.meta
                            } else {
                                theme.text_subtle
                            })
                            .child(cost),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(render_status_badge(card.state(), &theme))
                    .child(render_type_badge(card.is_coding(), false, &theme)),
            )
            .when_some(detail, |el, text| {
                el.child(
                    div()
                        .truncate()
                        .text_size(Theme::TEXT_XS)
                        .text_color(theme.text_muted)
                        .child(text),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        Button::new("pop-peek", "Peek & answer")
                            .icon(IconName::Terminal)
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.peek_deck_agent(tab_id, &peek_id, window, cx);
                            })),
                    )
                    .child(
                        Button::new("pop-pin", "Pin")
                            .icon(IconName::Columns2)
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.deck.needs_you_pop = None;
                                if let Some(target) =
                                    this.tab_index(tab_id).map(|i| this.tabs[i].tree.focused())
                                {
                                    this.pin_agent_to_split(
                                        tab_id,
                                        &pin_id,
                                        tab_id,
                                        target,
                                        DropEdge::Right,
                                        window,
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        Button::new("pop-dismiss", "")
                            .icon(IconName::Close)
                            .tooltip("Dismiss")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.deck.needs_you_pop = None;
                                cx.notify();
                            })),
                    ),
            );

        let top = Theme::TITLE_BAR_HEIGHT + px(4.0);
        let wrapper = div()
            .absolute()
            .top(top)
            .left(px(left))
            .occlude()
            .child(pop);

        if MotionSettings::is_reduced(cx) {
            Some(wrapper.into_any_element())
        } else {
            Some(
                wrapper
                    .with_animation(
                        SharedString::from(format!("deck-pop-{agent_id}")),
                        spring_animation(SPRING_BOUNCY),
                        move |el, delta| {
                            el.opacity(opacity_for((delta * 2.0).min(1.0)))
                                .top(top - offset_px(12.0, delta))
                        },
                    )
                    .into_any_element(),
            )
        }
    }

    // ── Rendering: Live Attached Terminal Peek Sheet ─────────────────────────────────────────

    /// Live attached terminal sheet (`harness attach <UUID>`) dropped over the top of the workspace.
    pub(super) fn render_deck_peek(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let peek = self.deck.peek.as_ref()?;
        let tab_index = self.tab_index(peek.tab_id)?;
        let deck = self.tab_deck(&self.tabs[tab_index], cx);
        let card = deck.card_by_id(&peek.agent_id)?;

        let theme = Theme::of(cx);
        let color = state_color(card.state(), &theme);
        let tab_id = peek.tab_id;
        let agent_id = peek.agent_id.clone();
        let headline = card.headline();
        let detail = card.detail();
        let cost = format_usd(card.agent.cost);
        let has_cost = card.agent.cost > 0.0;
        let status_label = card.state().label();
        let kind_label = card.kind_label();
        let confirming_stop = self
            .deck
            .confirm_stop
            .as_ref()
            .is_some_and(|(t, id)| *t == tab_id && id == &agent_id);

        let viewport = window.viewport_size();
        let viewport_w = f32::from(viewport.width);
        let viewport_h = f32::from(viewport.height);
        let body_h = (viewport_h - Theme::TITLE_BAR_HEIGHT.as_f32()).max(160.0);
        let sheet_h = (body_h * PEEK_HEIGHT_SHARE).clamp(160.0, 480.0).min(body_h);
        let compact_header = viewport_w < 520.0;
        let icon_only_type = viewport_w < 460.0;

        let drag_payload = DraggedAgent {
            tab_id: tab_id.0,
            agent_id: agent_id.clone(),
            title: SharedString::from(headline.clone()),
            detail: SharedString::from(format!("{status_label} · {kind_label} · {cost}")),
        };
        let drag_title = headline.clone();
        let drag_detail = format!("{status_label} · {kind_label} · {cost}");

        let pin_split_id = agent_id.clone();
        let pin_tab_id = agent_id.clone();

        let mut header_actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.0))
            .child(
                Button::new(
                    "peek-pin-split",
                    if compact_header { "Pin" } else { "Pin split" },
                )
                .icon(IconName::Columns2)
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Compact)
                .tooltip("Pin as a split pane (or drag this bar onto a pane)")
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if let Some(target) =
                        this.tab_index(tab_id).map(|i| this.tabs[i].tree.focused())
                    {
                        this.pin_agent_to_split(
                            tab_id,
                            &pin_split_id,
                            tab_id,
                            target,
                            DropEdge::Right,
                            window,
                            cx,
                        );
                    }
                })),
            )
            .child(
                Button::new("peek-pin-tab", "")
                    .icon(IconName::ExternalLink)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Compact)
                    .tooltip("Open in new tab")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.pin_agent_to_new_tab(tab_id, &pin_tab_id, None, window, cx);
                    })),
            );

        if card.is_active() {
            if confirming_stop {
                let stop_id = agent_id.clone();
                header_actions = header_actions
                    .child(
                        Button::new("peek-stop-confirm", "Confirm stop")
                            .icon(IconName::Stop)
                            .variant(ButtonVariant::Danger)
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.send_deck_agent_action(
                                    tab_id,
                                    &stop_id,
                                    HarnessAgentAction::Stop,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new("peek-stop-cancel", "Cancel")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Compact)
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.deck.confirm_stop = None;
                                cx.notify();
                            })),
                    );
            } else {
                let stop_id = agent_id.clone();
                header_actions = header_actions.child(
                    Button::new("peek-stop", "Stop")
                        .icon(IconName::Stop)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Compact)
                        .tooltip("Stop subagent")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.request_or_confirm_stop(tab_id, &stop_id, cx);
                        })),
                );
            }
        }

        header_actions = header_actions.child(
            Button::new("peek-close", "")
                .icon(IconName::Close)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Compact)
                .tooltip_with_keys("Return to deck", Some("Esc"))
                .on_click(cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_deck_peek(window, cx);
                })),
        );

        let header = div()
            .id("deck-peek-header")
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(Theme::SPACE_2)
            .h(px(36.0))
            .px(Theme::SPACE_3)
            .bg(theme.raised)
            .border_b_1()
            .border_color(theme.border_subtle)
            .cursor_grab()
            .on_drag(drag_payload, move |_, _, _, cx| {
                let title = drag_title.clone();
                let detail = drag_detail.clone();
                cx.new(|_| DragPreview::new(IconName::Sparkles, title).detail(detail))
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(px(6.0))
                    .min_w_0()
                    .child(div().size(px(8.0)).flex_none().rounded_full().bg(color))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(Theme::TEXT_SM)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text)
                            .child(headline),
                    )
                    .child(render_status_badge(card.state(), &theme))
                    .child(render_type_badge(card.is_coding(), icon_only_type, &theme))
                    .when_some(card.agent.diff_stat.clone(), |row, stat| {
                        row.child(
                            div()
                                .flex_none()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(Theme::RADIUS_SM)
                                .bg(theme.surface)
                                .border_1()
                                .border_color(theme.border)
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.meta)
                                .child(stat),
                        )
                    })
                    .when(!compact_header, |row| {
                        let subtitle = card
                            .agent
                            .activity
                            .clone()
                            .filter(|_| card.state() == HarnessAgentState::Running)
                            .map(|a| format!("▸ {a}"))
                            .or(detail);
                        row.when_some(subtitle, |row, text| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(Theme::TEXT_XS)
                                    .text_color(theme.text_muted)
                                    .child(text),
                            )
                        })
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_size(Theme::TEXT_XS)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if has_cost {
                                theme.meta
                            } else {
                                theme.text_subtle
                            })
                            .child(cost),
                    ),
            )
            .child(header_actions);

        let terminal_body = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .pl(Theme::SPACE_2)
            .pt(Theme::SPACE_1)
            .bg(theme.surface)
            .child(
                peek.view
                    .clone()
                    .cached(StyleRefinement::default().size_full()),
            );

        let sheet = div()
            .id("deck-peek-sheet")
            .flex()
            .flex_col()
            .w_full()
            .h(px(sheet_h))
            .bg(theme.surface)
            .border_b_1()
            .border_color(theme.border_strong)
            .shadow(card_shadow())
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(terminal_body);

        let animated_sheet: AnyElement = if MotionSettings::is_reduced(cx) {
            sheet.into_any_element()
        } else {
            sheet
                .with_animation(
                    ("deck-peek-enter", peek.generation),
                    spring_animation(SPRING_SNAPPY),
                    |el, delta| {
                        el.opacity(opacity_for((delta * 2.0).min(1.0)))
                            .mt(-offset_px(18.0, delta))
                    },
                )
                .into_any_element()
        };

        // Full-body backdrop below the title bar: clicking outside the sheet dismisses it.
        Some(
            div()
                .id("deck-peek-scrim")
                .absolute()
                .top(Theme::TITLE_BAR_HEIGHT)
                .left_0()
                .right_0()
                .bottom_0()
                .bg(theme.scrim.opacity(0.45))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.close_deck_peek(window, cx);
                    }),
                )
                .child(animated_sheet)
                .into_any_element(),
        )
    }
}
