//! Assistant markdown, parsed with `pulldown-cmark` into blocks the transcript draws with GPUI text. Code blocks are
//! monospace with syntax highlighting for known languages ([`HighlightCache`] keeps it between renders); diff lines
//! take the theme's success and danger colours.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, FontStyle, FontWeight, HighlightStyle, SharedString, StrikethroughStyle,
    StyledText, UnderlineStyle, div, prelude::*, px,
};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use xctx_ui::Theme;

use crate::callbacks::CopyCallback;
use crate::selectable::{SegmentId, SelectContext, selectable_plain, selectable_styled};
use crate::widgets::{CopyButton, plural};

/// How a run of inline text is set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InlineStyle {
    /// `**strong**`.
    pub bold: bool,
    /// `*emphasis*`.
    pub italic: bool,
    /// `` `code` ``.
    pub code: bool,
    /// Link text.
    pub link: bool,
    /// `~~struck~~`.
    pub strike: bool,
}

impl InlineStyle {
    fn is_plain(self) -> bool {
        self == InlineStyle::default()
    }
}

/// A run of text with styled ranges (byte ranges into `text`, in order and never overlapping).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inline {
    /// The text.
    pub text: String,
    /// The styled ranges; the rest is plain.
    pub spans: Vec<(Range<usize>, InlineStyle)>,
    /// Link URLs by byte range into `text`, in order.
    pub links: Vec<(Range<usize>, String)>,
}

impl Inline {
    fn push(&mut self, text: &str, style: InlineStyle) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        if style.is_plain() {
            return;
        }
        match self.spans.last_mut() {
            Some((range, last)) if *last == style && range.end == start => {
                range.end = self.text.len()
            }
            _ => self.spans.push((start..self.text.len(), style)),
        }
    }

    fn push_link(&mut self, start: usize, end: usize, url: String) {
        if start < end && !url.is_empty() {
            self.links.push((start..end, url));
        }
    }

    fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }
}

/// One block of rendered markdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    /// A paragraph; `quoted` when it sits in a block quote.
    Paragraph {
        /// Its text.
        text: Inline,
        /// Whether it is quoted.
        quoted: bool,
    },
    /// A heading, level 1 to 6.
    Heading {
        /// The level.
        level: u8,
        /// Its text.
        text: Inline,
    },
    /// A fenced or indented code block.
    Code {
        /// The fence's language tag, empty when none.
        lang: String,
        /// The code, without the final line break; shared so a copy button can hold it cheaply.
        text: SharedString,
    },
    /// A list item.
    Item {
        /// How deeply it is nested, 0 for a top-level item.
        depth: usize,
        /// `•`, `3.`, or a task box.
        marker: String,
        /// Its text.
        text: Inline,
    },
    /// A horizontal rule.
    Rule,
    /// A table, header row first.
    Table {
        /// The rows of cell text.
        rows: Vec<Vec<String>>,
    },
}

#[derive(Default)]
struct TableBuild {
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: String,
}

#[derive(Default)]
struct Builder {
    out: Vec<MdBlock>,
    inline: Inline,
    bold: u32,
    italic: u32,
    strike: u32,
    link: u32,
    active_links: Vec<(usize, String)>,
    quote: u32,
    heading: Option<u8>,
    lists: Vec<Option<u64>>,
    item: Option<String>,
    code: Option<(String, String)>,
    table: Option<TableBuild>,
}

impl Builder {
    fn style(&self) -> InlineStyle {
        InlineStyle {
            bold: self.bold > 0 || self.heading.is_some(),
            italic: self.italic > 0,
            code: false,
            link: self.link > 0,
            strike: self.strike > 0,
        }
    }

    fn text(&mut self, text: &str, code: bool) {
        if let Some((_, body)) = &mut self.code {
            body.push_str(text);
        } else if let Some(table) = &mut self.table {
            table.cell.push_str(text);
        } else {
            let style = InlineStyle {
                code,
                ..self.style()
            };
            self.inline.push(text, style);
        }
    }

