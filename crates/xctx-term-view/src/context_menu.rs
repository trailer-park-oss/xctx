//! The terminal grid's right-click menu, and the link and paste formats the grid's mouse
//! handling shares with the harness.

use gpui::{
    AnyElement, App, BoxShadow, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Point, StatefulInteractiveElement as _, Styled as _, WeakEntity, div, hsla, point,
    prelude::FluentBuilder as _, px,
};
use xctx_term::TerminalLink;
use xctx_ui::Theme;

use crate::view::TerminalView;

/// Prefix of an OSC 8 target that asks the harness to run an action when clicked.
pub(crate) const HARNESS_ACTION_PREFIX: &str = "xctx://harness/";
/// Prefix of an OSC 8 target that folds or unfolds one harness card in place.
pub(crate) const HARNESS_CARD_PREFIX: &str = "xctx://card/";
/// OSC 8 target that folds or unfolds the latest harness card.
pub(crate) const HARNESS_TOGGLE: &str = "xctx://toggle";
/// The longest action payload sent to the harness, in bytes.
pub(crate) const MAX_ACTION_PAYLOAD: usize = 4096;

/// Whether `target` is one of the harness's own `xctx://` links, which a plain click activates.
pub(crate) fn is_xctx_link(target: &str) -> bool {
    target == HARNESS_TOGGLE
        || target.starts_with(HARNESS_CARD_PREFIX)
        || target.starts_with(HARNESS_ACTION_PREFIX)
}

/// Whether a plain click (no modifier) activates the link `target`: the harness's own links
/// always, and `file://` links while the harness runs in the view.
pub(crate) fn opens_on_plain_click(target: &str, harness_active: bool) -> bool {
    is_xctx_link(target) || (harness_active && target.starts_with("file://"))
}

/// The bytes a plain click on an `xctx://harness/<payload>` link sends to the program:
/// `ESC[200~__xctx_action__:<payload>ESC[201~`. The payload is percent-decoded, stripped of
/// control characters other than the unit separator `\x1f`, and cut to [`MAX_ACTION_PAYLOAD`]
/// bytes. `None` for any other target.
pub(crate) fn harness_action_paste(target: &str) -> Option<Vec<u8>> {
    let encoded = target.strip_prefix(HARNESS_ACTION_PREFIX)?;
    let decoded = percent_decode(encoded);
    let mut payload = String::with_capacity(decoded.len().min(MAX_ACTION_PAYLOAD));
    for c in decoded.chars().filter(|&c| c == '\x1f' || !c.is_control()) {
        if payload.len() + c.len_utf8() > MAX_ACTION_PAYLOAD {
            break;
        }
        payload.push(c);
    }
    let mut out = b"\x1b[200~__xctx_action__:".to_vec();
    out.extend_from_slice(payload.as_bytes());
    out.extend_from_slice(b"\x1b[201~");
    Some(out)
}

/// The bytes a plain click on `xctx://card/<id>` sends: `ESC[200~__xctx_toggle__:<id>ESC[201~`.
pub(crate) fn harness_card_paste(target: &str) -> Option<Vec<u8>> {
    let id = target.strip_prefix(HARNESS_CARD_PREFIX)?;
    let id: String = id.chars().filter(|c| !c.is_control()).collect();
    Some(format!("\x1b[200~__xctx_toggle__:{id}\x1b[201~").into_bytes())
}

/// Decodes `%XX` escapes (invalid ones stay as typed); bytes that are not UTF-8 become U+FFFD.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `text` as a markdown quote for the harness prompt: `> line` for each line, then a blank line.
pub(crate) fn quote_for_agent(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for line in text.trim_end_matches('\n').lines() {
        if line.is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

/// `text` as a fenced markdown code block, with a fence longer than any backtick run inside.
pub(crate) fn markdown_code_block(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{}\n{fence}\n", text.trim_end_matches('\n'))
}

/// What a row of the menu does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuAction {
    Cut,
    Copy,
    Paste,
    SelectAll,
    ClearScrollback,
    OpenLink,
    CopyLink,
    AskAgent,
    CopyMarkdown,
}

/// A row of the menu, or a separator line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MenuEntry {
    Item {
        action: MenuAction,
        label: &'static str,
        shortcut: Option<&'static str>,
        enabled: bool,
    },
    Separator,
}

