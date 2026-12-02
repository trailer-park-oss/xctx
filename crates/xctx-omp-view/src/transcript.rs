//! The transcript: a [`SessionModel`]'s entries flattened into rows and drawn in a virtualised GPUI list that
//! follows the tail while the agent streams. Only rows whose content changed are re-measured on an update.
//!
//! [`Transcript`] is its own entity so the pane can draw it as a cached view: a spinner frame or a keystroke in
//! the composer re-renders the pane around it, not its rows. Everything that changes what it draws (a new
//! snapshot, a toggled card, the selection, the copy feedback, the search query) notifies the transcript entity.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Context, EntityId, FollowMode, FontWeight, ListAlignment, ListState,
    SharedString, Subscription, Window, div, prelude::*, px,
};
use xctx_omp::{AssistantEntry, Block, Entry, Level, SessionModel, StopReason};
use xctx_ui::motion::{
    AnimationExt as _, SPRING_BOUNCY, SpringAnimation, ambient_enabled, notify_on_activation,
};
use xctx_ui::{
    Badge, Button, ButtonSize, ButtonVariant, Icon, IconName, IconSize, ScrollableElement as _,
    Theme, Tone,
};

use crate::callbacks::CopyCallback;
use crate::markdown::{self, HighlightCache, MdBlock};
use crate::selectable::{SegmentId, SelectContext, find_matches, selectable_plain};
use crate::tool_card::{self, OpenFileHandler};
use crate::widgets::{CopyButton, hover_actions};

/// Callback invoked when the user clicks Edit on a previous user message to load it into the composer.
pub type EditPromptCallback = Rc<dyn Fn(String, &mut App)>;

/// Optional interactive callbacks and selection state the transcript draws with ([`Transcript::options_mut`]).
#[derive(Clone, Default)]
pub struct TranscriptOptions {
    /// Active "Copied" feedback key.
    pub copied: Option<String>,
    /// One-click Copy button callback.
    pub on_copy: Option<CopyCallback>,
    /// Mouse-drag selection & search highlight context.
    pub select: Option<SelectContext>,
    /// Open-file button callback on Read/Edit/Write tool cards.
    pub on_open_file: Option<OpenFileHandler>,
    /// Edit-prompt callback on user messages.
    pub on_edit_prompt: Option<EditPromptCallback>,
    /// Worktree root directory used to display tool paths cleanly as relative paths.
    pub worktree_root: Option<SharedString>,
}

/// One row of the transcript, addressed by where its content sits in the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowKey {
    /// A user (or agent-sent) message: `entries[i]`.
    User(usize),
    /// Block `block` of the assistant message `entries[entry]`.
    Block {
        /// The entry.
        entry: usize,
        /// The block.
        block: usize,
    },
    /// A contiguous run of 2+ consecutive `Edit`/`Write` tool calls collapsed into one grouped file-changes
    /// card, spanning `(start_entry, start_block)` through `(end_entry, end_block)` inclusive.
    EditGroup {
        /// First assistant entry index in the run.
        start_entry: usize,
        /// First block index within `start_entry`.
        start_block: usize,
        /// Last assistant entry index in the run (inclusive).
        end_entry: usize,
        /// Last block index within `end_entry` (inclusive).
        end_block: usize,
    },
    /// How the assistant message `entries[i]` stopped, when it failed or was aborted.
    Stop(usize),
    /// A notice: `entries[i]`.
    Notice(usize),
}

fn shows_stop(a: &AssistantEntry) -> bool {
    !a.streaming
        && (a.error.is_some() || a.stop_reason.as_ref().is_some_and(StopReason::is_failure))
}

fn is_edit_tool_block(model: &SessionModel, block: &Block) -> bool {
    let Block::ToolCall(id) = block else {
        return false;
    };
    model
        .tools
        .get(id)
        .is_some_and(|run| tool_card::is_file_edit_tool(&run.name))
}

struct PendingEditRun {
    start_entry: usize,
    start_block: usize,
    end_entry: usize,
    end_block: usize,
    count: usize,
}

fn flush_edit_run(pending: &mut Option<PendingEditRun>, out: &mut Vec<RowKey>) {
    let Some(run) = pending.take() else {
        return;
    };
    if run.count <= 1 {
        out.push(RowKey::Block {
            entry: run.start_entry,
            block: run.start_block,
        });
    } else {
        out.push(RowKey::EditGroup {
            start_entry: run.start_entry,
            start_block: run.start_block,
            end_entry: run.end_entry,
            end_block: run.end_block,
        });
    }
}

/// Append the rows `model` shows to `out`, in transcript order. Blank text blocks (a block that has only started)
/// get no row; 2+ consecutive `Edit`/`Write` tool calls collapse into a single [`RowKey::EditGroup`].
pub fn build_rows(model: &SessionModel, out: &mut Vec<RowKey>) {
    let mut pending_edits: Option<PendingEditRun> = None;
    for (i, entry) in model.entries.iter().enumerate() {
        match entry {
            Entry::User { .. } => {
                flush_edit_run(&mut pending_edits, out);
                out.push(RowKey::User(i));
            }
            Entry::Notice { .. } => {
                flush_edit_run(&mut pending_edits, out);
                out.push(RowKey::Notice(i));
            }
            Entry::Assistant(a) => {
                for (b, block) in a.blocks.iter().enumerate() {
                    if let Block::Text(text) = block
                        && text.trim().is_empty()
                    {
                        continue;
                    }
                    if is_edit_tool_block(model, block) {
                        match &mut pending_edits {
                            Some(run) => {
                                run.end_entry = i;
                                run.end_block = b;
                                run.count += 1;
                            }
                            None => {
                                pending_edits = Some(PendingEditRun {
                                    start_entry: i,
                                    start_block: b,
                                    end_entry: i,
                                    end_block: b,
                                    count: 1,
                                });
                            }
                        }
                    } else {
                        flush_edit_run(&mut pending_edits, out);
                        out.push(RowKey::Block { entry: i, block: b });
                    }
                }
                if shows_stop(a) {
                    flush_edit_run(&mut pending_edits, out);
                    out.push(RowKey::Stop(i));
                }
            }
        }
    }
    flush_edit_run(&mut pending_edits, out);
}

fn assistant(model: &SessionModel, entry: usize) -> Option<&AssistantEntry> {
    match model.entries.get(entry) {
        Some(Entry::Assistant(a)) => Some(a),
        _ => None,
    }
}

fn block(model: &SessionModel, entry: usize, index: usize) -> Option<&Block> {
    assistant(model, entry)?.blocks.get(index)
}