    /// Close the pending list item, or the paragraph, with what was collected.
    fn flush(&mut self) {
        let text = std::mem::take(&mut self.inline);
        if let Some(marker) = self.item.take() {
            if !text.is_blank() {
                self.out.push(MdBlock::Item {
                    depth: self.lists.len().saturating_sub(1),
                    marker,
                    text,
                });
            }
        } else if !text.is_blank() {
            self.out.push(MdBlock::Paragraph {
                text,
                quoted: self.quote > 0,
            });
        }
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(&text, false),
            Event::Code(text) | Event::InlineMath(text) => self.text(&text, true),
            Event::DisplayMath(text) => {
                self.flush();
                self.out.push(MdBlock::Code {
                    lang: "math".to_owned(),
                    text: text.trim_end().to_owned().into(),
                });
            }
            Event::Html(text) | Event::InlineHtml(text) => self.text(&text, false),
            Event::FootnoteReference(label) => self.text(&format!("[{label}]"), false),
            Event::SoftBreak => self.text(" ", false),
            Event::HardBreak => self.text("\n", false),
            Event::Rule => {
                self.flush();
                self.out.push(MdBlock::Rule);
            }
            Event::TaskListMarker(done) => {
                self.item = Some(if done { "☑" } else { "☐" }.to_owned());
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                if self.item.is_some() && !self.inline.text.is_empty() {
                    self.inline.push("\n", InlineStyle::default());
                }
            }
            Tag::Heading { level, .. } => {
                self.flush();
                self.heading = Some(level as u8);
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => {
                        info.split_whitespace().next().unwrap_or("").to_owned()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(start) => {
                self.flush();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let marker = format!("{n}.");
                        *n += 1;
                        marker
                    }
                    _ => "•".to_owned(),
                };
                self.item = Some(marker);
            }
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => {
                self.link += 1;
                self.active_links
                    .push((self.inline.text.len(), dest_url.to_string()));
            }
            Tag::Table(_) => {
                self.flush();
                self.table = Some(TableBuild::default());
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(table) = &mut self.table {
                    table.cell.clear();
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                if self.item.is_none() {
                    self.flush();
                }
            }
            TagEnd::Heading(_) => {
                let level = self.heading.take().unwrap_or(1);
                let text = std::mem::take(&mut self.inline);
                if !text.is_blank() {
                    self.out.push(MdBlock::Heading { level, text });
                }
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::CodeBlock => {
                if let Some((lang, mut text)) = self.code.take() {
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    self.out.push(MdBlock::Code {
                        lang,
                        text: text.into(),
                    });
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::Item => self.flush(),
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                self.link = self.link.saturating_sub(1);
                if let Some((start, url)) = self.active_links.pop() {
                    let end = self.inline.text.len();
                    self.inline.push_link(start, end, url);
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    let cell = std::mem::take(&mut table.cell);
                    table.row.push(cell);
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.out.push(MdBlock::Table { rows: table.rows });
                }
            }
            _ => {}
        }
    }
}

/// Parse `source` (CommonMark with tables, strikethrough and task lists) into blocks.
pub fn parse(source: &str) -> Vec<MdBlock> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH;
    let mut builder = Builder::default();
    for event in Parser::new_ext(source, options) {
        builder.event(event);
    }
    builder.flush();
    builder.out
}

/// The colour of one diff line: additions in success, removals in danger, hunk headers in the accent.
pub fn diff_line_color(line: &str, theme: &Theme) -> gpui::Hsla {
    if line.starts_with("+++") || line.starts_with("---") {
        theme.text_muted
    } else if line.starts_with('+') {
        theme.success
    } else if line.starts_with('-') {
        theme.danger
    } else if line.starts_with("@@") {
        theme.accent
    } else {
        theme.text_muted
    }
}

/// Subtle background wash for a unified diff line, when any.
pub fn diff_line_bg(line: &str, theme: &Theme) -> Option<gpui::Hsla> {
    if line.starts_with("+++") || line.starts_with("---") {
        None
    } else if line.starts_with('+') {
        Some(theme.success.alpha(0.09))
    } else if line.starts_with('-') {
        Some(theme.danger.alpha(0.09))
    } else if line.starts_with("@@") {
        Some(theme.accent.alpha(0.08))
    } else {
        None
    }
}

fn highlight(style: InlineStyle, theme: &Theme) -> HighlightStyle {
    HighlightStyle {
        color: if style.link {
            Some(theme.accent)
        } else if style.code {
            Some(theme.text)
        } else {
            None
        },
        font_weight: style.bold.then_some(FontWeight::BOLD),
        font_style: style.italic.then_some(FontStyle::Italic),
        background_color: style.code.then_some(theme.border_subtle.alpha(0.85)),
        underline: style.link.then_some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(theme.accent),
            wavy: false,
        }),
        strikethrough: style.strike.then_some(StrikethroughStyle {
            thickness: px(1.0),
            color: None,
        }),
        fade_out: None,
    }
}

