//! Native UI protocol (`OSC 7772`) emitted by `xctx-harness` so `xctx` can render a native
//! 3D floating status dock and interactive collapsible thinking/tool cards.
//!
//! Wire format: `ESC ] 7772 ; <kind>\x1f<fields...> BEL` (or `ESC \`).
//! Multi-line card bodies are standard base64-encoded so control characters never break framing.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;

const FIELD_SEP: u8 = 0x1f;

/// Live session status shown in the terminal's native floating dock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessStatus {
    pub model: String,
    pub branch: String,
    pub context_used: u64,
    pub context_window: u64,
    /// Total session cost in micro-dollars (`$0.0123` = `12_300`).
    pub cost_micros: u64,
    pub busy: String,
    pub thinking: String,
}

/// One collapsible thinking or tool-call card that can be opened in the terminal UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessCard {
    pub id: String,
    /// `"thinking"` or `"tool"`.
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    /// `"ok"`, `"err"`, or `"running"`.
    pub status: String,
    pub body: String,
}

/// Live message composer state shown in the terminal's native 3D bottom composer card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarnessComposer {
    pub text: String,
    /// Character index of the caret inside `text`.
    pub cursor: usize,
    pub secret: bool,
    pub hint: String,
    pub modal_title: String,
    pub images: Vec<String>,
    pub flash: String,
    /// Character index of the selection anchor, when text is selected. The selection is
    /// `min(anchor, cursor)..max(anchor, cursor)`.
    pub anchor: Option<usize>,
}

impl HarnessComposer {
    /// The selected character range, if a non-empty selection exists.
    pub fn selection(&self) -> Option<std::ops::Range<usize>> {
        let anchor = self.anchor?;
        let range = anchor.min(self.cursor)..anchor.max(self.cursor);
        (!range.is_empty()).then_some(range)
    }

    /// The selected text, if any (empty for secret input, which is never exposed).
    pub fn selected_text(&self) -> Option<String> {
        if self.secret {
            return None;
        }
        let range = self.selection()?;
        Some(
            self.text
                .chars()
                .skip(range.start)
                .take(range.len())
                .collect(),
        )
    }
}

/// One visible row in an active harness picker modal (e.g. `/model`, `/login`, `/key`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessPickerItem {
    pub label: String,
    pub note: String,
    pub selected: bool,
}

/// Live picker state rendered natively inside the 3D composer card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessPicker {
    pub title: String,
    /// 1-based selected match index (`0` when no choices match).
    pub current: usize,
    /// Total number of filtered matches.
    pub total: usize,
    /// Matching rows above the visible window.
    pub above: usize,
    /// Matching rows below the visible window.
    pub below: usize,
    pub items: Vec<HarnessPickerItem>,
}

/// What a widget is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HarnessWidgetKind {
    /// A checklist of items.
    #[default]
    Todo,
    /// Free text.
    Note,
    /// A bar filled to `value`.
    Progress,
}

/// Where one checklist item stands. Unknown values read as `Todo`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HarnessWidgetItemStatus {
    Doing,
    Done,
    // Last, as `serde(other)` requires.
    #[default]
    #[serde(other)]
    Todo,
}

impl HarnessWidgetItemStatus {
    /// The status a click moves the item to: todo → doing → done → todo.
    pub fn next(self) -> Self {
        match self {
            Self::Todo => Self::Doing,
            Self::Doing => Self::Done,
            Self::Done => Self::Todo,
        }
    }
}

/// One row of a todo widget.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HarnessWidgetItem {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub status: HarnessWidgetItemStatus,
}

/// One small live widget the agent keeps on screen (todo list, note, progress bar).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct HarnessWidget {
    pub id: String,
    #[serde(default)]
    pub kind: HarnessWidgetKind,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub items: Vec<HarnessWidgetItem>,
    #[serde(default)]
    pub text: String,
    /// Progress fraction, clamped to `0.0..=1.0` when parsed (never NaN).
    #[serde(default)]
    pub value: f32,
    /// `"agent"` or `"user"`: who last changed it.
    #[serde(default)]
    pub by: String,
}

// `value` is clamped and finite after parsing (JSON has no NaN), so equality is total.
impl Eq for HarnessWidget {}