fn edit_group_ids(
    model: &SessionModel,
    start_entry: usize,
    start_block: usize,
    end_entry: usize,
    end_block: usize,
) -> Vec<&str> {
    let mut ids = Vec::new();
    for e in start_entry..=end_entry {
        let Some(a) = assistant(model, e) else {
            continue;
        };
        let b_start = if e == start_entry { start_block } else { 0 };
        let b_end = if e == end_entry {
            end_block.min(a.blocks.len().saturating_sub(1))
        } else {
            a.blocks.len().saturating_sub(1)
        };
        if b_start > b_end || a.blocks.is_empty() {
            continue;
        }
        for blk in &a.blocks[b_start..=b_end] {
            if let Block::ToolCall(id) = blk {
                ids.push(id.as_str());
            }
        }
    }
    ids
}

/// Whether `key` draws the same thing in `old` as in `new`. An entry or tool call the reducer did not write keeps
/// its shared pointer, so most rows are settled without comparing their contents.
fn same(old: &SessionModel, new: &SessionModel, key: RowKey) -> bool {
    match key {
        RowKey::User(i) | RowKey::Notice(i) => old.entries.same_at(i, &new.entries),
        RowKey::Stop(i) => {
            if old.entries.ptr_eq_at(i, &new.entries) {
                return true;
            }
            let pick = |m: &SessionModel| {
                assistant(m, i).map(|a| (a.stop_reason.clone(), a.error.clone()))
            };
            pick(old) == pick(new)
        }
        RowKey::Block { entry, block: b } => {
            let is = block(new, entry, b);
            if !old.entries.ptr_eq_at(entry, &new.entries) && block(old, entry, b) != is {
                return false;
            }
            match is {
                Some(Block::ToolCall(id)) => old.tools.same(id, &new.tools),
                _ => true,
            }
        }
        RowKey::EditGroup {
            start_entry,
            start_block,
            end_entry,
            end_block,
        } => {
            let old_ids = edit_group_ids(old, start_entry, start_block, end_entry, end_block);
            let new_ids = edit_group_ids(new, start_entry, start_block, end_entry, end_block);
            old_ids == new_ids && new_ids.iter().all(|id| old.tools.same(id, &new.tools))
        }
    }
}

/// The first row that differs between the old rows of `old` and the new rows of `new`; every row before it
/// draws the same and keeps its measured height.
pub fn first_change(
    old: &SessionModel,
    old_rows: &[RowKey],
    new: &SessionModel,
    new_rows: &[RowKey],
) -> usize {
    old_rows
        .iter()
        .zip(new_rows)
        .position(|(a, b)| a != b || !same(old, new, *b))
        .unwrap_or(old_rows.len().min(new_rows.len()))
}

/// What a row keeps between renders until its content changes: its parsed markdown and its code blocks'
/// syntax highlighting.
#[derive(Default)]
struct RowCache {
    markdown: OnceCell<Vec<MdBlock>>,
    highlights: HighlightCache,
}

/// The transcript list and what it remembers between snapshots: the rows, their parsed markdown and highlighting,
/// and which tool cards and thinking blocks are open.
///
/// As an entity it draws itself with its [`TranscriptOptions`]; whoever changes the options, the model, or the
/// open cards from outside must notify it.
pub struct Transcript {
    state: ListState,
    model: Arc<SessionModel>,
    rows: Rc<Vec<RowKey>>,
    scratch: Vec<RowKey>,
    cache: Rc<RefCell<HashMap<RowKey, Rc<RowCache>>>>,
    open_tools: Rc<RefCell<HashSet<String>>>,
    open_edit_groups: Rc<RefCell<HashMap<String, bool>>>,
    open_edit_files: Rc<RefCell<HashSet<String>>>,
    open_thinking: Rc<RefCell<HashSet<RowKey>>>,
    fresh: Rc<RefCell<HashMap<RowKey, Instant>>>,
    options: TranscriptOptions,
    activation: Option<Subscription>,
}

impl Transcript {
    /// An empty transcript that follows the newest row.
    pub fn new() -> Self {
        let state = ListState::new(0, ListAlignment::Top, px(400.0));
        state.set_follow_mode(FollowMode::Tail);
        Transcript {
            state,
            model: Arc::new(SessionModel::new()),
            rows: Rc::new(Vec::new()),
            scratch: Vec::new(),
            cache: Rc::default(),
            open_tools: Rc::default(),
            open_edit_groups: Rc::default(),
            open_edit_files: Rc::default(),
            open_thinking: Rc::default(),
            fresh: Rc::default(),
            options: TranscriptOptions::default(),
            activation: None,
        }
    }

    /// The callbacks, selection and feedback the rows draw with. Notify the transcript after changing them.
    pub fn options_mut(&mut self) -> &mut TranscriptOptions {
        &mut self.options
    }

    /// Show `model`: rows from the first changed one on are replaced and re-measured, the rest are kept.
    pub fn set_model(&mut self, model: Arc<SessionModel>) {
        let mut next = std::mem::take(&mut self.scratch);
        next.clear();
        build_rows(&model, &mut next);
        let at = first_change(&self.model, &self.rows, &model, &next);
        let old_len = self.rows.len();
        // The first rows a transcript ever receives are a loaded or resumed history, never live messages.
        if old_len > 0 && is_live_append(old_len, next.len()) {
            let now = Instant::now();
            let mut fresh = self.fresh.borrow_mut();
            fresh.retain(|_, at| now.duration_since(*at) < ENTER_WINDOW);
            for &key in &next[old_len..] {
                fresh.insert(key, now);
            }
        }
        if at < old_len || at < next.len() {
            self.state.splice(at..old_len, next.len() - at);
            let mut cache = self.cache.borrow_mut();
            for key in &self.rows[at..] {
                cache.remove(key);
            }
        }
        if next.len() < old_len && model.entries.len() < self.model.entries.len() {
            self.open_tools.borrow_mut().clear();
            self.open_edit_groups.borrow_mut().clear();
            self.open_edit_files.borrow_mut().clear();
            self.open_thinking.borrow_mut().clear();
        }
        self.model = model;
        let rows = Rc::make_mut(&mut self.rows);
        std::mem::swap(rows, &mut next);
        self.scratch = next;
    }

    /// The rows shown, in order.
    pub fn rows(&self) -> &[RowKey] {
        &self.rows
    }

    /// Whether there is nothing to show.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Whether every tool call in the current session is expanded.
    pub fn all_tools_open(&self) -> bool {
        !self.model.tools.is_empty() && {
            let open = self.open_tools.borrow();
            self.model.tools.keys().all(|id| open.contains(id))
        }
    }

    /// Expand every tool card in the transcript and remeasure list heights.
    pub fn expand_all_tools(&self) {
        {
            let mut open = self.open_tools.borrow_mut();
            let mut open_files = self.open_edit_files.borrow_mut();
            for id in self.model.tools.keys() {
                open.insert(id.to_owned());
                open_files.insert(id.to_owned());
            }
            let mut open_groups = self.open_edit_groups.borrow_mut();
            for key in self.rows.iter() {
                if let RowKey::EditGroup {
                    start_entry,
                    start_block,
                    end_entry,
                    end_block,
                } = *key
                    && let Some(first_id) =
                        edit_group_ids(&self.model, start_entry, start_block, end_entry, end_block)
                            .first()
                {
                    open_groups.insert((*first_id).to_owned(), true);
                }
            }
        }
        self.state.remeasure();
    }