fn code_font_overrides(inline: &Inline) -> Vec<(Range<usize>, SharedString)> {
    inline
        .spans
        .iter()
        .filter(|(_, style)| style.code)
        .map(|(range, _)| (range.clone(), SharedString::from("Menlo")))
        .collect()
}

fn styled(inline: &Inline, theme: &Theme) -> StyledText {
    let theme = *theme;
    let overrides = code_font_overrides(inline);
    let mut el = StyledText::new(inline.text.clone()).with_highlights(
        inline
            .spans
            .iter()
            .map(move |(range, style)| (range.clone(), highlight(*style, &theme))),
    );
    if !overrides.is_empty() {
        el = el.with_font_family_overrides(overrides);
    }
    el
}

fn render_inline(
    inline: &Inline,
    select: Option<(&SelectContext, usize, &mut usize)>,
    theme: &Theme,
) -> AnyElement {
    if let Some((ctx, row, block_ix)) = select {
        let seg = SegmentId::new(row, *block_ix);
        *block_ix += 1;
        let highlights: Vec<(Range<usize>, HighlightStyle)> = inline
            .spans
            .iter()
            .map(|(r, s)| (r.clone(), highlight(*s, theme)))
            .collect();
        let overrides = code_font_overrides(inline);
        selectable_styled(
            seg,
            inline.text.clone(),
            highlights,
            overrides,
            inline.links.clone(),
            ctx,
            theme,
        )
    } else {
        styled(inline, theme).into_any_element()
    }
}

/// Build highlight runs for a unified diff string so the entire diff can render as one selectable text block.
fn diff_highlights(text: &str, theme: &Theme) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for chunk in text.split_inclusive('\n') {
        let line = chunk.strip_suffix('\n').unwrap_or(chunk);
        let end = offset + line.len();
        if offset < end {
            out.push((
                offset..end,
                HighlightStyle {
                    color: Some(diff_line_color(line, theme)),
                    background_color: diff_line_bg(line, theme),
                    ..HighlightStyle::default()
                },
            ));
        }
        offset += chunk.len();
    }
    out
}

/// Syntax highlighting worked out once per code block and reused by later renders.
///
/// Entries are addressed by a caller-chosen `key` (a block's place in its row) and checked against the block's
/// language and length, so a reused key with new text is highlighted again rather than drawn with stale spans. A
/// theme change drops everything. Keep one per transcript row and drop it when the row changes.
#[derive(Default)]
pub struct HighlightCache {
    inner: RefCell<HighlightInner>,
}

/// Highlight runs over a block's text.
type Spans = Rc<[(Range<usize>, HighlightStyle)]>;

/// One cached block: the language and text length it was worked out for, and its runs.
struct CachedSpans {
    lang: String,
    len: usize,
    spans: Spans,
}

#[derive(Default)]
struct HighlightInner {
    theme: Option<Theme>,
    spans: HashMap<u64, CachedSpans>,
}

impl HighlightCache {
    /// The spans for `text` in `lang` under `theme`, from the cache when it has them for `key`.
    pub fn spans(&self, key: u64, lang: &str, text: &str, theme: &Theme) -> Spans {
        let mut inner = self.inner.borrow_mut();
        if inner.theme.as_ref() != Some(theme) {
            inner.spans.clear();
            inner.theme = Some(*theme);
        }
        if let Some(cached) = inner.spans.get(&key)
            && cached.lang == lang
            && cached.len == text.len()
        {
            return cached.spans.clone();
        }
        let spans: Spans = xctx_ui::highlight_code(lang, text, theme).into();
        inner.spans.insert(
            key,
            CachedSpans {
                lang: lang.to_owned(),
                len: text.len(),
                spans: spans.clone(),
            },
        );
        spans
    }
}

