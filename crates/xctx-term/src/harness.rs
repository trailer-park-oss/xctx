//! Native UI protocol (`OSC 7772`) emitted by `xctx-harness` so `xctx` can render a native
//! 3D floating status dock and interactive collapsible thinking/tool cards.
//!
//! Wire format: `ESC ] 7772 ; <kind>\x1f<fields...> BEL` (or `ESC \`).
//! Multi-line card bodies are standard base64-encoded so control characters never break framing.

use base64::{Engine as _, engine::general_purpose::STANDARD};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessUiEvent {
    Status(HarnessStatus),
    Card(HarnessCard),
    Composer(HarnessComposer),
    Picker(Option<HarnessPicker>),
    Clear,
}

impl HarnessUiEvent {
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let mut fields = payload.split(|&b| b == FIELD_SEP);
        let kind = std::str::from_utf8(fields.next()?).ok()?;
        match kind {
            "clear" => Some(Self::Clear),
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
                Some(Self::Composer(HarnessComposer {
                    text,
                    cursor,
                    secret,
                    hint,
                    modal_title,
                    images,
                    flash,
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
            }))
        );

        let rows = STANDARD.encode("0\tcursor/auto-smart\t✓ 300k\n1\tcursor/grok-4.7\t✓ 256k · current");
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
}