    /// Collapse every tool card in the transcript and remeasure list heights.
    pub fn collapse_all_tools(&self) {
        self.open_tools.borrow_mut().clear();
        self.open_edit_files.borrow_mut().clear();
        self.open_edit_groups.borrow_mut().clear();
        self.state.remeasure();
    }

    /// Whether the list is currently at (or near) the bottom.
    pub fn is_scrolled_to_end(&self) -> bool {
        self.state.is_scrolled_to_end().unwrap_or(true)
    }

    /// Scroll to the newest row in the transcript and resume tail following.
    pub fn scroll_to_end(&self) {
        self.state.scroll_to_end();
        self.state.set_follow_mode(FollowMode::Tail);
    }

    /// Scroll to reveal transcript row `ix` (for in-session search).
    pub fn scroll_to_row(&self, ix: usize) {
        self.state.scroll_to_reveal_item(ix);
    }

    /// Indices of rows whose visible text matches `query` (case-insensitive).
    pub fn search_rows(&self, query: &str) -> Vec<usize> {
        if query.trim().is_empty() {
            return Vec::new();
        }
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(ix, key)| {
                let text = row_search_text(&self.model, *key);
                (!find_matches(&text, query).is_empty()).then_some(ix)
            })
            .collect()
    }

    /// Format the full session transcript as Markdown (messages, tool summaries/diffs, and notices).
    pub fn format_markdown(&self) -> String {
        format_transcript_markdown(&self.model)
    }

    /// The last non-empty assistant text response in the transcript, if any.
    pub fn last_reply(&self) -> Option<String> {
        last_assistant_reply(&self.model)
    }

    /// Whether [`Transcript::format_markdown`] has anything to give, without building it.
    pub fn has_markdown(&self) -> bool {
        transcript_has_markdown(&self.model)
    }

    /// The list element; `view` (the transcript entity) is notified when a card is opened or closed.
    fn render_list(&self, view: EntityId) -> AnyElement {
        let opts = self.options.clone();
        let ctx = RowContext {
            model: self.model.clone(),
            rows: self.rows.clone(),
            cache: self.cache.clone(),
            open_tools: self.open_tools.clone(),
            open_edit_groups: self.open_edit_groups.clone(),
            open_edit_files: self.open_edit_files.clone(),
            open_thinking: self.open_thinking.clone(),
            fresh: self.fresh.clone(),
            state: self.state.clone(),
            view,
            copied: opts.copied,
            on_copy: opts.on_copy,
            select: opts.select,
            on_open_file: opts.on_open_file,
            on_edit_prompt: opts.on_edit_prompt,
            worktree_root: opts.worktree_root,
        };
        div()
            .relative()
            .size_full()
            .child(
                gpui::list(self.state.clone(), move |ix, window, cx| {
                    tool_card::set_ambient(ambient_enabled(window, cx));
                    ctx.row(ix, cx)
                })
                .size_full(),
            )
            .vertical_scrollbar(&self.state)
            .into_any_element()
    }
}

impl Render for Transcript {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Ambient effects (a running card's pulse) follow window activation, which notifies nothing by itself.
        if self.activation.is_none() {
            self.activation = Some(notify_on_activation(window, cx));
        }
        self.render_list(cx.entity_id())
    }
}

fn tool_run_search_text(run: &xctx_omp::ToolRun) -> String {
    let mut s = format!("{} {}", tool_card::title(run), tool_card::summary(run));
    if let Some(diff) = tool_card::edit_diff(run) {
        s.push('\n');
        s.push_str(diff);
    }
    if !run.output.is_empty() {
        s.push('\n');
        s.push_str(&run.output);
    }
    s
}