/// What a code block shows and how.
pub struct CodeBlock<'a> {
    /// The language for syntax highlighting; empty or unknown draws plain text.
    pub lang: &'a str,
    /// The code.
    pub text: &'a str,
    /// Colour it line by line as a unified diff instead of highlighting it.
    pub diff: bool,
    /// Mouse-drag selection, when the block takes part in it.
    pub select: Option<(&'a SelectContext, SegmentId)>,
    /// Where to keep the block's highlighting between renders, under the given key.
    pub highlights: Option<(&'a HighlightCache, u64)>,
}

impl CodeBlock<'_> {
    fn syntax_spans(&self, theme: &Theme) -> Vec<(Range<usize>, HighlightStyle)> {
        match self.highlights {
            Some((cache, key)) => cache.spans(key, self.lang, self.text, theme).to_vec(),
            None => xctx_ui::highlight_code(self.lang, self.text, theme),
        }
    }

    /// The block's text, coloured, inside `body`.
    fn fill(&self, body: gpui::Div, theme: &Theme) -> gpui::Div {
        let text = self.text;
        if let Some((ctx, seg)) = self.select {
            let highlights = if self.diff {
                diff_highlights(text, theme)
            } else {
                self.syntax_spans(theme)
            };
            let content = if highlights.is_empty() {
                selectable_plain(seg, text.to_owned(), ctx, theme)
            } else {
                selectable_styled(
                    seg,
                    text.to_owned(),
                    highlights,
                    Vec::new(),
                    Vec::new(),
                    ctx,
                    theme,
                )
            };
            body.child(content)
        } else if self.diff {
            body.children(text.lines().map(|line| {
                div()
                    .w_full()
                    .text_color(diff_line_color(line, theme))
                    .when_some(diff_line_bg(line, theme), |row, bg| row.bg(bg))
                    .child(line.to_owned())
            }))
        } else {
            let highlights = self.syntax_spans(theme);
            if highlights.is_empty() {
                body.child(text.to_owned())
            } else {
                body.child(StyledText::new(text.to_owned()).with_highlights(highlights))
            }
        }
    }
}

/// A monospace block: plain, highlighted for its language, or coloured line by line as a diff.
pub fn code_block(block: CodeBlock<'_>, theme: &Theme) -> AnyElement {
    let body = div()
        .flex()
        .flex_col()
        .w_full()
        .px(Theme::SPACE_3)
        .py(Theme::SPACE_2)
        .rounded(Theme::RADIUS_MD)
        .bg(theme.glass(theme.chrome, 0.48))
        .border_1()
        .border_color(theme.border_subtle.alpha(0.65))
        .font_family("Menlo")
        .text_size(Theme::TEXT_SM)
        .line_height(px(19.0))
        .text_color(theme.text);
    block.fill(body, theme).into_any_element()
}

