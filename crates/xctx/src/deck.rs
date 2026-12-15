//! Window-free state and rules for the per-tab subagent Deck: aggregating snapshots from each
//! tab's parent harness panes, ordering state spines, tracking `needs-you` transitions,
//! keyboard cycling, USD cost formatting, and building UUID-validated `harness attach <UUID>`
//! launch configs with no shell interpolation.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use xctx_layout::PaneId;
use xctx_term::{HarnessAgent, HarnessAgentState, TerminalConfig, is_valid_agent_uuid};

use crate::tabs::TabId;

/// One card in a tab's Deck, linking a subagent snapshot to its owner harness pane and any pane
/// where the subagent is currently pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeckCard {
    /// The parent harness pane that owns this subagent and receives `__xctx_agent__:` actions.
    pub(crate) owner_pane: PaneId,
    /// Latest snapshot reported over `OSC 7772;agents`.
    pub(crate) agent: HarnessAgent,
    /// The pane in the tab's layout currently attached to this subagent, if pinned.
    pub(crate) pinned_pane: Option<PaneId>,
}

impl DeckCard {
    pub(crate) fn id(&self) -> &str {
        &self.agent.id
    }

    /// Display name: the agent's name, or the first 8 characters of its UUID when unnamed.
    pub(crate) fn display_name(&self) -> String {
        let trimmed = self.agent.name.trim();
        if !trimmed.is_empty() {
            trimmed.to_owned()
        } else {
            self.agent.id.chars().take(8).collect()
        }
    }

    /// Task description, with a readable fallback when empty.
    pub(crate) fn task_summary(&self) -> &str {
        let trimmed = self.agent.task.trim();
        if trimmed.is_empty() {
            "No task description"
        } else {
            trimmed
        }
    }

    pub(crate) fn state(&self) -> HarnessAgentState {
        self.agent.state
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.agent.state.is_finished()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.agent.state.is_active()
    }

    /// Accessible one-line summary combining name, status, task, and USD cost.
    pub(crate) fn accessible_summary(&self) -> String {
        format!(
            "{} — {} · {} · {}",
            self.display_name(),
            self.agent.state.label(),
            self.task_summary(),
            format_usd(self.agent.cost),
        )
    }
}

/// Which pile the Deck fan currently highlights.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum DeckPile {
    /// Live agents (`running`, `needs-you`).
    #[default]
    Active,
    /// Finished agents (`done`, `failed`, `stopped`) awaiting merge or discard.
    Done,
}

/// Aggregated live subagent Deck for one tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TabDeck {
    pub(crate) cards: Vec<DeckCard>,
}