fn row_search_text(model: &SessionModel, key: RowKey) -> String {
    match key {
        RowKey::User(i) => match model.entries.get(i) {
            Some(Entry::User { text, .. }) => text.clone(),
            _ => String::new(),
        },
        RowKey::Notice(i) => match model.entries.get(i) {
            Some(Entry::Notice { text, .. }) => text.clone(),
            _ => String::new(),
        },
        RowKey::Stop(i) => assistant(model, i)
            .and_then(|a| a.error.clone())
            .unwrap_or_default(),
        RowKey::Block { entry, block: b } => match block(model, entry, b) {
            Some(Block::Text(t) | Block::Thinking(t)) => t.clone(),
            Some(Block::ToolCall(id)) => model
                .tools
                .get(id)
                .map(tool_run_search_text)
                .unwrap_or_default(),
            _ => String::new(),
        },
        RowKey::EditGroup {
            start_entry,
            start_block,
            end_entry,
            end_block,
        } => edit_group_ids(model, start_entry, start_block, end_entry, end_block)
            .into_iter()
            .filter_map(|id| model.tools.get(id).map(tool_run_search_text))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// Whether [`format_transcript_markdown`] would give anything for `model`.
pub(crate) fn transcript_has_markdown(model: &SessionModel) -> bool {
    model.entries.iter().any(|entry| match entry {
        Entry::User { .. } | Entry::Notice { .. } => true,
        Entry::Assistant(a) => a.blocks.iter().any(|block| match block {
            Block::Text(text) => !text.trim().is_empty(),
            Block::ToolCall(id) => model.tools.contains_key(id),
            _ => false,
        }),
    })
}

/// Format `model`'s transcript as readable Markdown for the clipboard.
pub fn format_transcript_markdown(model: &SessionModel) -> String {
    let mut out = String::new();
    for entry in &model.entries {
        match entry {
            Entry::User {
                text, from_agent, ..
            } => {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(if *from_agent {
                    "## Agent\n\n"
                } else {
                    "## You\n\n"
                });
                out.push_str(text.trim_end());
            }
            Entry::Notice { text, .. } => {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str("> ");
                out.push_str(text.trim());
            }
            Entry::Assistant(a) => {
                let mut parts: Vec<String> = Vec::new();
                for block in &a.blocks {
                    match block {
                        Block::Text(text) if !text.trim().is_empty() => {
                            parts.push(text.trim_end().to_owned());
                        }
                        Block::ToolCall(id) => {
                            if let Some(run) = model.tools.get(id) {
                                let head = format!(
                                    "### {} `{}`",
                                    tool_card::title(run),
                                    tool_card::summary(run)
                                );
                                if let Some(payload) = tool_card::copyable_text(run) {
                                    let edit = tool_card::ToolKind::of(&run.name)
                                        == tool_card::ToolKind::Edit;
                                    let lang = if edit { "diff" } else { "" };
                                    parts.push(format!("{head}\n```{lang}\n{payload}\n```"));
                                } else {
                                    parts.push(head);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if !parts.is_empty() {
                    if !out.is_empty() {
                        out.push_str("\n\n");
                    }
                    out.push_str("## Assistant\n\n");
                    out.push_str(&parts.join("\n\n"));
                }
            }
        }
    }
    out
}

/// Whether [`last_assistant_reply`] would give anything for `model`, without building it.
pub(crate) fn has_assistant_reply(model: &SessionModel) -> bool {
    model.entries.iter().any(|entry| {
        matches!(entry, Entry::Assistant(a) if a.blocks.iter().any(
            |b| matches!(b, Block::Text(t) if !t.trim().is_empty())
        ))
    })
}

/// Return the last assistant entry's text blocks joined by blank lines, if any.
pub fn last_assistant_reply(model: &SessionModel) -> Option<String> {
    for entry in model.entries.iter().rev() {
        if let Entry::Assistant(a) = entry {
            let texts: Vec<&str> = a
                .blocks
                .iter()
                .filter_map(|b| match b {
                    Block::Text(t) if !t.trim().is_empty() => Some(t.trim_end()),
                    _ => None,
                })
                .collect();
            if !texts.is_empty() {
                return Some(texts.join("\n\n"));
            }
        }
    }
    None
}

impl Default for Transcript {
    fn default() -> Self {
        Self::new()
    }
}

/// How long a freshly appended row keeps its enter animation; longer than the spring takes to settle, so a
/// row scrolled back into view later never replays it.
const ENTER_WINDOW: Duration = Duration::from_millis(1000);
/// The most rows appended at once that still count as live messages; bigger jumps are history loads.
const MAX_LIVE_APPEND: usize = 4;

/// Whether going from `old_len` to `new_len` rows is a few new messages arriving, not a history load.
fn is_live_append(old_len: usize, new_len: usize) -> bool {
    new_len > old_len && new_len - old_len <= MAX_LIVE_APPEND
}

fn toggle_tool(open: &RefCell<HashSet<String>>, id: &str) {
    let mut open = open.borrow_mut();
    if !open.remove(id) {
        open.insert(id.to_owned());
    }
}

struct RowContext {
    model: Arc<SessionModel>,
    rows: Rc<Vec<RowKey>>,
    cache: Rc<RefCell<HashMap<RowKey, Rc<RowCache>>>>,
    open_tools: Rc<RefCell<HashSet<String>>>,
    open_edit_groups: Rc<RefCell<HashMap<String, bool>>>,
    open_edit_files: Rc<RefCell<HashSet<String>>>,
    open_thinking: Rc<RefCell<HashSet<RowKey>>>,
    fresh: Rc<RefCell<HashMap<RowKey, Instant>>>,
    state: ListState,
    view: EntityId,
    copied: Option<String>,
    on_copy: Option<CopyCallback>,
    select: Option<SelectContext>,
    on_open_file: Option<OpenFileHandler>,
    on_edit_prompt: Option<EditPromptCallback>,
    worktree_root: Option<SharedString>,
}

/// The text of entry `entry` to copy: a message or notice, or block `block` of an assistant message.
fn entry_text(entry: &Entry, block: Option<usize>) -> Option<String> {
    match (entry, block) {
        (Entry::User { text, .. } | Entry::Notice { text, .. }, None) => Some(text.clone()),
        (Entry::Assistant(a), Some(b)) => match a.blocks.get(b) {
            Some(Block::Text(text) | Block::Thinking(text)) => Some(text.clone()),
            _ => None,
        },
        _ => None,
    }
}

impl RowContext {
    /// The Copy button of row `ix`'s text: entry `entry`'s message, or its block `block`. The text is read from
    /// the shared entry when the button is clicked.
    fn copy_button(
        &self,
        copy_key: String,
        selector: String,
        tooltip: &'static str,
        show_label: bool,
        (entry, block): (usize, Option<usize>),
    ) -> Option<Button> {
        let on_copy = self.on_copy.clone()?;
        let shared = self.model.entries.shared(entry)?.clone();
        Some(
            CopyButton::new(SharedString::from(format!("omp-btn-{copy_key}")), copy_key)
                .labels(if show_label { "Copy" } else { "" }, "Copied")
                .tooltip(tooltip)
                .selector(selector)
                .build(self.copied.as_deref(), on_copy, move || {
                    entry_text(&shared, block)
                }),
        )
    }

    /// Row `key`'s cache, made on first use.
    fn row_cache(&self, key: RowKey) -> Rc<RowCache> {
        self.cache.borrow_mut().entry(key).or_default().clone()
    }

    fn row(&self, ix: usize, cx: &mut App) -> AnyElement {
        let theme = Theme::of(cx);
        let Some(&key) = self.rows.get(ix) else {
            return div().into_any_element();
        };
        let mut seg_ix = 0usize;
        let content = match key {
            RowKey::User(i) => match self.model.entries.get(i) {
                Some(Entry::User {
                    text,
                    images,
                    from_agent,
                }) => {
                    let copy_key = format!("user-{ix}");
                    let is_copied = self.copied.as_deref() == Some(copy_key.as_str());
                    let copy_btn = (!text.trim().is_empty())
                        .then(|| {
                            self.copy_button(
                                copy_key,
                                format!("omp-copy-user-{ix}"),
                                "Copy message",
                                false,
                                (i, None),
                            )
                        })
                        .flatten();
                    let edit_btn = (!from_agent && !text.trim().is_empty())
                        .then(|| {
                            let on_edit = self.on_edit_prompt.clone()?;
                            let shared = self.model.entries.shared(i)?.clone();
                            Some(
                                Button::new(SharedString::from(format!("omp-edit-user-{ix}")), "")
                                    .icon(IconName::PenTool)
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Compact)
                                    .tooltip("Edit in composer")
                                    .selector(format!("omp-edit-user-{ix}"))
                                    .on_click(move |_, _, cx| {
                                        if let Some(text) = entry_text(&shared, None) {
                                            on_edit(text, cx);
                                        }
                                    }),
                            )
                        })
                        .flatten();
                    let body = if let Some(sel) = &self.select {
                        let seg = SegmentId::new(ix, seg_ix);
                        seg_ix += 1;
                        selectable_plain(seg, text.clone(), sel, &theme)
                    } else {
                        text.clone().into_any_element()
                    };
                    let _ = seg_ix;
                    user_row(
                        ix,
                        body,
                        *images,
                        *from_agent,
                        is_copied,
                        edit_btn,
                        copy_btn,
                        &theme,
                    )
                }
                _ => div().into_any_element(),
            },
            RowKey::Notice(i) => match self.model.entries.get(i) {
                Some(Entry::Notice { level, text }) => {
                    let copy_key = format!("notice-{ix}");
                    let is_copied = self.copied.as_deref() == Some(copy_key.as_str());
                    let copy_btn = (!text.trim().is_empty())
                        .then(|| {
                            self.copy_button(
                                copy_key,
                                format!("omp-copy-notice-{ix}"),
                                "Copy notice",
                                false,
                                (i, None),
                            )
                        })
                        .flatten();
                    let body = if let Some(sel) = &self.select {
                        let seg = SegmentId::new(ix, seg_ix);
                        selectable_plain(seg, text.clone(), sel, &theme)
                    } else {
                        text.clone().into_any_element()
                    };
                    notice_row(ix, *level, body, is_copied, copy_btn, &theme)
                }
                _ => div().into_any_element(),
            },
            RowKey::Stop(i) => match assistant(&self.model, i) {
                Some(a) => stop_row(a, &theme),
                None => div().into_any_element(),
            },
            RowKey::EditGroup {
                start_entry,
                start_block,
                end_entry,
                end_block,
            } => {
                let runs: Vec<&Arc<xctx_omp::ToolRun>> =
                    edit_group_ids(&self.model, start_entry, start_block, end_entry, end_block)
                        .into_iter()
                        .filter_map(|id| self.model.tools.shared(id))
                        .collect();
                if let Some(first) = runs.first() {
                    let group_id = first.id.clone();
                    let group_open_override =
                        self.open_edit_groups.borrow().get(&group_id).copied();
                    let open_files_snap = self.open_edit_files.borrow();
                    let open_tools_snap = self.open_tools.borrow();

                    let groups_cb = self.open_edit_groups.clone();
                    let gid_cb = group_id.clone();
                    let state_g = self.state.clone();
                    let view = self.view;
                    let on_toggle_group =
                        Rc::new(move |next_open: bool, _: &mut _, cx: &mut App| {
                            groups_cb.borrow_mut().insert(gid_cb.clone(), next_open);
                            state_g.remeasure_items(ix..ix + 1);
                            cx.notify(view);
                        });

                    let files_cb = self.open_edit_files.clone();
                    let tools_cb = self.open_tools.clone();
                    let state_f = self.state.clone();
                    let on_toggle_file = Rc::new(
                        move |file_key: String,
                              all_ids: Vec<String>,
                              auto_open_ids: Vec<String>,
                              _: &mut _,
                              cx: &mut App| {
                            let mut open_files = files_cb.borrow_mut();
                            let mut open_tools = tools_cb.borrow_mut();
                            let was_open = open_files.contains(&file_key)
                                || all_ids.iter().any(|id| open_tools.contains(id));
                            if was_open {
                                open_files.remove(&file_key);
                                for id in &all_ids {
                                    open_tools.remove(id);
                                }
                            } else {
                                open_files.insert(file_key);
                                for id in auto_open_ids {
                                    open_tools.insert(id);
                                }
                            }
                            drop(open_tools);
                            drop(open_files);
                            state_f.remeasure_items(ix..ix + 1);
                            cx.notify(view);
                        },
                    );

                    let tools_h = self.open_tools.clone();
                    let state_h = self.state.clone();
                    let on_toggle_hunk = Rc::new(move |id: String, _: &mut _, cx: &mut App| {
                        toggle_tool(&tools_h, &id);
                        state_h.remeasure_items(ix..ix + 1);
                        cx.notify(view);
                    });

                    let tools_b = self.open_tools.clone();
                    let state_b = self.state.clone();
                    let on_set_file_hunks = Rc::new(
                        move |ids: Vec<String>, open: bool, _: &mut _, cx: &mut App| {
                            {
                                let mut open_tools = tools_b.borrow_mut();
                                for id in ids {
                                    if open {
                                        open_tools.insert(id);
                                    } else {
                                        open_tools.remove(&id);
                                    }
                                }
                            }
                            state_b.remeasure_items(ix..ix + 1);
                            cx.notify(view);
                        },
                    );

                    tool_card::edit_group_card(
                        tool_card::EditGroupProps {
                            group_id: &group_id,
                            runs: &runs,
                            group_open_override,
                            open_files: &open_files_snap,
                            open_tools: &open_tools_snap,
                            on_toggle_group,
                            on_toggle_file,
                            on_toggle_hunk,
                            on_set_file_hunks,
                            copied: self.copied.as_deref(),
                            on_copy: self.on_copy.clone(),
                            on_open_file: self.on_open_file.clone(),
                            worktree_root: self.worktree_root.as_deref(),
                            select: self.select.as_ref(),
                            row_ix: ix,
                            highlights: Some(&self.row_cache(key).highlights),
                        },
                        &mut seg_ix,
                        &theme,
                    )
                } else {
                    div().into_any_element()
                }
            }
            RowKey::Block { entry, block: b } => match block(&self.model, entry, b) {
                Some(Block::Text(text)) => {
                    let cache = self.row_cache(key);
                    let parsed = cache.markdown.get_or_init(|| markdown::parse(text));
                    let next_same_entry = matches!(
                        self.rows.get(ix + 1),
                        Some(
                            RowKey::Block { entry: e, .. }
                                | RowKey::EditGroup { start_entry: e, .. }
                        ) if *e == entry
                    );
                    let is_turn_tail = !next_same_entry;
                    let copy_key = format!("assistant-{ix}");
                    let is_copied = self.copied.as_deref() == Some(copy_key.as_str());
                    let model_badge = is_turn_tail
                        .then(|| assistant(&self.model, entry).and_then(|a| a.model.as_deref()))
                        .flatten()
                        .map(|m| {
                            div()
                                .text_size(Theme::TEXT_XS)
                                .text_color(theme.text_subtle)
                                .child(m.to_owned())
                        });
                    let copy_btn = self.copy_button(
                        copy_key,
                        format!("omp-copy-assistant-{ix}"),
                        "Copy response",
                        is_turn_tail,
                        (entry, Some(b)),
                    );
                    let group_name: SharedString = format!("omp-assistant-group-{ix}").into();
                    let scope = format!("row-{ix}");
                    let md = markdown::render(
                        parsed,
                        markdown::RenderOptions {
                            scope: &scope,
                            copied: self.copied.as_deref(),
                            highlights: Some(&cache.highlights),
                        },
                        self.on_copy.clone(),
                        self.select.as_ref().map(|sel| (sel, ix, &mut seg_ix)),
                        &theme,
                    );
                    let mut col = div()
                        .group(group_name.clone())
                        .relative()
                        .debug_selector(|| "omp-assistant-text".to_owned())
                        .flex()
                        .flex_col()
                        .w_full()
                        .child(md);
                    if is_turn_tail {
                        let show_bar = model_badge.is_some() || copy_btn.is_some();
                        if show_bar {
                            col = col.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(Theme::SPACE_2)
                                    .w_full()
                                    .pt(px(6.0))
                                    .when(!is_copied, |bar| {
                                        bar.opacity(0.55)
                                            .group_hover(group_name, |s| s.opacity(1.0))
                                    })
                                    .children(model_badge)
                                    .child(div().flex_1())
                                    .children(copy_btn),
                            );
                        }
                    } else if let Some(btn) = copy_btn {
                        col = col.child(
                            hover_actions(group_name, is_copied)
                                .absolute()
                                .top(px(-2.0))
                                .right_0()
                                .rounded(Theme::RADIUS_SM)
                                .border_1()
                                .border_color(theme.border_subtle.alpha(0.6))
                                .bg(theme.glass(theme.overlay, 0.85))
                                .child(btn),
                        );
                    }
                    col.into_any_element()
                }
                Some(Block::Thinking(text)) => {
                    self.thinking_row(ix, key, (entry, b), text, &mut seg_ix, &theme)
                }
                Some(Block::ToolCall(id)) => match self.model.tools.shared(id) {
                    Some(run) => {
                        let open = self.open_tools.borrow().contains(id);
                        let tools = self.open_tools.clone();
                        let state = self.state.clone();
                        let view = self.view;
                        let id = id.clone();
                        let cache = self.row_cache(key);
                        tool_card::card(
                            tool_card::CardProps {
                                run,
                                expanded: open,
                                on_toggle: Box::new(move |_, _, cx| {
                                    toggle_tool(&tools, &id);
                                    state.remeasure_items(ix..ix + 1);
                                    cx.notify(view);
                                }),
                                copied: self.copied.as_deref(),
                                on_copy: self.on_copy.clone(),
                                on_open_file: self.on_open_file.clone(),
                                worktree_root: self.worktree_root.as_deref(),
                                select: self.select.as_ref(),
                                row_ix: ix,
                                highlights: Some(&cache.highlights),
                            },
                            &mut seg_ix,
                            &theme,
                        )
                    }
                    None => div().into_any_element(),
                },
                Some(Block::Image) => image_tile(&theme),
                None => div().into_any_element(),
            },
        };
        let prev = ix.checked_sub(1).and_then(|p| self.rows.get(p)).copied();
        let (pad_top, pad_bottom) = row_spacing(&self.model, prev, key);
        let row = div()
            .flex()
            .justify_center()
            .w_full()
            .px(Theme::SPACE_4)
            .pt(pad_top)
            .pb(pad_bottom)
            .child(div().w_full().max_w(px(880.0)).min_w_0().child(content));
        let is_fresh = self
            .fresh
            .borrow()
            .get(&key)
            .is_some_and(|at| at.elapsed() < ENTER_WINDOW);
        if is_fresh {
            // Springs in with a small overshoot; a retarget-free one-shot that stops asking for frames once
            // settled and snaps under reduced motion.
            row.with_spring(
                SharedString::from(format!("omp-row-enter-{key:?}")),
                SpringAnimation::new(SPRING_BOUNCY).to(1.0f32).from(0.0),
                |el, v| {
                    el.relative()
                        .top(px((1.0 - v) * 14.0))
                        .opacity(v.clamp(0.0, 1.0))
                },
            )
            .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    fn thinking_row(
        &self,
        ix: usize,
        key: RowKey,
        (entry, block): (usize, usize),
        text: &str,
        seg_ix: &mut usize,
        theme: &Theme,
    ) -> AnyElement {
        let open = self.open_thinking.borrow().contains(&key);
        let preview: SharedString = clean_thinking_preview(text).into();
        let thinking = self.open_thinking.clone();
        let state = self.state.clone();
        let view = self.view;
        let hover = theme.hover;
        let copy_btn = (open && !text.trim().is_empty())
            .then(|| {
                self.copy_button(
                    format!("thinking-{ix}"),
                    format!("omp-copy-thinking-{ix}"),
                    "Copy thinking",
                    false,
                    (entry, Some(block)),
                )
            })
            .flatten();
        let expanded_body = open.then(|| {
            let body: AnyElement = if let Some(sel) = &self.select {
                let seg = SegmentId::new(ix, *seg_ix);
                *seg_ix += 1;
                selectable_plain(seg, text.to_owned(), sel, theme)
            } else {
                text.to_owned().into_any_element()
            };
            div()
                .pl(Theme::SPACE_3)
                .pr(Theme::SPACE_3)
                .ml(px(8.0))
                .mt(px(4.0))
                .py(px(6.0))
                .rounded_r(Theme::RADIUS_SM)
                .bg(if theme.is_translucent() {
                    theme.raised.alpha(0.22)
                } else {
                    theme.raised.alpha(0.28)
                })
                .border_l_2()
                .border_color(theme.border.alpha(0.75))
                .text_size(Theme::TEXT_SM)
                .line_height(px(20.0))
                .text_color(theme.text_muted)
                .italic()
                .child(body)
        });
        div()
            .debug_selector(|| "omp-thinking".to_owned())
            .flex()
            .flex_col()
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .child(
                        div()
                            .id(SharedString::from(format!("omp-thinking-{ix}")))
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.0))
                            .h(px(24.0))
                            .px(px(6.0))
                            .cursor_pointer()
                            .rounded(px(6.0))
                            .hover(move |s| s.bg(hover))
                            .on_click(move |_, _, cx| {
                                {
                                    let mut open = thinking.borrow_mut();
                                    if !open.remove(&key) {
                                        open.insert(key);
                                    }
                                }
                                state.remeasure_items(ix..ix + 1);
                                cx.notify(view);
                            })
                            .child(
                                Icon::new(if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(IconSize::Xs)
                                .color(theme.text_subtle),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(Theme::TEXT_XS)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.text_subtle)
                                    .child("Thinking"),
                            )
                            .when(!open, |row| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(Theme::TEXT_XS)
                                        .italic()
                                        .text_color(theme.text_subtle.alpha(0.78))
                                        .child(preview),
                                )
                            }),
                    )
                    .children(copy_btn),
            )
            .children(expanded_body)
            .into_any_element()
    }
}

/// Strip inline Markdown syntax from the first non-empty line of a thinking block so collapsed
/// previews read as clean prose instead of raw `**headings**` or `` `code` ``.
fn clean_thinking_preview(text: &str) -> String {
    let Some(raw) = text.lines().find(|l| !l.trim().is_empty()) else {
        return "redacted".to_owned();
    };
    let mut s = raw.trim();
    loop {
        let trimmed = s
            .trim_start_matches('#')
            .trim_start_matches('>')
            .trim_start();
        let trimmed = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
            .unwrap_or(trimmed)
            .trim_start();
        if trimmed.len() == s.len() {
            break;
        }
        s = trimmed;
    }
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if (c == '*' && next == Some('*'))
            || (c == '_' && next == Some('_'))
            || (c == '~' && next == Some('~'))
        {
            i += 2;
            continue;
        }
        if c == '`' {
            i += 1;
            continue;
        }
        if c == '*' {
            let prev_alnum = i > 0 && chars[i - 1].is_alphanumeric();
            let next_alnum = next.is_some_and(char::is_alphanumeric);
            if prev_alnum != next_alnum {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "redacted".to_owned()
    } else {
        collapsed
    }
}

fn row_spacing(
    model: &SessionModel,
    prev: Option<RowKey>,
    curr: RowKey,
) -> (gpui::Pixels, gpui::Pixels) {
    let is_activity = |key: RowKey| match key {
        RowKey::EditGroup { .. } => true,
        RowKey::Block { entry, block: b } => matches!(
            block(model, entry, b),
            Some(Block::ToolCall(_) | Block::Thinking(_))
        ),
        _ => false,
    };
    let is_text = |key: RowKey| match key {
        RowKey::Block { entry, block: b } => matches!(block(model, entry, b), Some(Block::Text(_))),
        _ => false,
    };
    match (prev, curr) {
        (None, RowKey::User(_)) => (px(8.0), px(4.0)),
        (Some(_), RowKey::User(_)) => (px(18.0), px(4.0)),
        (Some(p), c) if is_activity(p) && is_activity(c) => (px(2.5), px(2.5)),
        (Some(p), c) if is_activity(p) && is_text(c) => (px(10.0), px(2.0)),
        (Some(RowKey::User(_)), c) if is_text(c) => (px(10.0), px(2.0)),
        (Some(RowKey::User(_)), c) if is_activity(c) => (px(8.0), px(2.0)),
        (_, c) if is_activity(c) => (px(4.0), px(2.0)),
        _ => (px(6.0), px(3.0)),
    }
}

#[allow(clippy::too_many_arguments)]
fn user_row(
    ix: usize,
    body: AnyElement,
    images: usize,
    from_agent: bool,
    is_copied: bool,
    edit_btn: Option<Button>,
    copy_btn: Option<Button>,
    theme: &Theme,
) -> AnyElement {
    let group_name: SharedString = format!("omp-user-group-{ix}").into();
    let has_actions = edit_btn.is_some() || copy_btn.is_some();
    let tint = if from_agent {
        if theme.is_translucent() {
            theme.raised.alpha(0.30)
        } else {
            theme.raised.alpha(0.55)
        }
    } else if theme.is_translucent() {
        theme.raised.alpha(0.48)
    } else {
        theme.raised.alpha(0.85)
    };
    let border = if from_agent {
        theme
            .border_subtle
            .alpha(if theme.is_translucent() { 0.55 } else { 1.0 })
    } else if theme.is_translucent() {
        theme.accent.alpha(0.28)
    } else {
        theme.border
    };
    let dot_color = if from_agent {
        theme.text_subtle
    } else {
        theme.accent
    };
    div()
        .group(group_name.clone())
        .debug_selector(|| "omp-user-message".to_owned())
        .flex()
        .flex_col()
        .gap(px(5.0))
        .w_full()
        .px(px(15.0))
        .py(px(11.0))
        .rounded(px(12.0))
        .bg(tint)
        .border_1()
        .border_color(border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(Theme::SPACE_1)
                .w_full()
                .h(px(20.0))
                .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .flex_1()
                        .pl(px(2.0))
                        .text_size(Theme::TEXT_XS)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_muted)
                        .child(if from_agent { "Agent" } else { "You" }),
                )
                .when(has_actions, |row| {
                    row.child(
                        hover_actions(group_name, is_copied)
                            .children(edit_btn)
                            .children(copy_btn),
                    )
                }),
        )
        .child(
            div()
                .text_size(px(13.5))
                .line_height(px(22.0))
                .text_color(theme.text)
                .child(body),
        )
        .when(images > 0, |col| {
            col.child(
                div()
                    .flex()
                    .gap(Theme::SPACE_1)
                    .children((0..images).map(|_| image_tile(theme))),
            )
        })
        .into_any_element()
}

/// A square tile standing for an image in the transcript. omp's frames carry image bytes, but the session model
/// keeps only that an image was there, so the tile shows no picture.
fn image_tile(theme: &Theme) -> AnyElement {
    div()
        .debug_selector(|| "omp-image".to_owned())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(48.0))
        .rounded(Theme::RADIUS_SM)
        .border_1()
        .border_color(theme.border)
        .bg(theme.glass(theme.raised, 0.50))
        .text_size(Theme::TEXT_XS)
        .text_color(theme.text_subtle)
        .child("image")
        .into_any_element()
}