impl MenuEntry {
    fn item(action: MenuAction, label: &'static str, shortcut: Option<&'static str>) -> Self {
        Self::Item {
            action,
            label,
            shortcut,
            enabled: true,
        }
    }

    fn enabled_action(&self) -> Option<MenuAction> {
        match self {
            Self::Item {
                action,
                enabled: true,
                ..
            } => Some(*action),
            _ => None,
        }
    }
}

/// Height of a menu row, a separator, and the menu's inner padding.
const ROW_HEIGHT: f32 = 26.0;
const SEPARATOR_HEIGHT: f32 = 11.0;
const MENU_PAD: f32 = 5.0;
const MENU_WIDTH: f32 = 236.0;
/// Room kept between the menu and the pane's edge.
const EDGE_GAP: f32 = 4.0;

/// The open right-click menu of a terminal view.
#[derive(Debug, Clone)]
pub(crate) struct ContextMenu {
    /// Where it opened, relative to the grid's origin.
    pub(crate) anchor: Point<Pixels>,
    pub(crate) entries: Vec<MenuEntry>,
    /// The row under the mouse or picked with the arrow keys.
    pub(crate) highlighted: Option<usize>,
    /// The link the menu was opened on.
    pub(crate) link: Option<TerminalLink>,
    /// Opened on the harness composer's input: its rows act on the composer's text.
    pub(crate) composer: bool,
}

impl ContextMenu {
    /// The menu for a right-click at `anchor`, given what is under and around the pointer.
    pub(crate) fn new(
        anchor: Point<Pixels>,
        has_selection: bool,
        link: Option<TerminalLink>,
        harness_active: bool,
    ) -> Self {
        use MenuAction::*;
        let mut entries = vec![
            MenuEntry::Item {
                action: Copy,
                label: "Copy",
                shortcut: Some("⌘C"),
                enabled: has_selection,
            },
            MenuEntry::item(Paste, "Paste", Some("⌘V")),
            MenuEntry::item(SelectAll, "Select All", Some("⌘A")),
        ];
        if has_selection {
            entries.push(MenuEntry::item(CopyMarkdown, "Copy as Markdown", None));
        }
        if harness_active && has_selection {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(AskAgent, "Ask Agent About Selection", None));
        }
        if let Some(link) = &link {
            let path = matches!(link.kind, xctx_term::TerminalLinkKind::Path { .. });
            let (open, copy) = if path {
                ("Open", "Copy Path")
            } else {
                ("Open Link", "Copy Link")
            };
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(OpenLink, open, None));
            entries.push(MenuEntry::item(CopyLink, copy, None));
        }
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::item(
            ClearScrollback,
            "Clear Scrollback",
            Some("⇧⌘K"),
        ));
        Self {
            anchor,
            entries,
            highlighted: None,
            link,
            composer: false,
        }
    }

    /// The menu for a right-click in the harness composer's input, as a macOS text field
    /// has it. Cut and Copy need a selection (and never take a secret's text).
    pub(crate) fn composer(anchor: Point<Pixels>, can_copy: bool, has_text: bool) -> Self {
        use MenuAction::*;
        let item = |action, label, shortcut, enabled| MenuEntry::Item {
            action,
            label,
            shortcut: Some(shortcut),
            enabled,
        };
        Self {
            anchor,
            entries: vec![
                item(Cut, "Cut", "⌘X", can_copy),
                item(Copy, "Copy", "⌘C", can_copy),
                item(Paste, "Paste", "⌘V", true),
                MenuEntry::Separator,
                item(SelectAll, "Select All", "⌘A", has_text),
            ],
            highlighted: None,
            link: None,
            composer: true,
        }
    }

    /// The enabled action of row `index`.
    pub(crate) fn action_at(&self, index: usize) -> Option<MenuAction> {
        self.entries.get(index)?.enabled_action()
    }

    /// The row index of `action`, if the menu has it.
    #[cfg(test)]
    pub(crate) fn index_of(&self, action: MenuAction) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| matches!(e, MenuEntry::Item { action: a, .. } if *a == action))
    }

    /// Moves the highlight to the next (`delta > 0`) or previous enabled row, wrapping round.
    pub(crate) fn move_highlight(&mut self, delta: isize) {
        let enabled: Vec<usize> = (0..self.entries.len())
            .filter(|&i| self.action_at(i).is_some())
            .collect();
        if enabled.is_empty() {
            return;
        }
        let next = match self
            .highlighted
            .and_then(|h| enabled.iter().position(|&i| i == h))
        {
            None if delta >= 0 => 0,
            None => enabled.len() - 1,
            Some(at) => (at as isize + delta).rem_euclid(enabled.len() as isize) as usize,
        };
        self.highlighted = Some(enabled[next]);
    }

    fn height(&self) -> f32 {
        let rows: f32 = self
            .entries
            .iter()
            .map(|e| match e {
                MenuEntry::Separator => SEPARATOR_HEIGHT,
                MenuEntry::Item { .. } => ROW_HEIGHT,
            })
            .sum();
        rows + 2.0 * MENU_PAD + 2.0
    }

    /// The menu's top-left corner within a pane of `pane` size: at the pointer, flipped left or
    /// up where it would run past the pane's edge.
    pub(crate) fn origin(&self, pane: gpui::Size<Pixels>) -> Point<Pixels> {
        let (width, height) = (f32::from(pane.width), f32::from(pane.height));
        let (x, y) = (f32::from(self.anchor.x), f32::from(self.anchor.y));
        let menu_height = self.height();
        let left = if x + MENU_WIDTH + EDGE_GAP > width {
            (x - MENU_WIDTH).max(EDGE_GAP)
        } else {
            x
        };
        let top = if y + menu_height + EDGE_GAP > height {
            (y - menu_height).max(EDGE_GAP)
        } else {
            y
        };
        point(px(left), px(top))
    }
}