impl TabDeck {
    /// Builds a tab's Deck from `(pane_id, reported_agents, pinned_agent_uuid)` triples.
    ///
    /// Non-UUID ids are ignored defensively; duplicate ids keep the last snapshot while
    /// preserving first-seen order.
    pub(crate) fn from_panes<'a>(
        panes: impl IntoIterator<Item = (PaneId, &'a [HarnessAgent], Option<&'a str>)>,
    ) -> Self {
        let mut pinned_by_agent: HashMap<&'a str, PaneId> = HashMap::new();
        let mut raw_cards: Vec<(PaneId, &'a HarnessAgent)> = Vec::new();
        for (pane_id, agents, pinned) in panes {
            if let Some(agent_id) = pinned
                && is_valid_agent_uuid(agent_id)
            {
                pinned_by_agent.insert(agent_id, pane_id);
            }
            for agent in agents {
                if is_valid_agent_uuid(&agent.id) {
                    raw_cards.push((pane_id, agent));
                }
            }
        }

        let mut cards: Vec<DeckCard> = Vec::with_capacity(raw_cards.len());
        let mut index_by_id: HashMap<&'a str, usize> = HashMap::new();
        for (owner_pane, agent) in raw_cards {
            let pinned_pane = pinned_by_agent.get(agent.id.as_str()).copied();
            let card = DeckCard {
                owner_pane,
                agent: agent.clone(),
                pinned_pane,
            };
            if let Some(&slot) = index_by_id.get(agent.id.as_str()) {
                cards[slot] = card;
            } else {
                index_by_id.insert(agent.id.as_str(), cards.len());
                cards.push(card);
            }
        }
        Self { cards }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    /// Active agents (`running` and `needs-you`), with `needs-you` cards ordered first.
    pub(crate) fn active_cards(&self) -> Vec<&DeckCard> {
        let mut active: Vec<&DeckCard> = self.cards.iter().filter(|c| c.is_active()).collect();
        active.sort_by_key(|c| std::cmp::Reverse(c.state().priority()));
        active
    }

    /// Finished agents (`done`, `failed`, `stopped`) in the Done pile.
    pub(crate) fn done_cards(&self) -> Vec<&DeckCard> {
        self.cards.iter().filter(|c| c.is_finished()).collect()
    }

    /// Cards in keyboard-navigation order: active cards (`needs-you` first, then `running`),
    /// followed by finished cards in the Done pile.
    pub(crate) fn ordered_cards(&self) -> Vec<&DeckCard> {
        let mut out = self.active_cards();
        out.extend(self.done_cards());
        out
    }

    /// Cards in spine-stacking order (back to front), so the highest-priority card sits in front.
    pub(crate) fn spine_order(&self) -> Vec<&DeckCard> {
        let mut spines: Vec<&DeckCard> = self.cards.iter().filter(|c| c.is_active()).collect();
        if spines.is_empty() {
            spines = self.cards.iter().collect();
        }
        spines.sort_by_key(|c| c.state().priority());
        spines
    }

    pub(crate) fn card_by_id(&self, id: &str) -> Option<&DeckCard> {
        self.cards.iter().find(|c| c.agent.id == id)
    }

    /// Card at 0-based shortcut slot (`⌥1`..`⌥9`).
    pub(crate) fn card_at_shortcut(&self, index: usize) -> Option<&DeckCard> {
        self.ordered_cards().into_iter().nth(index)
    }

    pub(crate) fn total_cost(&self) -> f64 {
        self.cards
            .iter()
            .map(|c| c.agent.cost)
            .filter(|c| c.is_finite() && *c >= 0.0)
            .sum()
    }

    pub(crate) fn needs_you_count(&self) -> usize {
        self.cards
            .iter()
            .filter(|c| c.state() == HarnessAgentState::NeedsYou)
            .count()
    }

    pub(crate) fn running_count(&self) -> usize {
        self.cards
            .iter()
            .filter(|c| c.state() == HarnessAgentState::Running)
            .count()
    }

    pub(crate) fn failed_count(&self) -> usize {
        self.cards
            .iter()
            .filter(|c| c.state() == HarnessAgentState::Failed)
            .count()
    }

    /// Concise accessible summary for tooltips and headers (e.g. `3 agents · 1 needs you · $0.08`).
    pub(crate) fn summary_label(&self) -> String {
        let total = self.cards.len();
        let noun = if total == 1 { "agent" } else { "agents" };
        let mut parts = vec![format!("{total} {noun}")];
        let needs = self.needs_you_count();
        let running = self.running_count();
        let done = self.done_cards().len();
        if needs > 0 {
            parts.push(format!("{needs} needs you"));
        }
        if running > 0 {
            parts.push(format!("{running} running"));
        }
        if done > 0 {
            parts.push(format!("{done} done"));
        }
        parts.push(format_usd(self.total_cost()));
        parts.join(" · ")
    }
}

/// Tracks subagent states across updates so newly entering `NeedsYou` triggers a one-shot
/// non-focus-stealing attention pop without re-popping dismissed cards.
#[derive(Debug, Default)]
pub(crate) struct DeckAttentionTracker {
    seen: HashMap<(TabId, String), HarnessAgentState>,
}

impl DeckAttentionTracker {
    /// Reconciles against the current per-tab decks and returns every `(tab_id, agent_id)` that
    /// newly transitioned into [`HarnessAgentState::NeedsYou`].
    pub(crate) fn reconcile(&mut self, decks: &[(TabId, TabDeck)]) -> Vec<(TabId, String)> {
        let mut live: HashSet<(TabId, String)> = HashSet::new();
        let mut newly_needs_you = Vec::new();
        for (tab_id, deck) in decks {
            for card in &deck.cards {
                let key = (*tab_id, card.agent.id.clone());
                let prev = self.seen.insert(key.clone(), card.state());
                if card.state() == HarnessAgentState::NeedsYou
                    && prev != Some(HarnessAgentState::NeedsYou)
                {
                    newly_needs_you.push(key.clone());
                }
                live.insert(key);
            }
        }
        self.seen.retain(|key, _| live.contains(key));
        newly_needs_you
    }
}

/// Steps a selection index by `delta` with wrap-around over `len` cards.
pub(crate) fn cycle_index(len: usize, current: Option<usize>, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let next = match current {
        Some(idx) => ((idx.min(len - 1)) as isize + delta).rem_euclid(len as isize) as usize,
        None if delta < 0 => len - 1,
        None => 0,
    };
    Some(next)
}

/// Formats a USD cost cleanly for Deck cards, headers, and tooltips.
pub(crate) fn format_usd(cost: f64) -> String {
    if !cost.is_finite() || cost <= 0.0 {
        return "$0.00".to_owned();
    }
    if cost < 0.01 {
        format!("${cost:.4}")
    } else {
        format!("${cost:.2}")
    }
}

/// Builds the direct `TerminalConfig` to run `harness attach <UUID>` with no shell interpolation.
///
/// Returns `None` if `agent_id` is not a valid canonical UUID.
pub(crate) fn attach_agent_config(
    agent_id: &str,
    control_path: Option<&Path>,
) -> Option<TerminalConfig> {
    if !is_valid_agent_uuid(agent_id) {
        return None;
    }
    // A direct PTY launch never sources the shell startup file that sets PATH.
    let program = xctx_shell::bundled_dir()
        .map(|dir| dir.join("bin/harness"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| "harness".into());
    let mut config =
        TerminalConfig::new(program.to_string_lossy().into_owned()).args(["attach", agent_id]);
    if let Some(path) = control_path {
        config = config
            .env("XCTX_CONTROL", path.to_string_lossy())
            .env("BROWSER", "harness browser open");
    }
    Some(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID_A: &str = "11111111-2222-3333-4444-555555555555";
    const UUID_B: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    const UUID_C: &str = "01234567-89ab-cdef-0123-456789abcdef";

    fn agent(
        id: &str,
        name: &str,
        task: &str,
        state: HarnessAgentState,
        cost: f64,
    ) -> HarnessAgent {
        HarnessAgent {
            id: id.into(),
            name: name.into(),
            task: task.into(),
            state,
            cost,
        }
    }

    #[test]
    fn aggregates_deduplicates_orders_spines_and_tracks_pinned_panes() {
        let a = agent(
            UUID_A,
            "auth",
            "JWT refresh",
            HarnessAgentState::Running,
            0.03,
        );
        let b = agent(
            UUID_B,
            "db",
            "Approve migration",
            HarnessAgentState::NeedsYou,
            0.05,
        );
        let c = agent(UUID_C, "tests", "Run suite", HarnessAgentState::Done, 0.01);
        let invalid = agent(
            "not-a-uuid",
            "bad",
            "ignore",
            HarnessAgentState::Running,
            9.99,
        );

        let pane1_agents = [a.clone(), b.clone(), invalid];
        let pane2_agents = [c.clone()];

        let deck = TabDeck::from_panes([
            (PaneId(1), pane1_agents.as_slice(), None),
            (PaneId(2), pane2_agents.as_slice(), Some(UUID_A)),
        ]);

        assert_eq!(deck.cards.len(), 3);
        assert_eq!(
            deck.card_by_id(UUID_A).unwrap().pinned_pane,
            Some(PaneId(2))
        );
        assert_eq!(deck.card_by_id(UUID_B).unwrap().pinned_pane, None);

        // Active cards put needs-you first; done pile holds finished cards.
        let active: Vec<&str> = deck.active_cards().into_iter().map(DeckCard::id).collect();
        assert_eq!(active, vec![UUID_B, UUID_A]);
        let done: Vec<&str> = deck.done_cards().into_iter().map(DeckCard::id).collect();
        assert_eq!(done, vec![UUID_C]);

        // Spine order draws highest priority (needs-you) last so it sits in front.
        let spines: Vec<&str> = deck.spine_order().into_iter().map(DeckCard::id).collect();
        assert_eq!(spines, vec![UUID_A, UUID_B]);

        // Shortcut order is active (needs-you first) then done pile.
        assert_eq!(deck.card_at_shortcut(0).unwrap().id(), UUID_B);
        assert_eq!(deck.card_at_shortcut(1).unwrap().id(), UUID_A);
        assert_eq!(deck.card_at_shortcut(2).unwrap().id(), UUID_C);
        assert_eq!(deck.card_at_shortcut(3), None);

        assert!((deck.total_cost() - 0.09).abs() < 1e-9);
        assert_eq!(
            deck.summary_label(),
            "3 agents · 1 needs you · 1 running · 1 done · $0.09"
        );
    }

    #[test]
    fn needs_you_tracker_pops_only_on_transition_and_resets_when_resolved() {
        let mut tracker = DeckAttentionTracker::default();
        let tab = TabId(1);

        let running = [agent(
            UUID_A,
            "auth",
            "work",
            HarnessAgentState::Running,
            0.01,
        )];
        let d1 = TabDeck::from_panes([(PaneId(1), running.as_slice(), None)]);
        assert!(tracker.reconcile(&[(tab, d1)]).is_empty());

        let needs = [agent(
            UUID_A,
            "auth",
            "confirm?",
            HarnessAgentState::NeedsYou,
            0.02,
        )];
        let d2 = TabDeck::from_panes([(PaneId(1), needs.as_slice(), None)]);
        assert_eq!(
            tracker.reconcile(&[(tab, d2.clone())]),
            vec![(tab, UUID_A.into())]
        );

        // Staying in needs-you does not re-trigger the pop.
        assert!(tracker.reconcile(&[(tab, d2)]).is_empty());

        // Returning to running and later back to needs-you pops again.
        let d3 = TabDeck::from_panes([(PaneId(1), running.as_slice(), None)]);
        assert!(tracker.reconcile(&[(tab, d3)]).is_empty());
        let d4 = TabDeck::from_panes([(PaneId(1), needs.as_slice(), None)]);
        assert_eq!(tracker.reconcile(&[(tab, d4)]).len(), 1);
    }

    #[test]
    fn cycle_index_wraps_both_directions() {
        assert_eq!(cycle_index(0, None, 1), None);
        assert_eq!(cycle_index(3, None, 1), Some(0));
        assert_eq!(cycle_index(3, None, -1), Some(2));
        assert_eq!(cycle_index(3, Some(2), 1), Some(0));
        assert_eq!(cycle_index(3, Some(0), -1), Some(2));
    }

    #[test]
    fn formats_usd_and_validates_attach_config_without_shell_interpolation() {
        assert_eq!(format_usd(0.0), "$0.00");
        assert_eq!(format_usd(-0.5), "$0.00");
        assert_eq!(format_usd(f64::NAN), "$0.00");
        assert_eq!(format_usd(0.0042), "$0.0042");
        assert_eq!(format_usd(0.125), "$0.12");
        assert_eq!(format_usd(1.5), "$1.50");

        let cfg = attach_agent_config(UUID_A, Some(Path::new("/tmp/xctx.sock"))).unwrap();
        assert!(Path::new(&cfg.program).ends_with("harness"));
        assert_eq!(cfg.args, vec!["attach", UUID_A]);
        assert_eq!(
            cfg.env.get("XCTX_CONTROL").map(String::as_str),
            Some("/tmp/xctx.sock")
        );

        assert!(attach_agent_config("bad; rm -rf /", None).is_none());
        assert!(attach_agent_config("", None).is_none());
    }
}