/// A monospace code block with a Tern-style header bar showing `lang` and a one-click Copy button. The copy
/// payload is the shared `text`, cloned only on click.
fn code_block_with_copy(
    block: CodeBlock<'_>,
    text: &SharedString,
    copy: (String, Option<&str>, CopyCallback),
    theme: &Theme,
) -> AnyElement {
    let (copy_key, copied, on_copy) = copy;
    let lang = block.lang;
    let label = if lang.trim().is_empty() {
        if block.diff { "diff" } else { "code" }
    } else {
        lang.trim()
    };
    let line_count = text.lines().count();
    let meta_label: SharedString = if line_count > 1 {
        format!("{label}  ·  {}", plural(line_count, "line")).into()
    } else {
        label.to_owned().into()
    };
    let payload = text.clone();
    let header = div()
        .flex()
        .items_center()
        .w_full()
        .h(px(28.0))
        .px(Theme::SPACE_3)
        .border_b_1()
        .border_color(theme.border_subtle.alpha(0.55))
        .bg(if theme.is_translucent() {
            theme.raised.alpha(0.42)
        } else {
            theme.raised.alpha(0.65)
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family("Menlo")
                .text_size(Theme::TEXT_XS)
                .text_color(theme.text_subtle)
                .child(meta_label),
        )
        .child(
            CopyButton::new(format!("omp-code-copy-{copy_key}"), copy_key.clone())
                .labels("Copy", "Copied")
                .tooltip("Copy code block")
                .selector(format!("omp-copy-{copy_key}"))
                .build(copied, on_copy, move || Some(payload.to_string())),
        );
    let body = div()
        .flex()
        .flex_col()
        .w_full()
        .px(Theme::SPACE_3)
        .py(px(10.0))
        .font_family("Menlo")
        .text_size(Theme::TEXT_SM)
        .line_height(px(19.0))
        .text_color(theme.text);
    div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(8.0))
        .bg(theme.glass(theme.chrome, 0.48))
        .border_1()
        .border_color(theme.border_subtle.alpha(0.65))
        .overflow_hidden()
        .child(header)
        .child(block.fill(body, theme))
        .into_any_element()
}

/// What [`render`] needs besides the blocks.
#[derive(Clone, Copy)]
pub struct RenderOptions<'a> {
    /// Prefix for code blocks' copy keys and selectors (`<scope>-code-<i>`).
    pub scope: &'a str,
    /// The copy key showing its "Copied" state, if any.
    pub copied: Option<&'a str>,
    /// Where code blocks keep their highlighting between renders, keyed by block index.
    pub highlights: Option<&'a HighlightCache>,
}

/// Draw parsed markdown as a column of blocks. Fenced code blocks get a header with a Copy button when
/// `on_copy` is given; with `select` (the context, the transcript row, and the row's running segment counter)
/// every block takes part in mouse-drag selection.
pub fn render(
    blocks: &[MdBlock],
    opts: RenderOptions<'_>,
    on_copy: Option<CopyCallback>,
    select: Option<(&SelectContext, usize, &mut usize)>,
    theme: &Theme,
) -> AnyElement {
    let mut local_seg = 0usize;
    let (ctx, row_ix, seg_ix) = match select {
        Some((ctx, row, seg)) => (Some(ctx), row, seg),
        None => (None, 0, &mut local_seg),
    };
    render_inner(blocks, opts, on_copy, ctx, row_ix, seg_ix, theme)
}

fn block_top_gap(prev: Option<&MdBlock>, curr: &MdBlock) -> gpui::Pixels {
    let Some(prev) = prev else {
        return px(0.0);
    };
    match (prev, curr) {
        (MdBlock::Item { .. }, MdBlock::Item { .. }) => px(4.0),
        (_, MdBlock::Heading { level, .. }) if *level <= 2 => px(14.0),
        (_, MdBlock::Heading { .. }) => px(10.0),
        (MdBlock::Heading { .. }, _) => px(6.0),
        (_, MdBlock::Code { .. } | MdBlock::Table { .. }) => px(10.0),
        _ => px(9.0),
    }
}