/// Every widget the harness shows for this session, and the store directory they live in.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct HarnessWidgets {
    /// The harness's widget store directory, for `harness ui watch --dir`.
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub widgets: Vec<HarnessWidget>,
}

/// Lifecycle state of one subagent reported by a parent harness session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessAgentState {
    Running,
    Done,
    Failed,
    Stopped,
    NeedsYou,
}

impl HarnessAgentState {
    /// Whether the subagent is finished and belongs in the Done pile.
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Stopped)
    }

    /// Whether the subagent is still live (`Running` or `NeedsYou`).
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::NeedsYou)
    }

    /// Human-readable status label for badges and accessible descriptions.
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
            Self::NeedsYou => "Needs you",
        }
    }

    /// Urgency rank for spine stacking so the card that most needs attention sits at the front.
    pub fn priority(self) -> u8 {
        match self {
            Self::NeedsYou => 4,
            Self::Failed => 3,
            Self::Running => 2,
            Self::Done => 1,
            Self::Stopped => 0,
        }
    }
}

/// One subagent snapshot emitted by a parent harness via `OSC 7772;agents\x1f<base64 json>`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct HarnessAgent {
    /// Canonical UUID string (`8-4-4-4-12` hex digits), validated on parse.
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub task: String,
    pub state: HarnessAgentState,
    /// Accumulated cost in USD; clamped to finite `>= 0.0` on parse.
    #[serde(default)]
    pub cost: f64,
}

// `cost` is finite and non-negative after parsing (JSON has no NaN), so equality is total.
impl Eq for HarnessAgent {}

/// Control action sent back to the owner harness terminal as a bracketed paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HarnessAgentAction {
    Stop,
    Merge,
    Discard,
}

impl HarnessAgentAction {
    /// Wire name inside `__xctx_agent__:{"action":...,"id":...}`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Merge => "merge",
            Self::Discard => "discard",
        }
    }
}

/// Returns whether `id` is a canonical 36-character ASCII UUID (`8-4-4-4-12` hex digits).
///
/// Only validated UUIDs may be passed to `harness attach <UUID>` or `__xctx_agent__:` control
/// messages; anything else is rejected to prevent injection or malformed commands.
pub fn is_valid_agent_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, &b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

