//! Hover previews of the links in the grid: a file's first lines (or the lines around its
//! `#L<n>`), an image, a folder's first entries, or a harness card's body, in a popover
//! anchored to the link. Content is read off the main thread ([`load_path_preview`]) and placed
//! by [`place_popover`]; a click on a link opens the same target in a preview pane
//! ([`PreviewTarget`]).

use std::io::Read as _;
use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, BoxShadow, Bounds, Context, FontWeight, Hsla, InteractiveElement, IntoElement,
    ObjectFit, ParentElement, Pixels, Point, ScrollHandle, SharedString, Size,
    StatefulInteractiveElement, Styled, StyledImage, div, img, point, prelude::FluentBuilder, px,
    rgba, size,
};
use xctx_ui::Theme;

use crate::TerminalView;

/// How long the pointer rests on a link before its preview opens.
pub(crate) const PREVIEW_DWELL: std::time::Duration = std::time::Duration::from_millis(400);
/// How long a preview stays after the pointer leaves the link, so it can move into it.
pub(crate) const PREVIEW_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// The most of a file read for its preview.
pub const MAX_PREVIEW_BYTES: usize = 64 * 1024;
/// Lines shown from the top of a file.
pub const HEAD_LINES: usize = 30;
/// Lines shown around a `#L<n>` line.
pub const AROUND_LINES: usize = 15;
/// Entries shown of a folder.
pub const DIR_ENTRIES: usize = 20;
/// Lines shown of a card's body (it scrolls).
const CARD_LINES: usize = 400;
/// Characters kept of one line.
const LINE_CHARS: usize = 400;

/// The popover's largest size, and its margin from the pane's edges and from the link.
pub const MAX_W: f32 = 560.0;
pub const MAX_H: f32 = 360.0;
const EDGE: f32 = 8.0;
const GAP: f32 = 4.0;
/// Layout of the popover: header height, body padding, and one monospace line.
const HEADER_H: f32 = 30.0;
const BODY_PAD: f32 = 8.0;
const LINE_H: f32 = 18.0;
const FOOTER_H: f32 = 0.0;

/// What a click on a link (or a preview's Open button) shows in the preview pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewTarget {
    /// A text file, paged with line numbers; `line` is highlighted.
    Text {
        /// The file, absolute.
        path: PathBuf,
        /// A 1-based line to highlight and scroll to.
        line: Option<usize>,
    },
    /// An image (png, jpg, gif, webp or svg), shown in a browser pane.
    Image {
        /// The image, absolute.
        path: PathBuf,
    },
    /// A folder, listed.
    Directory {
        /// The folder, absolute.
        path: PathBuf,
    },
    /// A harness card's body (a diff or a command's output), paged.
    Card {
        /// The card's id.
        id: String,
        /// The card's title and subtitle, for the pager's header.
        title: String,
        /// The card's body.
        body: String,
        /// Whether the body is a diff (highlighted as one).
        diff: bool,
    },
}

/// The image formats a preview shows as an image.
const IMAGE_EXTENSIONS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "svg"];

/// Whether `path` names an image the preview shows (by its extension).
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Whether `bytes` (the start of a file) look binary: a NUL byte, or mostly not text.
pub fn looks_binary(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    if sample.contains(&0) {
        return true;
    }
    // Cut at a character boundary: a multi-byte character split by the cap is not binary.
    let text = match std::str::from_utf8(sample) {
        Ok(_) => return false,
        Err(e) if e.error_len().is_none() => return false,
        Err(_) => String::from_utf8_lossy(sample),
    };
    let bad = text.chars().filter(|&c| c == '\u{FFFD}').count();
    bad * 10 > text.chars().count().max(1)
}

/// The lines of `text` a preview shows, numbered from 1: the first [`HEAD_LINES`], or
/// [`AROUND_LINES`] centred on `line` (which is returned as the one to highlight, when the
/// text has it).
pub fn text_slice(text: &str, line: Option<usize>) -> (Vec<(usize, String)>, Option<usize>) {
    let total = text.lines().count();
    let (start, count, highlight) = match line {
        Some(n) if n >= 1 && n <= total.max(1) => {
            let start = n
                .saturating_sub(AROUND_LINES / 2)
                .max(1)
                .min(total.saturating_sub(AROUND_LINES - 1).max(1));
            (start, AROUND_LINES, Some(n))
        }
        _ => (1, HEAD_LINES, None),
    };
    let lines = text
        .lines()
        .enumerate()
        .skip(start - 1)
        .take(count)
        .map(|(i, l)| (i + 1, clean_line(l)))
        .collect();
    (lines, highlight)
}