fn render_inner(
    blocks: &[MdBlock],
    opts: RenderOptions<'_>,
    on_copy: Option<CopyCallback>,
    select: Option<&SelectContext>,
    row_ix: usize,
    seg_ix: &mut usize,
    theme: &Theme,
) -> AnyElement {
    let children: Vec<AnyElement> = blocks
        .iter()
        .enumerate()
        .map(|(i, block)| {
            let gap = block_top_gap(i.checked_sub(1).and_then(|p| blocks.get(p)), block);
            let el = render_block(
                block,
                i,
                opts,
                on_copy.clone(),
                select,
                (row_ix, &mut *seg_ix),
                theme,
            );
            if gap > px(0.0) {
                div().w_full().pt(gap).child(el).into_any_element()
            } else {
                el
            }
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .text_size(px(13.5))
        .line_height(px(22.0))
        .text_color(theme.text)
        .children(children)
        .into_any_element()
}

fn render_block(
    block: &MdBlock,
    index: usize,
    opts: RenderOptions<'_>,
    on_copy: Option<CopyCallback>,
    select: Option<&SelectContext>,
    (row_ix, seg_ix): (usize, &mut usize),
    theme: &Theme,
) -> AnyElement {
    match block {
        MdBlock::Paragraph { text, quoted } => div()
            .w_full()
            .when(*quoted, |d| {
                d.pl(Theme::SPACE_3)
                    .pr(Theme::SPACE_3)
                    .py(px(6.0))
                    .rounded_r(Theme::RADIUS_SM)
                    .bg(if theme.is_translucent() {
                        theme.raised.alpha(0.24)
                    } else {
                        theme.raised.alpha(0.35)
                    })
                    .border_l_2()
                    .border_color(theme.accent.alpha(0.6))
                    .text_color(theme.text_muted)
            })
            .child(render_inline(
                text,
                select.map(|ctx| (ctx, row_ix, &mut *seg_ix)),
                theme,
            ))
            .into_any_element(),
        MdBlock::Heading { level, text } => div()
            .w_full()
            .text_size(if *level == 1 {
                px(17.0)
            } else if *level == 2 {
                px(15.0)
            } else {
                px(13.5)
            })
            .line_height(if *level <= 2 { px(24.0) } else { px(21.0) })
            .font_weight(if *level == 1 {
                FontWeight::BOLD
            } else {
                FontWeight::SEMIBOLD
            })
            .child(render_inline(
                text,
                select.map(|ctx| (ctx, row_ix, &mut *seg_ix)),
                theme,
            ))
            .into_any_element(),
        MdBlock::Code { lang, text } => {
            let sel = select.map(|ctx| {
                let seg = SegmentId::new(row_ix, *seg_ix);
                *seg_ix += 1;
                (ctx, seg)
            });
            let code = CodeBlock {
                lang,
                text,
                diff: lang == "diff",
                select: sel,
                highlights: opts.highlights.map(|cache| (cache, index as u64)),
            };
            match on_copy {
                Some(cb) => code_block_with_copy(
                    code,
                    text,
                    (format!("{}-code-{index}", opts.scope), opts.copied, cb),
                    theme,
                ),
                None => code_block(code, theme),
            }
        }
        MdBlock::Item {
            depth,
            marker,
            text,
        } => div()
            .flex()
            .gap(Theme::SPACE_2)
            .w_full()
            .pl(px(16.0 * *depth as f32))
            .child(
                div()
                    .flex_none()
                    .min_w(px(14.0))
                    .text_color(theme.text_subtle)
                    .child(marker.clone()),
            )
            .child(div().flex_1().min_w_0().child(render_inline(
                text,
                select.map(|ctx| (ctx, row_ix, &mut *seg_ix)),
                theme,
            )))
            .into_any_element(),
        MdBlock::Rule => div()
            .w_full()
            .my(Theme::SPACE_1)
            .h(px(1.0))
            .bg(theme.border_subtle)
            .into_any_element(),
        MdBlock::Table { rows } => {
            let row_count = rows.len();
            let row_els: Vec<AnyElement> = rows
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let cells: Vec<AnyElement> = row
                        .iter()
                        .map(|cell| {
                            let content: AnyElement = if let Some(ctx) = select {
                                let seg = SegmentId::new(row_ix, *seg_ix);
                                *seg_ix += 1;
                                selectable_plain(seg, cell.clone(), ctx, theme)
                            } else {
                                cell.clone().into_any_element()
                            };
                            div()
                                .flex_1()
                                .min_w_0()
                                .px(px(10.0))
                                .py(px(6.0))
                                .child(content)
                                .into_any_element()
                        })
                        .collect();
                    div()
                        .flex()
                        .w_full()
                        .when(i == 0, |r| {
                            r.bg(if theme.is_translucent() {
                                theme.raised.alpha(0.48)
                            } else {
                                theme.raised.alpha(0.75)
                            })
                            .font_weight(FontWeight::SEMIBOLD)
                            .border_b_1()
                            .border_color(theme.border)
                        })
                        .when(i > 0 && i + 1 < row_count, |r| {
                            r.border_b_1().border_color(theme.border_subtle.alpha(0.45))
                        })
                        .when(i > 0 && i % 2 == 0, |r| {
                            r.bg(if theme.is_translucent() {
                                theme.raised.alpha(0.18)
                            } else {
                                theme.raised.alpha(0.28)
                            })
                        })
                        .children(cells)
                        .into_any_element()
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .w_full()
                .font_family("Menlo")
                .text_size(Theme::TEXT_SM)
                .border_1()
                .border_color(theme.border_subtle)
                .rounded(px(8.0))
                .overflow_hidden()
                .children(row_els)
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inline(text: &str) -> Inline {
        Inline {
            text: text.to_owned(),
            spans: Vec::new(),
            links: Vec::new(),
        }
    }

    #[test]
    fn paragraphs_headings_and_inline_styles() {
        let blocks =
            parse("# Title\n\nSome **bold** and `code` and [a link](http://x).\n\n> quoted");
        assert_eq!(
            blocks[0],
            MdBlock::Heading {
                level: 1,
                text: Inline {
                    text: "Title".into(),
                    spans: vec![(
                        0..5,
                        InlineStyle {
                            bold: true,
                            ..InlineStyle::default()
                        }
                    )],
                    links: Vec::new(),
                },
            }
        );
        let MdBlock::Paragraph { text, quoted } = &blocks[1] else {
            panic!("paragraph: {blocks:?}");
        };
        assert!(!quoted);
        assert_eq!(text.text, "Some bold and code and a link.");
        assert_eq!(text.links.len(), 1);
        assert_eq!(&text.text[text.links[0].0.clone()], "a link");
        assert_eq!(text.links[0].1, "http://x");
        let styled: Vec<(&str, InlineStyle)> = text
            .spans
            .iter()
            .map(|(r, s)| (&text.text[r.clone()], *s))
            .collect();
        assert_eq!(styled[0].0, "bold");
        assert!(styled[0].1.bold);
        assert_eq!(styled[1].0, "code");
        assert!(styled[1].1.code);
        assert_eq!(styled[2].0, "a link");
        assert!(styled[2].1.link);
        assert_eq!(
            blocks[2],
            MdBlock::Paragraph {
                text: inline("quoted"),
                quoted: true
            }
        );
    }

    #[test]
    fn lists_number_nest_and_mark_tasks() {
        let blocks = parse("1. one\n2. two\n   - inner\n- [x] done\n");
        let items: Vec<(usize, &str, &str)> = blocks
            .iter()
            .filter_map(|b| match b {
                MdBlock::Item {
                    depth,
                    marker,
                    text,
                } => Some((*depth, marker.as_str(), text.text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            items,
            [
                (0, "1.", "one"),
                (0, "2.", "two"),
                (1, "•", "inner"),
                (0, "☑", "done")
            ]
        );
    }

    #[test]
    fn code_blocks_keep_their_text_and_language() {
        let blocks = parse("```diff\n-old\n+new\n```\n\n    indented\n");
        assert_eq!(
            blocks,
            [
                MdBlock::Code {
                    lang: "diff".into(),
                    text: "-old\n+new".into()
                },
                MdBlock::Code {
                    lang: String::new(),
                    text: "indented".into()
                }
            ]
        );
    }

    #[test]
    fn tables_and_rules() {
        let blocks = parse("| a | b |\n|---|---|\n| 1 | 2 |\n\n---\n");
        assert_eq!(
            blocks,
            [
                MdBlock::Table {
                    rows: vec![vec!["a".into(), "b".into()], vec!["1".into(), "2".into()]]
                },
                MdBlock::Rule
            ]
        );
    }

    #[test]
    fn diff_lines_take_status_colours() {
        let theme = Theme::dark();
        assert_eq!(diff_line_color("+x", &theme), theme.success);
        assert_eq!(diff_line_color("-x", &theme), theme.danger);
        assert_eq!(diff_line_color("@@ -1 +1 @@", &theme), theme.accent);
        assert_eq!(diff_line_color("+++ b/x", &theme), theme.text_muted);
        assert_eq!(diff_line_color(" x", &theme), theme.text_muted);
    }
}