/// Draws `menu` over a pane of `pane` size, with a backdrop that closes it when clicked.
pub(crate) fn render_context_menu(
    menu: &ContextMenu,
    pane: gpui::Size<Pixels>,
    view: WeakEntity<TerminalView>,
    cx: &App,
) -> AnyElement {
    let theme = Theme::of(cx);
    let origin = menu.origin(pane);
    let rows = menu.entries.iter().enumerate().map(|(index, entry)| {
        let MenuEntry::Item {
            label,
            shortcut,
            enabled,
            ..
        } = entry
        else {
            return div()
                .h(px(SEPARATOR_HEIGHT))
                .flex()
                .items_center()
                .px(px(10.0))
                .child(div().h(px(1.0)).w_full().bg(theme.border))
                .into_any_element();
        };
        let (label, shortcut, enabled) = (*label, *shortcut, *enabled);
        let highlighted = enabled && menu.highlighted == Some(index);
        let (text, hint): (Hsla, Hsla) = match (enabled, highlighted) {
            (false, _) => (theme.text_subtle, theme.text_subtle),
            (true, true) => (theme.on_accent, theme.on_accent.opacity(0.8)),
            (true, false) => (theme.text, theme.text_subtle),
        };
        let hover_view = view.clone();
        let click_view = view.clone();
        div()
            .id(("terminal-context-menu-row", index))
            .debug_selector(move || format!("terminal-context-menu-{index}"))
            .h(px(ROW_HEIGHT))
            .px(px(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(24.0))
            .rounded(px(5.0))
            .text_color(text)
            .when(highlighted, |row| row.bg(theme.accent))
            .on_mouse_move(move |_, _, cx| {
                cx.stop_propagation();
                let _ = hover_view.update(cx, |view, cx| {
                    view.highlight_context_menu_row(enabled.then_some(index), cx)
                });
            })
            .when(enabled, |row| {
                row.on_click(move |_, window, cx| {
                    let _ = click_view
                        .update(cx, |view, cx| view.pick_context_menu_row(index, window, cx));
                })
            })
            .child(label.to_string())
            .children(shortcut.map(|keys| div().text_color(hint).text_size(px(12.0)).child(keys)))
            .into_any_element()
    });

    let leave_view = view.clone();
    let panel = div()
        .id("terminal-context-menu")
        .debug_selector(|| "terminal-context-menu".to_owned())
        .absolute()
        .left(origin.x)
        .top(origin.y)
        .w(px(MENU_WIDTH))
        .p(px(MENU_PAD))
        .flex()
        .flex_col()
        .rounded(px(8.0))
        .bg(theme.overlay)
        .border_1()
        .border_color(theme.border_strong)
        .shadow(float_shadow())
        .text_size(px(13.0))
        .occlude()
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .on_hover(move |hovered, _, cx| {
            if !*hovered {
                let _ = leave_view.update(cx, |view, cx| view.highlight_context_menu_row(None, cx));
            }
        })
        .children(rows);

    div()
        .id("terminal-context-menu-backdrop")
        .debug_selector(|| "terminal-context-menu-backdrop".to_owned())
        .absolute()
        .inset_0()
        .occlude()
        .on_any_mouse_down(move |_, _, cx| {
            cx.stop_propagation();
            let _ = view.update(cx, |view, cx| view.close_context_menu(cx));
        })
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(panel)
        .into_any_element()
}

/// The soft two-layer shadow macOS gives floating menus.
fn float_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: hsla(0.0, 0.0, 0.0, 0.28),
            offset: point(px(0.0), px(8.0)),
            blur_radius: px(24.0),
            spread_radius: px(0.0),
            inset: false,
        },
        BoxShadow {
            color: hsla(0.0, 0.0, 0.0, 0.18),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(3.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paste(target: &str) -> String {
        String::from_utf8(harness_action_paste(target).expect("an action link")).unwrap()
    }

    #[test]
    fn action_links_paste_the_decoded_payload() {
        assert_eq!(
            paste("xctx://harness/copy%1F3"),
            "\x1b[200~__xctx_action__:copy\x1f3\x1b[201~"
        );
        assert_eq!(
            paste("xctx://harness/run%20tests%2Fall"),
            "\x1b[200~__xctx_action__:run tests/all\x1b[201~"
        );
        // Escapes and other controls cannot break out of the paste.
        assert_eq!(
            paste("xctx://harness/a%1B%5B201~b%0Ac%07"),
            "\x1b[200~__xctx_action__:a[201~bc\x1b[201~"
        );
        // A stray `%` stays as typed.
        assert_eq!(
            paste("xctx://harness/50%"),
            "\x1b[200~__xctx_action__:50%\x1b[201~"
        );
        assert_eq!(harness_action_paste("xctx://card/7"), None);
        let long = format!("xctx://harness/{}", "é".repeat(3000));
        let pasted = paste(&long);
        let payload = pasted
            .strip_prefix("\x1b[200~__xctx_action__:")
            .and_then(|p| p.strip_suffix("\x1b[201~"))
            .unwrap();
        assert!(payload.len() <= MAX_ACTION_PAYLOAD && payload.len() >= MAX_ACTION_PAYLOAD - 1);
    }

    #[test]
    fn plain_clicks_open_xctx_links_and_file_links_only_under_the_harness() {
        assert!(opens_on_plain_click("xctx://harness/x", false));
        assert!(opens_on_plain_click("xctx://card/1", false));
        assert!(opens_on_plain_click("xctx://toggle", false));
        assert!(!opens_on_plain_click("file:///tmp/a.rs#L3", false));
        assert!(opens_on_plain_click("file:///tmp/a.rs#L3", true));
        assert!(!opens_on_plain_click("https://example.com", true));
    }

    #[test]
    fn selections_are_quoted_for_the_agent() {
        assert_eq!(quote_for_agent("one\n\ntwo\n"), "> one\n>\n> two\n\n");
        assert_eq!(markdown_code_block("a ``` b"), "````\na ``` b\n````\n");
        assert_eq!(markdown_code_block("x"), "```\nx\n```\n");
    }

    #[test]
    fn the_highlight_skips_separators_and_disabled_rows() {
        let mut menu = ContextMenu::new(point(px(0.0), px(0.0)), false, None, true);
        menu.move_highlight(1);
        assert_eq!(
            menu.highlighted.and_then(|i| menu.action_at(i)),
            Some(MenuAction::Paste)
        );
        menu.move_highlight(-1);
        assert_eq!(
            menu.highlighted.and_then(|i| menu.action_at(i)),
            Some(MenuAction::ClearScrollback),
            "wraps round past the disabled Copy"
        );
        assert_eq!(menu.index_of(MenuAction::AskAgent), None);
        let menu = ContextMenu::new(point(px(0.0), px(0.0)), true, None, true);
        assert!(menu.index_of(MenuAction::AskAgent).is_some());
    }

    #[test]
    fn the_menu_flips_away_from_the_edges() {
        let menu = ContextMenu::new(point(px(590.0), px(390.0)), false, None, false);
        let origin = menu.origin(gpui::size(px(600.0), px(400.0)));
        assert!(origin.x < px(590.0) && origin.y < px(390.0));
        let origin = ContextMenu::new(point(px(10.0), px(10.0)), false, None, false)
            .origin(gpui::size(px(600.0), px(400.0)));
        assert_eq!(origin, point(px(10.0), px(10.0)));
    }
}