fn level_tone(level: Level) -> Tone {
    match level {
        Level::Info => Tone::Neutral,
        Level::Warning => Tone::Warning,
        Level::Error => Tone::Danger,
    }
}

fn notice_row(
    ix: usize,
    level: Level,
    body: AnyElement,
    is_copied: bool,
    copy_btn: Option<Button>,
    theme: &Theme,
) -> AnyElement {
    let tone = level_tone(level);
    let colors = theme.tone(tone);
    let group_name: SharedString = format!("omp-notice-group-{ix}").into();
    div()
        .group(group_name.clone())
        .debug_selector(|| "omp-notice".to_owned())
        .flex()
        .items_start()
        .gap(Theme::SPACE_2)
        .w_full()
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(if tone == Tone::Neutral {
            theme.border_subtle.alpha(0.65)
        } else {
            colors.border
        })
        .bg(if tone == Tone::Neutral {
            if theme.is_translucent() {
                theme.raised.alpha(0.28)
            } else {
                theme.raised.alpha(0.4)
            }
        } else {
            colors.bg
        })
        .text_size(Theme::TEXT_SM)
        .line_height(px(18.0))
        .text_color(if tone == Tone::Neutral {
            theme.text_muted
        } else {
            colors.fg
        })
        .child(
            div().flex_none().pt(px(3.0)).child(
                Icon::new(match level {
                    Level::Info => IconName::Idle,
                    Level::Warning => IconName::Warning,
                    Level::Error => IconName::Error,
                })
                .size(IconSize::Xs)
                .tone(tone),
            ),
        )
        .child(div().flex_1().min_w_0().child(body))
        .children(copy_btn.map(|btn| hover_actions(group_name, is_copied).child(btn)))
        .into_any_element()
}