/// One line as the preview draws it: tabs as four spaces, control characters and ANSI escapes
/// dropped, cut to [`LINE_CHARS`].
fn clean_line(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if out.chars().count() >= LINE_CHARS {
            out.push('…');
            break;
        }
        match c {
            '\t' => out.push_str("    "),
            '\x1b' => {
                // CSI `ESC [ … final`, or a two-character escape.
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// What a preview shows.
#[derive(Debug, Clone, PartialEq)]
pub enum PreviewContent {
    /// Some lines of a text file.
    Text {
        name: String,
        size: u64,
        lines: Vec<(usize, String)>,
        highlight: Option<usize>,
    },
    /// An image, drawn from `path`.
    Image {
        name: String,
        path: PathBuf,
        size: u64,
        dimensions: Option<(u32, u32)>,
    },
    /// A folder's first entries (folders end in `/`).
    Directory {
        name: String,
        entries: Vec<String>,
        total: usize,
    },
    /// A harness card.
    Card {
        title: String,
        subtitle: String,
        status: String,
        lines: Vec<String>,
        diff: bool,
    },
    /// A file that is not text.
    Binary { name: String, size: u64 },
}

impl PreviewContent {
    /// The header's title.
    fn title(&self) -> &str {
        match self {
            Self::Text { name, .. }
            | Self::Image { name, .. }
            | Self::Directory { name, .. }
            | Self::Binary { name, .. } => name,
            Self::Card { title, .. } => title,
        }
    }

    /// The header's muted detail: size, dimensions, entry count, or the card's subtitle.
    fn detail(&self) -> String {
        match self {
            Self::Text { size, .. } | Self::Binary { size, .. } => human_size(*size),
            Self::Image {
                size, dimensions, ..
            } => match dimensions {
                Some((w, h)) => format!("{w} × {h} · {}", human_size(*size)),
                None => human_size(*size),
            },
            Self::Directory { total, .. } => {
                format!("{total} item{}", if *total == 1 { "" } else { "s" })
            }
            Self::Card {
                subtitle, status, ..
            } => match (subtitle.is_empty(), status.as_str()) {
                (true, s) => s.to_owned(),
                (false, "") => subtitle.clone(),
                (false, s) => format!("{subtitle} · {s}"),
            },
        }
    }

    /// The size the popover takes for this content, inside a pane of `pane`.
    pub fn popover_size(&self, pane: Size<Pixels>) -> Size<Pixels> {
        let max_w = MAX_W.min(f32::from(pane.width) - 2.0 * EDGE).max(160.0);
        let max_h = MAX_H.min(f32::from(pane.height) - 2.0 * EDGE).max(80.0);
        let lines = |n: usize| HEADER_H + 2.0 * BODY_PAD + n.max(1) as f32 * LINE_H + FOOTER_H;
        let (w, h) = match self {
            Self::Text { lines: l, .. } => (max_w, lines(l.len())),
            Self::Card { lines: l, .. } => (max_w, lines(l.len())),
            Self::Directory { entries, .. } => (max_w.min(360.0), lines(entries.len())),
            Self::Binary { .. } => (max_w.min(320.0), lines(1)),
            Self::Image { dimensions, .. } => {
                let (iw, ih) = dimensions.map_or((320.0, 200.0), |(w, h)| (w as f32, h as f32));
                let room_w = max_w - 2.0 * BODY_PAD;
                let room_h = max_h - HEADER_H - 2.0 * BODY_PAD;
                let scale = (room_w / iw.max(1.0)).min(room_h / ih.max(1.0)).min(1.0);
                let w = (iw * scale + 2.0 * BODY_PAD).max(220.0);
                (w.min(max_w), ih * scale + HEADER_H + 2.0 * BODY_PAD)
            }
        };
        size(px(w), px(h.min(max_h)))
    }
}

/// `bytes` as a short size: `812 B`, `4.2 KB`, `1.3 MB`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Reads what the preview of `path` shows (`line` from a `#L<n>` or `:n`). Blocking: call it
/// off the main thread. `None` when nothing is there.
pub fn load_path_preview(path: &Path, line: Option<usize>) -> Option<PreviewContent> {
    let meta = std::fs::metadata(path).ok()?;
    let name = path
        .file_name()
        .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    if meta.is_dir() {
        let mut entries: Vec<(bool, String)> = std::fs::read_dir(path)
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| {
                let dir = entry.file_type().is_ok_and(|t| t.is_dir());
                (dir, entry.file_name().to_string_lossy().into_owned())
            })
            .collect();
        let total = entries.len();
        // Folders first, then by name, hidden ones last.
        entries.sort_by(|a, b| {
            (!a.0, a.1.starts_with('.'), a.1.to_lowercase())
                .cmp(&(!b.0, b.1.starts_with('.'), b.1.to_lowercase()))
        });
        let entries = entries
            .into_iter()
            .take(DIR_ENTRIES)
            .map(|(dir, name)| if dir { format!("{name}/") } else { name })
            .collect();
        return Some(PreviewContent::Directory {
            name: format!("{name}/"),
            entries,
            total,
        });
    }
    let size = meta.len();
    if is_image_path(path) {
        return Some(PreviewContent::Image {
            name,
            path: path.to_path_buf(),
            size,
            dimensions: image_dimensions(path),
        });
    }
    let mut bytes = Vec::with_capacity(MAX_PREVIEW_BYTES.min(size as usize));
    std::fs::File::open(path)
        .ok()?
        .take(MAX_PREVIEW_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if looks_binary(&bytes) {
        return Some(PreviewContent::Binary { name, size });
    }
    let text = String::from_utf8_lossy(&bytes);
    let (lines, highlight) = text_slice(&text, line);
    Some(PreviewContent::Text {
        name,
        size,
        lines,
        highlight,
    })
}

/// An image's width and height, read from its header (raster formats) or its `width`,
/// `height` or `viewBox` (SVG).
fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let svg = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    if !svg {
        let dims = imagesize::size(path).ok()?;
        return Some((dims.width as u32, dims.height as u32));
    }
    let mut head = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(4096)
        .read_to_string(&mut head)
        .ok()?;
    svg_dimensions(&head)
}

/// Width and height from the start of an SVG document's `<svg …>` tag.
pub fn svg_dimensions(head: &str) -> Option<(u32, u32)> {
    let tag_start = head.find("<svg")?;
    let tag = &head[tag_start..];
    let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
    let attr = |name: &str| -> Option<&str> {
        let mut rest = tag;
        loop {
            let at = rest.find(name)?;
            let before = rest[..at].chars().last();
            rest = &rest[at + name.len()..];
            if before.is_some_and(char::is_whitespace) && rest.starts_with("=") {
                let quote = rest[1..].chars().next()?;
                let value = &rest[2..];
                return value.find(quote).map(|end| &value[..end]);
            }
        }
    };
    let number = |v: &str| -> Option<f32> {
        let digits: String = v
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        digits.parse().ok()
    };
    if let (Some(w), Some(h)) = (
        attr("width").and_then(number),
        attr("height").and_then(number),
    ) {
        return Some((w.round() as u32, h.round() as u32));
    }
    let view_box: Vec<f32> = attr("viewBox")?
        .split([' ', ','])
        .filter_map(|v| v.trim().parse().ok())
        .collect();
    match view_box.as_slice() {
        [_, _, w, h] => Some((w.round() as u32, h.round() as u32)),
        _ => None,
    }
}

/// Whether a card's body reads as a diff: an edit tool's, or one with hunks or both added and
/// removed lines.
pub fn card_is_diff(title: &str, body: &str) -> bool {
    let title = title.to_ascii_lowercase();
    if ["edit", "write", "multiedit", "apply_patch", "patch"]
        .iter()
        .any(|t| title == *t)
    {
        return true;
    }
    let (mut added, mut removed) = (false, false);
    for line in body.lines() {
        if line.starts_with("@@") {
            return true;
        }
        added |= line.starts_with('+');
        removed |= line.starts_with('-');
    }
    added && removed
}

/// The preview of a harness card.
pub fn card_preview(card: &xctx_term::HarnessCard) -> PreviewContent {
    let mut lines: Vec<String> = card
        .body
        .lines()
        .take(CARD_LINES)
        .map(clean_line)
        .collect();
    if lines.is_empty() {
        lines.push("(no output)".to_owned());
    }
    let title = if card.title.is_empty() {
        card.kind.clone()
    } else {
        card.title.clone()
    };
    PreviewContent::Card {
        diff: card_is_diff(&card.title, &card.body),
        title,
        subtitle: card.subtitle.clone(),
        status: card.status.clone(),
        lines,
    }
}

/// Where a popover of `popover` size goes for a link at `anchor` in a pane of `pane` (all in
/// the pane's coordinates): below the link, or above it when it fits there better near the
/// bottom, always inside the pane by [`EDGE`].
pub fn place_popover(
    anchor: Bounds<Pixels>,
    popover: Size<Pixels>,
    pane: Size<Pixels>,
) -> Point<Pixels> {
    let (w, h) = (f32::from(popover.width), f32::from(popover.height));
    let (pane_w, pane_h) = (f32::from(pane.width), f32::from(pane.height));
    let below = f32::from(anchor.bottom()) + GAP;
    let above = f32::from(anchor.top()) - GAP - h;
    let room_below = pane_h - EDGE - below;
    let room_above = f32::from(anchor.top()) - GAP - EDGE;
    let top = if h <= room_below || room_below >= room_above {
        below
    } else {
        above
    };
    let clamp = |v: f32, max: f32| v.min(max).max(EDGE);
    point(
        px(clamp(f32::from(anchor.left()), pane_w - EDGE - w)),
        px(clamp(top, pane_h - EDGE - h)),
    )
}

/// A preview on screen: what it shows, where, and what its Open button opens.
pub(crate) struct LinkPreview {
    /// The link target it belongs to.
    pub target: String,
    /// The link's cells, in the view's coordinates.
    pub anchor: Bounds<Pixels>,
    pub content: PreviewContent,
    pub open: Option<PreviewTarget>,
    pub scroll: ScrollHandle,
}

fn float_shadow() -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: rgba(0x00000066).into(),
            offset: point(px(0.0), px(10.0)),
            blur_radius: px(28.0),
            spread_radius: px(-10.0),
            inset: false,
        },
        BoxShadow {
            color: rgba(0x00000033).into(),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

/// One numbered line of a file.
fn numbered_line(
    number: usize,
    text: &str,
    gutter: f32,
    highlighted: bool,
    theme: &Theme,
) -> AnyElement {
    div()
        .flex()
        .h(px(LINE_H))
        .items_center()
        .px(px(BODY_PAD))
        .when(highlighted, |el| el.bg(theme.accent.alpha(0.18)))
        .child(
            div()
                .flex_none()
                .w(px(gutter))
                .pr(px(10.0))
                .text_right()
                .text_color(if highlighted {
                    theme.accent
                } else {
                    theme.text_subtle
                })
                .child(number.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_color(theme.text)
                .child(SharedString::from(text.to_owned())),
        )
        .into_any_element()
}

/// A plain line of a card's body or a folder listing, coloured for diffs.
fn plain_line(text: &str, color: Hsla, bg: Option<Hsla>) -> AnyElement {
    div()
        .h(px(LINE_H))
        .flex()
        .items_center()
        .px(px(BODY_PAD))
        .when_some(bg, |el, bg| el.bg(bg))
        .whitespace_nowrap()
        .overflow_hidden()
        .text_color(color)
        .child(SharedString::from(if text.is_empty() {
            " ".to_owned()
        } else {
            text.to_owned()
        }))
        .into_any_element()
}

/// The popover for `preview`, in a pane of `pane`, in the font `mono`.
pub(crate) fn render_link_preview(
    preview: &LinkPreview,
    pane: Size<Pixels>,
    mono: SharedString,
    cx: &mut Context<TerminalView>,
) -> AnyElement {
    let theme = Theme::of(cx);
    let popover = preview.content.popover_size(pane);
    let at = place_popover(preview.anchor, popover, pane);
    let content = &preview.content;

    let mut header = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.0))
        .h(px(HEADER_H))
        .px(px(10.0))
        .border_b_1()
        .border_color(theme.border_subtle)
        .child(
            div()
                .flex_none()
                .max_w(px(f32::from(popover.width) * 0.6))
                .truncate()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(SharedString::from(content.title().to_owned())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .child(SharedString::from(content.detail())),
        );
    if let Some(open) = preview.open.clone() {
        let hover = theme.hover;
        header = header.child(
            div()
                .id("link-preview-open")
                .debug_selector(|| "link-preview-open".into())
                .flex_none()
                .px(px(8.0))
                .h(px(20.0))
                .flex()
                .items_center()
                .rounded(px(5.0))
                .border_1()
                .border_color(theme.border)
                .text_size(px(11.0))
                .text_color(theme.text_muted)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_preview_target(open.clone(), cx);
                }))
                .child("Open"),
        );
    }

    let body: AnyElement = match content {
        PreviewContent::Text {
            lines, highlight, ..
        } => {
            let widest = lines.last().map_or(1, |(n, _)| n.to_string().len());
            let gutter = widest as f32 * 7.5 + 12.0;
            div()
                .flex()
                .flex_col()
                .py(px(BODY_PAD))
                .children(lines.iter().map(|(n, text)| {
                    numbered_line(*n, text, gutter, Some(*n) == *highlight, &theme)
                }))
                .into_any_element()
        }
        PreviewContent::Card { lines, diff, .. } => div()
            .flex()
            .flex_col()
            .py(px(BODY_PAD))
            .children(lines.iter().map(|line| {
                let (color, bg) = match line.as_bytes().first() {
                    Some(b'+') if *diff && !line.starts_with("+++") => (
                        theme.success.alpha(0.9),
                        Some(theme.success.alpha(0.10)),
                    ),
                    Some(b'-') if *diff && !line.starts_with("---") => {
                        (theme.danger.alpha(0.9), Some(theme.danger.alpha(0.10)))
                    }
                    Some(b'@') if *diff => (theme.accent.alpha(0.85), None),
                    _ => (theme.text_muted, None),
                };
                plain_line(line, color, bg)
            }))
            .into_any_element(),
        PreviewContent::Directory { entries, .. } => div()
            .flex()
            .flex_col()
            .py(px(BODY_PAD))
            .children(entries.iter().map(|entry| {
                let color = if entry.ends_with('/') {
                    theme.accent
                } else {
                    theme.text
                };
                plain_line(entry, color, None)
            }))
            .into_any_element(),
        PreviewContent::Binary { .. } => div()
            .py(px(BODY_PAD))
            .child(plain_line("Binary file", theme.text_muted, None))
            .into_any_element(),
        PreviewContent::Image { path, .. } => div()
            .flex()
            .items_center()
            .justify_center()
            .p(px(BODY_PAD))
            .size_full()
            .child(
                img(path.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
            .into_any_element(),
    };
    let image = matches!(content, PreviewContent::Image { .. });

    div()
        .id("link-preview")
        .debug_selector(|| "link-preview".into())
        .absolute()
        .left(at.x)
        .top(at.y)
        .w(popover.width)
        .h(popover.height)
        .flex()
        .flex_col()
        .rounded(px(10.0))
        .bg(theme.raised)
        .border_1()
        .border_color(theme.border)
        .shadow(float_shadow())
        .overflow_hidden()
        .font_family(mono)
        .text_size(px(12.0))
        .cursor_default()
        .occlude()
        // The pointer may move in to read or scroll it; it never takes the keyboard.
        .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
            this.link_preview_hover(*hovered, cx);
        }))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(header)
        .child(
            div()
                .id("link-preview-body")
                .flex_1()
                .min_h_0()
                .when(!image, |el| el.overflow_y_scroll())
                .track_scroll(&preview.scroll)
                .child(body),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::bounds;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xctx-preview-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_head_of_a_file_is_its_first_thirty_lines() {
        let text: String = (1..=100).map(|i| format!("line {i}\n")).collect();
        let (lines, highlight) = text_slice(&text, None);
        assert_eq!(lines.len(), HEAD_LINES);
        assert_eq!(lines[0], (1, "line 1".to_owned()));
        assert_eq!(lines[29], (30, "line 30".to_owned()));
        assert_eq!(highlight, None);
    }

    #[test]
    fn a_line_shows_the_fifteen_lines_around_it() {
        let text: String = (1..=100).map(|i| format!("line {i}\n")).collect();
        let (lines, highlight) = text_slice(&text, Some(50));
        assert_eq!(lines.len(), AROUND_LINES);
        assert_eq!(lines.first().unwrap().0, 43);
        assert_eq!(lines.last().unwrap().0, 57);
        assert_eq!(highlight, Some(50));
        // Near the start and the end the window stays inside the file.
        let (lines, _) = text_slice(&text, Some(2));
        assert_eq!((lines[0].0, lines.len()), (1, AROUND_LINES));
        let (lines, _) = text_slice(&text, Some(99));
        assert_eq!(lines.last().unwrap().0, 100);
        assert_eq!(lines.len(), AROUND_LINES);
        // A line past the end shows the head.
        let (lines, highlight) = text_slice("a\nb\n", Some(9));
        assert_eq!((lines.len(), highlight), (2, None));
    }

    #[test]
    fn lines_lose_tabs_escapes_and_control_characters() {
        let (lines, _) = text_slice("\tx\x1b[31mred\x1b[0m\x07", None);
        assert_eq!(lines[0].1, "    xred");
    }

    #[test]
    fn binary_files_are_told_from_text() {
        assert!(looks_binary(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"));
        assert!(!looks_binary("fn main() { println!(\"héllo\"); }\n".as_bytes()));
        assert!(!looks_binary(b""));
        // A multi-byte character cut by the read cap is still text.
        let mut cut = "é".repeat(10).into_bytes();
        cut.pop();
        assert!(!looks_binary(&cut));
        assert!(looks_binary(&[0xff, 0xfe, 0xfd, 0xfc, 0xc3, 0x28, 0xa0, 0xa1]));
    }

    #[test]
    fn images_are_told_by_their_extension() {
        for name in ["a.png", "b.JPG", "c.jpeg", "d.gif", "e.webp", "f.svg"] {
            assert!(is_image_path(Path::new(name)), "{name}");
        }
        for name in ["a.rs", "png", "b.pdf", "c"] {
            assert!(!is_image_path(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn files_load_as_text_binary_or_image() {
        let dir = temp_dir("load");
        let text: String = (1..=40).map(|i| format!("row {i}\n")).collect();
        std::fs::write(dir.join("notes.txt"), &text).unwrap();
        match load_path_preview(&dir.join("notes.txt"), Some(20)).unwrap() {
            PreviewContent::Text {
                name,
                size,
                lines,
                highlight,
            } => {
                assert_eq!(name, "notes.txt");
                assert_eq!(size, text.len() as u64);
                assert_eq!(lines.len(), AROUND_LINES);
                assert_eq!(highlight, Some(20));
            }
            other => panic!("expected text, got {other:?}"),
        }
        std::fs::write(dir.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
        assert!(matches!(
            load_path_preview(&dir.join("blob.bin"), None),
            Some(PreviewContent::Binary { .. })
        ));
        std::fs::write(
            dir.join("logo.svg"),
            r#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 24"></svg>"#,
        )
        .unwrap();
        match load_path_preview(&dir.join("logo.svg"), None).unwrap() {
            PreviewContent::Image { dimensions, .. } => assert_eq!(dimensions, Some((48, 24))),
            other => panic!("expected an image, got {other:?}"),
        }
        // A 1×1 PNG.
        let png = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 0x49, 0x48, 0x44, 0x52,
            0, 0, 0, 3, 0, 0, 0, 2, 8, 6, 0, 0, 0, 0, 0, 0, 0,
        ];
        std::fs::write(dir.join("dot.png"), png).unwrap();
        match load_path_preview(&dir.join("dot.png"), None).unwrap() {
            PreviewContent::Image { dimensions, .. } => assert_eq!(dimensions, Some((3, 2))),
            other => panic!("expected an image, got {other:?}"),
        }
        assert!(load_path_preview(&dir.join("missing"), None).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_large_file_is_read_only_to_the_cap() {
        let dir = temp_dir("cap");
        let big = "x".repeat(MAX_PREVIEW_BYTES * 3);
        std::fs::write(dir.join("big.txt"), &big).unwrap();
        match load_path_preview(&dir.join("big.txt"), None).unwrap() {
            PreviewContent::Text { size, lines, .. } => {
                assert_eq!(size, big.len() as u64, "the header shows the real size");
                assert!(lines[0].1.chars().count() <= LINE_CHARS + 1);
            }
            other => panic!("expected text, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_lists_its_first_twenty_entries_folders_first() {
        let dir = temp_dir("dir");
        for i in 0..25 {
            std::fs::write(dir.join(format!("file{i:02}.txt")), "").unwrap();
        }
        std::fs::create_dir(dir.join("zsub")).unwrap();
        std::fs::write(dir.join(".hidden"), "").unwrap();
        match load_path_preview(&dir, None).unwrap() {
            PreviewContent::Directory { entries, total, .. } => {
                assert_eq!(total, 27);
                assert_eq!(entries.len(), DIR_ENTRIES);
                assert_eq!(entries[0], "zsub/");
                assert_eq!(entries[1], "file00.txt");
                assert!(!entries.contains(&".hidden".to_owned()));
            }
            other => panic!("expected a folder, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn svg_sizes_come_from_width_height_or_view_box() {
        assert_eq!(
            svg_dimensions(r#"<svg width="120px" height="40" viewBox="0 0 1 1">"#),
            Some((120, 40))
        );
        assert_eq!(svg_dimensions(r#"<svg viewBox="0,0,64,32">"#), Some((64, 32)));
        assert_eq!(
            svg_dimensions(r#"<svg stroke-width="2" viewBox="0 0 10 20">"#),
            Some((10, 20)),
            "stroke-width is not width"
        );
        assert_eq!(svg_dimensions("<html>"), None);
    }

    #[test]
    fn diffs_are_told_from_command_output() {
        assert!(card_is_diff("edit", "anything"));
        assert!(card_is_diff("bash", "@@ -1 +1 @@\n-a\n+b"));
        assert!(card_is_diff("tool", "-a\n+b"));
        assert!(!card_is_diff("bash", "running 3 tests\n+ ok"));
    }

    fn anchor(x: f32, y: f32) -> Bounds<Pixels> {
        bounds(point(px(x), px(y)), size(px(80.0), px(18.0)))
    }

    #[test]
    fn the_popover_opens_below_the_link() {
        let pane = size(px(1000.0), px(700.0));
        let at = place_popover(anchor(100.0, 50.0), size(px(560.0), px(300.0)), pane);
        assert_eq!(at, point(px(100.0), px(72.0)));
    }

    #[test]
    fn the_popover_flips_above_near_the_bottom() {
        let pane = size(px(1000.0), px(700.0));
        let at = place_popover(anchor(100.0, 600.0), size(px(560.0), px(300.0)), pane);
        assert_eq!(at, point(px(100.0), px(296.0)));
        // Where neither side has room it takes the roomier one and stays inside the pane.
        let at = place_popover(anchor(100.0, 300.0), size(px(560.0), px(650.0)), pane);
        assert!(f32::from(at.y) >= EDGE && f32::from(at.y) + 650.0 <= 700.0 - EDGE + 0.5);
    }

    #[test]
    fn the_popover_is_clamped_inside_the_pane() {
        let pane = size(px(800.0), px(500.0));
        let at = place_popover(anchor(700.0, 20.0), size(px(560.0), px(200.0)), pane);
        assert_eq!(at.x, px(800.0 - EDGE - 560.0));
        let at = place_popover(anchor(-20.0, 20.0), size(px(200.0), px(100.0)), pane);
        assert_eq!(at.x, px(EDGE));
    }

    #[test]
    fn the_popover_is_never_larger_than_its_cap_or_the_pane() {
        let content = PreviewContent::Text {
            name: "a".into(),
            size: 1,
            lines: (1..=30).map(|i| (i, String::new())).collect(),
            highlight: None,
        };
        let big = content.popover_size(size(px(2000.0), px(2000.0)));
        assert_eq!((big.width, big.height), (px(MAX_W), px(MAX_H)));
        let small = content.popover_size(size(px(400.0), px(300.0)));
        assert_eq!((small.width, small.height), (px(384.0), px(284.0)));
        let image = PreviewContent::Image {
            name: "i".into(),
            path: PathBuf::new(),
            size: 1,
            dimensions: Some((1600, 800)),
        };
        let fit = image.popover_size(size(px(2000.0), px(2000.0)));
        assert!(fit.width <= px(MAX_W) && fit.height <= px(MAX_H));
    }
}