/// Encodes a subagent control action as the bracketed paste expected by the parent harness:
/// `ESC[200~__xctx_agent__:{"action":"<action>","id":"<UUID>"}ESC[201~`.
///
/// Returns `None` if `id` is not a valid canonical UUID.
pub fn encode_agent_action_paste(action: HarnessAgentAction, id: &str) -> Option<Vec<u8>> {
    if !is_valid_agent_uuid(id) {
        return None;
    }
    let payload = format!(
        "\x1b[200~__xctx_agent__:{{\"action\":\"{}\",\"id\":\"{id}\"}}\x1b[201~",
        action.as_str()
    );
    Some(payload.into_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessUiEvent {
    Status(HarnessStatus),
    Card(HarnessCard),
    Composer(HarnessComposer),
    Picker(Option<HarnessPicker>),
    /// The full widget set; an empty list means none are shown.
    Widgets(HarnessWidgets),
    /// The full subagent snapshot list for the owner harness; empty clears its deck entries.
    Agents(Vec<HarnessAgent>),
    Clear,
}

impl HarnessUiEvent {
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let mut fields = payload.split(|&b| b == FIELD_SEP);
        let kind = std::str::from_utf8(fields.next()?).ok()?;
        match kind {
            "clear" => Some(Self::Clear),
            "widgets" => {
                let encoded = field_str(fields.next()?)?;
                let raw = STANDARD.decode(encoded.trim().as_bytes()).ok()?;
                let mut widgets: HarnessWidgets = serde_json::from_slice(&raw).ok()?;
                widgets.widgets.retain(|w| !w.id.is_empty());
                for widget in &mut widgets.widgets {
                    widget.value = if widget.value.is_finite() {
                        widget.value.clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                }
                Some(Self::Widgets(widgets))
            }
            "agents" => {
                let encoded = field_str(fields.next()?)?;
                let raw = STANDARD.decode(encoded.trim().as_bytes()).ok()?;
                let mut agents: Vec<HarnessAgent> = serde_json::from_slice(&raw).ok()?;
                agents.retain(|a| is_valid_agent_uuid(&a.id));
                for agent in &mut agents {
                    if !agent.cost.is_finite() || agent.cost < 0.0 {
                        agent.cost = 0.0;
                    }
                }
                Some(Self::Agents(agents))
            }
            "status" => {
                let model = field_str(fields.next()?)?;
                let branch = field_str(fields.next()?)?;
                let context_used = field_str(fields.next()?)?.parse().ok()?;
                let context_window = field_str(fields.next()?)?.parse().ok()?;
                let cost_micros = field_str(fields.next()?)?.parse().ok()?;
                let busy = field_str(fields.next().unwrap_or(b""))?;
                let thinking = field_str(fields.next().unwrap_or(b""))?;
                Some(Self::Status(HarnessStatus {
                    model,
                    branch,
                    context_used,
                    context_window,
                    cost_micros,
                    busy,
                    thinking,
                }))
            }
            "card" => {
                let id = field_str(fields.next()?)?;
                let card_kind = field_str(fields.next()?)?;
                let title = field_str(fields.next()?)?;
                let subtitle = field_str(fields.next()?)?;
                let status = field_str(fields.next()?)?;
                let encoded = field_str(fields.next().unwrap_or(b""))?;
                let raw = STANDARD.decode(encoded.as_bytes()).ok()?;
                let body = String::from_utf8_lossy(&raw).into_owned();
                (!id.is_empty()).then_some(Self::Card(HarnessCard {
                    id,
                    kind: card_kind,
                    title,
                    subtitle,
                    status,
                    body,
                }))
            }
            "composer" => {
                let encoded = field_str(fields.next().unwrap_or(b""))?;
                let raw = STANDARD.decode(encoded.as_bytes()).ok()?;
                let text = String::from_utf8_lossy(&raw).into_owned();
                let cursor = field_str(fields.next().unwrap_or(b"0"))?.parse().ok()?;
                let secret = field_str(fields.next().unwrap_or(b"0"))? == "1";
                let hint = field_str(fields.next().unwrap_or(b""))?;
                let modal_title = field_str(fields.next().unwrap_or(b""))?;
                let images_raw = field_str(fields.next().unwrap_or(b""))?;
                let images = if images_raw.is_empty() {
                    Vec::new()
                } else {
                    images_raw.split('|').map(str::to_owned).collect()
                };
                let flash = field_str(fields.next().unwrap_or(b""))?;
                let anchor = field_str(fields.next().unwrap_or(b""))?.trim().parse().ok();
                Some(Self::Composer(HarnessComposer {
                    text,
                    cursor,
                    secret,
                    hint,
                    modal_title,
                    images,
                    flash,
                    anchor,
                }))
            }
            "picker" => {
                let Some(title) = fields.next().and_then(field_str) else {
                    return Some(Self::Picker(None));
                };
                if title.is_empty() {
                    return Some(Self::Picker(None));
                }
                let current = field_str(fields.next().unwrap_or(b"0"))?.parse().ok()?;
                let total = field_str(fields.next().unwrap_or(b"0"))?.parse().ok()?;
                let above = field_str(fields.next().unwrap_or(b"0"))?.parse().ok()?;
                let below = field_str(fields.next().unwrap_or(b"0"))?.parse().ok()?;
                let encoded = field_str(fields.next().unwrap_or(b""))?;
                let raw = STANDARD.decode(encoded.as_bytes()).ok()?;
                let body = String::from_utf8_lossy(&raw);
                let items = body
                    .lines()
                    .filter(|line| !line.is_empty())
                    .filter_map(|line| {
                        let mut parts = line.splitn(3, '\t');
                        let selected = parts.next()? == "1";
                        let label = parts.next()?.to_owned();
                        let note = parts.next().unwrap_or("").to_owned();
                        Some(HarnessPickerItem {
                            label,
                            note,
                            selected,
                        })
                    })
                    .collect();
                Some(Self::Picker(Some(HarnessPicker {
                    title,
                    current,
                    total,
                    above,
                    below,
                    items,
                })))
            }
            _ => None,
        }
    }
}

fn field_str(bytes: &[u8]) -> Option<String> {
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_card_and_clear() {
        let status = b"status\x1fcursor/auto\x1fmain\x1f12000\x1f200000\x1f12300\x1fThinking";
        assert_eq!(
            HarnessUiEvent::parse(status),
            Some(HarnessUiEvent::Status(HarnessStatus {
                model: "cursor/auto".into(),
                branch: "main".into(),
                context_used: 12_000,
                context_window: 200_000,
                cost_micros: 12_300,
                busy: "Thinking".into(),
                thinking: String::new(),
            }))
        );

        let body = STANDARD.encode("line 1\nline 2");
        let card = format!("card\x1fc-1\x1fthinking\x1fThinking\x1f2 lines\x1fok\x1f{body}");
        assert_eq!(
            HarnessUiEvent::parse(card.as_bytes()),
            Some(HarnessUiEvent::Card(HarnessCard {
                id: "c-1".into(),
                kind: "thinking".into(),
                title: "Thinking".into(),
                subtitle: "2 lines".into(),
                status: "ok".into(),
                body: "line 1\nline 2".into(),
            }))
        );

        assert_eq!(HarnessUiEvent::parse(b"clear"), Some(HarnessUiEvent::Clear));

        let text = STANDARD.encode("hello\nworld");
        let composer = format!(
            "composer\x1f{text}\x1f5\x1f0\x1ftab complete\x1f\x1f[Image #1: a.png]|[Image #2: b.png]\x1fPasted"
        );
        assert_eq!(
            HarnessUiEvent::parse(composer.as_bytes()),
            Some(HarnessUiEvent::Composer(HarnessComposer {
                text: "hello\nworld".into(),
                cursor: 5,
                secret: false,
                hint: "tab complete".into(),
                modal_title: String::new(),
                images: vec!["[Image #1: a.png]".into(), "[Image #2: b.png]".into()],
                flash: "Pasted".into(),
                anchor: None,
            }))
        );

        let rows =
            STANDARD.encode("0\tcursor/auto-smart\t✓ 300k\n1\tcursor/grok-4.7\t✓ 256k · current");
        let picker = format!("picker\x1fSelect model\x1f2\x1f1696\x1f0\x1f1688\x1f{rows}");
        assert_eq!(
            HarnessUiEvent::parse(picker.as_bytes()),
            Some(HarnessUiEvent::Picker(Some(HarnessPicker {
                title: "Select model".into(),
                current: 2,
                total: 1696,
                above: 0,
                below: 1688,
                items: vec![
                    HarnessPickerItem {
                        label: "cursor/auto-smart".into(),
                        note: "✓ 300k".into(),
                        selected: false,
                    },
                    HarnessPickerItem {
                        label: "cursor/grok-4.7".into(),
                        note: "✓ 256k · current".into(),
                        selected: true,
                    },
                ],
            })))
        );
        assert_eq!(
            HarnessUiEvent::parse(b"picker"),
            Some(HarnessUiEvent::Picker(None))
        );
    }

    fn widgets_payload(json: &str) -> Vec<u8> {
        format!("widgets\x1f{}", STANDARD.encode(json)).into_bytes()
    }

    #[test]
    fn parses_widgets() {
        let json = r#"{"dir": "/tmp/w", "widgets": [
            {"id": "ship-it", "kind": "todo", "title": "Ship it", "by": "agent",
             "items": [{"text": "a", "status": "done"}, {"text": "b", "status": "doing"},
                       {"text": "c", "status": "todo"}, {"text": "d", "status": "weird"}, {"text": "e"}]},
            {"id": "n", "kind": "note", "title": "Note", "text": "hello\nworld"},
            {"id": "p", "kind": "progress", "title": "Build", "value": 1.7},
            {"id": "", "kind": "note"}
        ]}"#;
        let Some(HarnessUiEvent::Widgets(w)) = HarnessUiEvent::parse(&widgets_payload(json)) else {
            panic!("widgets did not parse");
        };
        assert_eq!(w.dir, "/tmp/w");
        assert_eq!(w.widgets.len(), 3, "a widget with no id is dropped");
        let todo = &w.widgets[0];
        assert_eq!(todo.kind, HarnessWidgetKind::Todo);
        assert_eq!(todo.title, "Ship it");
        assert_eq!(todo.by, "agent");
        use HarnessWidgetItemStatus::*;
        assert_eq!(
            todo.items.iter().map(|i| i.status).collect::<Vec<_>>(),
            [Done, Doing, Todo, Todo, Todo]
        );
        assert_eq!(w.widgets[1].kind, HarnessWidgetKind::Note);
        assert_eq!(w.widgets[1].text, "hello\nworld");
        assert_eq!(w.widgets[2].kind, HarnessWidgetKind::Progress);
        assert_eq!(w.widgets[2].value, 1.0, "value is clamped");

        assert_eq!(
            HarnessUiEvent::parse(&widgets_payload(r#"{"dir": "/tmp/w", "widgets": []}"#)),
            Some(HarnessUiEvent::Widgets(HarnessWidgets {
                dir: "/tmp/w".into(),
                widgets: vec![],
            }))
        );
        assert_eq!(Todo.next(), Doing);
        assert_eq!(Doing.next(), Done);
        assert_eq!(Done.next(), Todo);
    }

    #[test]
    fn malformed_widgets_are_ignored() {
        assert_eq!(HarnessUiEvent::parse(b"widgets"), None, "no field");
        assert_eq!(HarnessUiEvent::parse(b"widgets\x1f!!!not base64"), None);
        assert_eq!(HarnessUiEvent::parse(&widgets_payload("{not json")), None);
        assert_eq!(
            HarnessUiEvent::parse(&widgets_payload(r#"{"widgets": "nope"}"#)),
            None
        );
        assert_eq!(
            HarnessUiEvent::parse(&widgets_payload(r#"{"widgets": [{"kind": "todo"}]}"#)),
            None,
            "id is required"
        );
        assert_eq!(
            HarnessUiEvent::parse(&widgets_payload(
                r#"{"widgets": [{"id": "x", "kind": "chart"}]}"#
            )),
            None,
            "unknown kind"
        );
    }

    #[test]
    fn composer_anchor_is_optional() {
        let text = STANDARD.encode("hello brave world");
        let base = format!("composer\x1f{text}\x1f11\x1f0\x1f\x1f\x1f\x1f");
        // No 8th field (older harness): no selection.
        let Some(HarnessUiEvent::Composer(c)) = HarnessUiEvent::parse(base.as_bytes()) else {
            panic!("composer did not parse");
        };
        assert_eq!(c.anchor, None);
        assert_eq!(c.selection(), None);
        // Empty 8th field: no selection.
        let empty = format!("{base}\x1f");
        let Some(HarnessUiEvent::Composer(c)) = HarnessUiEvent::parse(empty.as_bytes()) else {
            panic!("composer did not parse");
        };
        assert_eq!(c.anchor, None);
        // Anchor before the cursor selects "brave".
        let selected = format!("{base}\x1f6");
        let Some(HarnessUiEvent::Composer(c)) = HarnessUiEvent::parse(selected.as_bytes()) else {
            panic!("composer did not parse");
        };
        assert_eq!(c.anchor, Some(6));
        assert_eq!(c.selection(), Some(6..11));
        assert_eq!(c.selected_text().as_deref(), Some("brave"));
        // Anchor after the cursor gives the same range; anchor == cursor is no selection.
        let reversed = HarnessComposer {
            cursor: 6,
            anchor: Some(11),
            ..c.clone()
        };
        assert_eq!(reversed.selection(), Some(6..11));
        let collapsed = HarnessComposer {
            anchor: Some(11),
            ..c.clone()
        };
        assert_eq!(collapsed.selection(), None);
        // Secret input never exposes its selected text.
        let secret = HarnessComposer { secret: true, ..c };
        assert_eq!(secret.selected_text(), None);
    }

    fn agents_payload(json: &str) -> Vec<u8> {
        format!("agents\x1f{}", STANDARD.encode(json)).into_bytes()
    }

    #[test]
    fn parses_agents_snapshots_and_filters_invalid_uuids() {
        let json = r#"[
            {"id": "11111111-2222-3333-4444-555555555555", "name": "auth", "task": "Add JWT rotation", "state": "running", "cost": 0.042},
            {"id": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", "name": "db", "task": "Run migration", "state": "needs-you", "cost": 0.125},
            {"id": "01234567-89ab-cdef-0123-456789ABCDEF", "name": "tests", "task": "Unit tests", "state": "done", "cost": 0.01},
            {"id": "ffffffff-eeee-dddd-cccc-bbbbbbbbbbbb", "name": "lint", "task": "Clippy pass", "state": "failed", "cost": -1.5},
            {"id": "99999999-8888-7777-6666-555555555555", "name": "docs", "task": "Update readme", "state": "stopped"},
            {"id": "not-a-uuid; rm -rf /", "name": "evil", "task": "Inject", "state": "running", "cost": 0.0}
        ]"#;
        let Some(HarnessUiEvent::Agents(agents)) = HarnessUiEvent::parse(&agents_payload(json))
        else {
            panic!("agents did not parse");
        };
        assert_eq!(agents.len(), 5, "non-UUID entry is dropped");
        assert_eq!(agents[0].name, "auth");
        assert_eq!(agents[0].task, "Add JWT rotation");
        assert_eq!(agents[0].state, HarnessAgentState::Running);
        assert_eq!(agents[0].cost, 0.042);
        assert_eq!(agents[1].state, HarnessAgentState::NeedsYou);
        assert_eq!(agents[2].state, HarnessAgentState::Done);
        assert_eq!(agents[3].state, HarnessAgentState::Failed);
        assert_eq!(agents[3].cost, 0.0, "negative cost is clamped to 0.0");
        assert_eq!(agents[4].state, HarnessAgentState::Stopped);
        assert_eq!(agents[4].cost, 0.0);

        assert_eq!(
            HarnessUiEvent::parse(&agents_payload("[]")),
            Some(HarnessUiEvent::Agents(vec![]))
        );
    }

    #[test]
    fn malformed_agents_payloads_are_ignored() {
        assert_eq!(HarnessUiEvent::parse(b"agents"), None);
        assert_eq!(HarnessUiEvent::parse(b"agents\x1f!!!bad-base64"), None);
        assert_eq!(HarnessUiEvent::parse(&agents_payload("{not-array}")), None);
        assert_eq!(
            HarnessUiEvent::parse(&agents_payload(
                r#"[{"id": "11111111-2222-3333-4444-555555555555", "state": "unknown"}]"#
            )),
            None
        );
    }

    #[test]
    fn validates_uuids_and_encodes_agent_action_pastes() {
        let uuid = "11111111-2222-3333-4444-555555555555";
        assert!(is_valid_agent_uuid(uuid));
        assert!(is_valid_agent_uuid("ABCDEF01-2345-6789-abcd-ef0123456789"));
        assert!(!is_valid_agent_uuid(""));
        assert!(!is_valid_agent_uuid("11111111-2222-3333-4444-55555555555"));
        assert!(!is_valid_agent_uuid(
            "11111111-2222-3333-4444-5555555555555"
        ));
        assert!(!is_valid_agent_uuid("11111111_2222_3333_4444_555555555555"));
        assert!(!is_valid_agent_uuid("11111111-2222-3333-4444-55555555555g"));
        assert!(!is_valid_agent_uuid(
            "11111111-2222-3333-4444-555555555555\n"
        ));

        assert_eq!(
            encode_agent_action_paste(HarnessAgentAction::Stop, uuid),
            Some(
                format!(
                    "\x1b[200~__xctx_agent__:{{\"action\":\"stop\",\"id\":\"{uuid}\"}}\x1b[201~"
                )
                .into_bytes()
            )
        );
        assert_eq!(
            encode_agent_action_paste(HarnessAgentAction::Merge, uuid),
            Some(
                format!(
                    "\x1b[200~__xctx_agent__:{{\"action\":\"merge\",\"id\":\"{uuid}\"}}\x1b[201~"
                )
                .into_bytes()
            )
        );
        assert_eq!(
            encode_agent_action_paste(HarnessAgentAction::Discard, uuid),
            Some(
                format!(
                    "\x1b[200~__xctx_agent__:{{\"action\":\"discard\",\"id\":\"{uuid}\"}}\x1b[201~"
                )
                .into_bytes()
            )
        );
        assert_eq!(
            encode_agent_action_paste(HarnessAgentAction::Stop, "bad-id"),
            None
        );
    }
}