fn stop_row(a: &AssistantEntry, theme: &Theme) -> AnyElement {
    let aborted = a.stop_reason == Some(StopReason::Aborted) && a.error.is_none();
    let text = match (&a.error, aborted) {
        (Some(error), _) => error.clone(),
        (None, true) => "Stopped".to_owned(),
        (None, false) => "The model stopped on an error".to_owned(),
    };
    div()
        .debug_selector(|| "omp-stop".to_owned())
        .flex()
        .items_center()
        .gap(Theme::SPACE_2)
        .text_size(Theme::TEXT_SM)
        .italic()
        .text_color(theme.text_muted)
        .child(
            Badge::new(if aborted { "stopped" } else { "error" }).tone(if aborted {
                Tone::Neutral
            } else {
                Tone::Danger
            }),
        )
        .child(text)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Block {
        Block::Text(t.to_owned())
    }

    fn model(entries: Vec<Entry>) -> SessionModel {
        let mut model = SessionModel::new();
        model.entries = entries.into();
        model
    }

    fn reply(blocks: Vec<Block>) -> Entry {
        Entry::Assistant(AssistantEntry {
            message_id: "m".into(),
            blocks,
            streaming: true,
            ..AssistantEntry::default()
        })
    }

    #[test]
    fn only_a_few_new_rows_count_as_live() {
        assert!(is_live_append(3, 4));
        assert!(is_live_append(0, 1));
        assert!(!is_live_append(0, 40));
        assert!(!is_live_append(5, 5));
        assert!(!is_live_append(5, 3));
    }

    #[test]
    fn rows_skip_blank_text_and_add_a_stop_line_for_failures() {
        let user = Entry::User {
            text: "hi".into(),
            images: 0,
            from_agent: false,
        };
        let failed = Entry::Assistant(AssistantEntry {
            message_id: "m2".into(),
            blocks: vec![text("partial")],
            streaming: false,
            stop_reason: Some("error".into()),
            error: Some("overloaded".into()),
            model: None,
        });
        let m = model(vec![user, reply(vec![text(""), text("ok")]), failed]);
        let mut rows = Vec::new();
        build_rows(&m, &mut rows);
        assert_eq!(
            rows,
            [
                RowKey::User(0),
                RowKey::Block { entry: 1, block: 1 },
                RowKey::Block { entry: 2, block: 0 },
                RowKey::Stop(2)
            ]
        );
    }

    #[test]
    fn a_streaming_delta_changes_only_the_last_row() {
        let before = model(vec![reply(vec![text("one"), text("tw")])]);
        let after = model(vec![reply(vec![text("one"), text("two")])]);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        build_rows(&before, &mut a);
        build_rows(&after, &mut b);
        assert_eq!(first_change(&before, &a, &after, &b), 1);
        assert_eq!(first_change(&after, &b, &after, &b), 2);
        let empty = SessionModel::default();
        assert_eq!(first_change(&after, &b, &empty, &[]), 0);
    }

    #[test]
    fn a_tool_result_changes_its_card_row() {
        use xctx_omp::{ToolRun, ToolState};
        let run = |state| ToolRun {
            id: "t".into(),
            name: "bash".into(),
            args: serde_json::Value::Null,
            state,
            output: String::new(),
            details: serde_json::Value::Null,
        };
        let mut before = model(vec![reply(vec![text("a"), Block::ToolCall("t".into())])]);
        before.tools.insert("t".into(), run(ToolState::Running));
        let mut after = before.clone();
        after.tools.insert("t".into(), run(ToolState::Done));
        let mut rows = Vec::new();
        build_rows(&after, &mut rows);
        assert_eq!(first_change(&before, &rows, &after, &rows), 1);
    }

    #[test]
    fn the_list_is_spliced_from_the_first_change() {
        let mut t = Transcript::new();
        t.set_model(Arc::new(model(vec![reply(vec![text("one")])])));
        assert_eq!(t.state.item_count(), 1);
        t.set_model(Arc::new(model(vec![reply(vec![text("one"), text("two")])])));
        assert_eq!(t.state.item_count(), 2);
        t.set_model(Arc::new(SessionModel::default()));
        assert_eq!(t.state.item_count(), 0);
        assert!(t.is_empty());
    }

    #[test]
    fn thinking_preview_strips_markdown_markers() {
        assert_eq!(
            clean_thinking_preview("**Refining OMP View Transparency**\n\nMore details"),
            "Refining OMP View Transparency"
        );
        assert_eq!(
            clean_thinking_preview("### Inspecting `background_appearance` in *xctx_ui*"),
            "Inspecting background_appearance in xctx_ui"
        );
        assert_eq!(
            clean_thinking_preview("> - __Bold__ and ~~old~~"),
            "Bold and old"
        );
        assert_eq!(clean_thinking_preview("   \n  "), "redacted");
    }

    #[test]
    fn consecutive_edits_group_into_one_row_while_single_edit_stays_a_block() {
        use serde_json::json;
        use xctx_omp::{ToolRun, ToolState};

        let edit = |id: &str, path: &str, diff: &str| ToolRun {
            id: id.into(),
            name: "edit".into(),
            args: json!({"path": path}),
            state: ToolState::Done,
            output: String::new(),
            details: json!({"diff": diff}),
        };
        let bash = |id: &str| ToolRun {
            id: id.into(),
            name: "bash".into(),
            args: json!({"command": "cargo test"}),
            state: ToolState::Done,
            output: String::new(),
            details: serde_json::Value::Null,
        };

        // Single edit stays a standalone RowKey::Block.
        let mut single = model(vec![reply(vec![Block::ToolCall("e1".into())])]);
        single
            .tools
            .insert("e1".into(), edit("e1", "src/a.rs", "-a\n+b\n"));
        let mut rows = Vec::new();
        build_rows(&single, &mut rows);
        assert_eq!(rows, [RowKey::Block { entry: 0, block: 0 }]);

        // 2+ consecutive edits (even across consecutive assistant turns) coalesce into one EditGroup,
        // while a non-edit tool breaks the run.
        let mut grouped = model(vec![
            reply(vec![
                Block::Thinking("plan".into()),
                Block::ToolCall("e1".into()),
                Block::Text("  ".into()),
                Block::ToolCall("e2".into()),
            ]),
            reply(vec![
                Block::ToolCall("e3".into()),
                Block::ToolCall("b1".into()),
                Block::ToolCall("e4".into()),
            ]),
        ]);
        grouped
            .tools
            .insert("e1".into(), edit("e1", "src/view.rs", "-1|a\n+1|b\n"));
        grouped
            .tools
            .insert("e2".into(), edit("e2", "src/view.rs", "-2|c\n+2|d\n"));
        grouped
            .tools
            .insert("e3".into(), edit("e3", "src/split.rs", "-3|x\n+3|y\n"));
        grouped.tools.insert("b1".into(), bash("b1"));
        grouped
            .tools
            .insert("e4".into(), edit("e4", "src/render.rs", "+4|z\n"));

        rows.clear();
        build_rows(&grouped, &mut rows);
        assert_eq!(
            rows,
            [
                RowKey::Block { entry: 0, block: 0 },
                RowKey::EditGroup {
                    start_entry: 0,
                    start_block: 1,
                    end_entry: 1,
                    end_block: 0,
                },
                RowKey::Block { entry: 1, block: 1 },
                RowKey::Block { entry: 1, block: 2 },
            ]
        );

        // Mutating an edit inside the group invalidates the EditGroup row at index 1.
        let mut updated = grouped.clone();
        updated.tools.get_mut("e2").expect("e2").details = json!({"diff": "-2|c\n+2|updated\n"});
        let mut rows_after = Vec::new();
        build_rows(&updated, &mut rows_after);
        assert_eq!(first_change(&grouped, &rows, &updated, &rows_after), 1);

        // Search finds filenames and diff lines inside the EditGroup row.
        let mut transcript = Transcript::new();
        transcript.set_model(Arc::new(updated));
        assert_eq!(transcript.search_rows("split.rs"), vec![1]);
        assert_eq!(transcript.search_rows("updated"), vec![1]);
    }
}
