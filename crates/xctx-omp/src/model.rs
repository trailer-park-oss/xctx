//! The session as a pane shows it: a pure reducer from omp's frames to state.
//!
//! [`SessionModel::apply`] takes one [`Frame`] and returns the [`Effect`]s the host has to carry out (commands to
//! send, pages to open). It never reads a clock or a file, so every test replays a recorded
//! conversation and compares snapshots. What it does not know, it ignores.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::Value;

use crate::command::{Command, CommandKind, SubagentLevel};
use crate::frame::{Frame, PromptResult, Response, UiMethod, UiRequest};
pub use crate::shared::{Entries, EntriesIter, ToolRuns};
pub use crate::status::{BtwStatus, StopReason, SubagentStatus, TodoStatus};

/// How loud a [`Entry::Notice`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Something happened.
    Info,
    /// Something is off but the agent goes on.
    Warning,
    /// Something failed.
    Error,
}

/// A piece of an assistant message.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// What the model said.
    Text(String),
    /// What the model reasoned.
    Thinking(String),
    /// A tool call; the run is in [`SessionModel::tools`] under this id.
    ToolCall(String),
    /// An image the model produced.
    Image,
}

/// An assistant message, possibly still streaming.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AssistantEntry {
    /// omp's id for the message.
    pub message_id: String,
    /// Its content so far.
    pub blocks: Vec<Block>,
    /// Whether more is coming.
    pub streaming: bool,
    /// Why it stopped, once it has.
    pub stop_reason: Option<StopReason>,
    /// The provider's error text when it stopped on one.
    pub error: Option<String>,
    /// The model that wrote it.
    pub model: Option<String>,
}

/// One line of the transcript.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// What the user (or, with `from_agent`, another agent) said.
    User {
        /// The text.
        text: String,
        /// How many images came with it.
        images: usize,
        /// Whether an agent wrote it (a parent's steer, a handoff) rather than the user.
        from_agent: bool,
    },
    /// What the model said.
    Assistant(AssistantEntry),
    /// A line that is not part of the conversation: a failure, a retry, a compaction, a notification.
    Notice {
        /// How loud.
        level: Level,
        /// What happened.
        text: String,
    },
}

/// How far a tool call has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    /// The model asked for it; it has not started.
    Pending,
    /// It runs.
    Running,
    /// It finished.
    Done,
    /// It finished with an error (including a denied approval).
    Failed,
}

/// A tool call and its result.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolRun {
    /// The call id.
    pub id: String,
    /// The tool, such as `bash`, `read`, `edit`, `task`.
    pub name: String,
    /// Its arguments as the model gave them.
    pub args: Value,
    /// How far it got.
    pub state: ToolState,
    /// The text it returned so far (a partial result while it runs).
    pub output: String,
    /// Its structured `details` (diffs, line counts, ...).
    pub details: Value,
}

/// Where the agent is, as the rest of xctx cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Nothing is running.
    Idle,
    /// The agent is working.
    Running,
    /// Something waits for the user: an approval, a form, a question.
    NeedsYou,
}

/// What the host has to do after a frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Send this to omp.
    Send(Command),
    /// A login flow wants this page opened.
    OpenUrl(String),
}

/// The session the process runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionInfo {
    /// omp's session id.
    pub id: Option<String>,
    /// The session's file; omp writes it with the first persisted entry, so it may not exist yet.
    pub file: Option<String>,
    /// The session's name.
    pub name: Option<String>,
}

/// The model the session runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelInfo {
    /// The provider.
    pub provider: String,
    /// The model id.
    pub id: String,
    /// A display name when omp gives one.
    pub name: Option<String>,
}

impl ModelInfo {
    /// What to show: the display name, else the id.
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

/// How full the model's context window is.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ContextUsage {
    /// Tokens in context.
    pub tokens: u64,
    /// The window size.
    pub window: u64,
    /// Percent used, 0 to 100.
    pub percent: f64,
}

/// Totals from `get_session_stats`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Stats {
    /// Tokens used.
    pub tokens: u64,
    /// Cost so far, in dollars.
    pub cost: f64,
    /// Tool calls made.
    pub tool_calls: u64,
}

/// Messages waiting for the agent, as chip text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QueueState {
    /// Messages that interrupt the running turn.
    pub steering: Vec<String>,
    /// Messages that wait for the turn to end.
    pub follow_up: Vec<String>,
}

/// A todo item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Todo {
    /// What to do.
    pub content: String,
    /// Where it is.
    pub status: TodoStatus,
}

/// A phase of the todo list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoPhase {
    /// The phase's name.
    pub name: String,
    /// Its items.
    pub tasks: Vec<Todo>,
}

/// A slash command omp offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    /// The name without the slash.
    pub name: String,
    /// What it does.
    pub description: String,
    /// The argument hint, if it takes one.
    pub hint: Option<String>,
}

/// A side question and its answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtwRecord {
    /// The record's id.
    pub id: String,
    /// What was asked.
    pub question: String,
    /// The answer so far.
    pub answer: String,
    /// Where it is.
    pub status: BtwStatus,
}

/// A subagent the agent started.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Subagent {
    /// Its id (`ReadAB`, `ReadAB-2` for a retry).
    pub id: String,
    /// The agent type that runs it (`scout`).
    pub agent: String,
    /// The assignment it was given.
    pub task: String,
    /// The tool call that started it.
    pub parent_tool_call_id: String,
    /// Where it is.
    pub status: SubagentStatus,
    /// Its own session file.
    pub session_file: Option<String>,
    /// Tools it has run.
    pub tool_count: u64,
    /// Tokens it has used.
    pub tokens: u64,
    /// How long it has run, in milliseconds.
    pub duration_ms: u64,
    /// The tool it ran last.
    pub current_tool: String,
    /// The last lines of what it said.
    pub recent_output: Vec<String>,
}

/// Messages requested per `get_messages_page` call when hydrating a resumed session.
const HISTORY_PAGE_LIMIT: u32 = 100;

/// Safety cap on pages fetched while hydrating one session's transcript.
const MAX_HISTORY_PAGES: u32 = 200;

/// The state of one omp session as a pane shows it.
///
/// Cloning it is cheap: the transcript, the tool calls and the slash commands are shared with the clone, and an
/// entry or call is copied only when the reducer changes one a clone still holds.
#[derive(Debug, Clone, Default)]
pub struct SessionModel {
    /// The transcript.
    pub entries: Entries,
    /// Every tool call by id.
    pub tools: ToolRuns,
    /// The session the process runs.
    pub session: SessionInfo,
    /// The model.
    pub model: Option<ModelInfo>,
    /// The thinking level in effect.
    pub thinking: Option<String>,
    /// The thinking levels the model supports.
    pub thinking_levels: Vec<String>,
    /// Context window use.
    pub context: Option<ContextUsage>,
    /// Token and cost totals.
    pub stats: Stats,
    /// The queued messages.
    pub queue: QueueState,
    /// The todo list.
    pub todos: Vec<TodoPhase>,
    /// The goal, as omp reports it.
    pub goal: Option<Value>,
    /// The slash commands.
    pub commands: Arc<Vec<SlashCommand>>,
    /// Requests that wait for the user, oldest first.
    pub pending_ui: Vec<UiRequest>,
    /// Status segments omp's extensions set.
    pub status_segments: BTreeMap<String, String>,
    /// Text omp wants in the composer (`set_editor_text`), until the host takes it.
    pub composer_seed: Option<String>,
    /// Side questions.
    pub btw: Vec<BtwRecord>,
    /// Subagents by id.
    pub subagents: BTreeMap<String, Subagent>,
    /// Whether a compaction runs.
    pub compacting: bool,
    /// Whether fast mode is enabled.
    pub fast_mode: bool,
    /// Whether slow mode is supported by the active session.
    pub slow_mode_supported: bool,
    /// Whether slow mode is enabled.
    pub slow_mode: bool,
    /// Whether omp reports the session settled (nothing can wake it).
    pub settled: bool,
    /// The generation of the last failure the host should show above the composer, if any.
    pub banner: Option<String>,
    running: bool,
    message_index: HashMap<String, usize>,
    history_gen: u64,
    history_page: u32,
    history_insert_at: usize,
    history_loading: bool,
    history_last_cursor: Option<String>,
}

fn s<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The text parts of a message's `content` joined with newlines.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| s(p, "type") == Some("text"))
            .filter_map(|p| s(p, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn image_count(content: &Value) -> usize {
    content
        .as_array()
        .map(|a| a.iter().filter(|p| s(p, "type") == Some("image")).count())
        .unwrap_or(0)
}

impl SessionModel {
    /// An empty model, before omp has said anything.
    pub fn new() -> Self {
        SessionModel::default()
    }

    /// The commands to send once the handshake is done, so the pane has its first picture: the state, the slash
    /// commands, the session stats, and subagent progress updates.
    pub fn startup_commands() -> Vec<Command> {
        vec![
            Command::get_state().with_id("startup-state"),
            Command::get_available_commands().with_id("startup-commands"),
            Command::get_session_stats().with_id("startup-stats"),
            Command::set_subagent_subscription(SubagentLevel::Progress)
                .with_id("startup-subagents"),
        ]
    }

    /// Where the agent is.
    pub fn phase(&self) -> Phase {
        if self.pending_ui.iter().any(UiRequest::blocks) {
            Phase::NeedsYou
        } else if self.running {
            Phase::Running
        } else {
            Phase::Idle
        }
    }

    /// Whether a turn is running (a message sent now is queued, not started).
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// The request the user should answer first, if any.
    pub fn next_gate(&self) -> Option<&UiRequest> {
        self.pending_ui.iter().find(|r| r.blocks())
    }

    /// Record that request `id` was answered, so it is no longer pending. Does nothing when it is not pending.
    /// The host sends the answer itself.
    pub fn resolve_ui(&mut self, id: &str) {
        if let Some(at) = self.pending_ui.iter().position(|r| r.id == id) {
            self.pending_ui.remove(at);
        }
    }

    /// Apply one frame; return what the host has to do.
    pub fn apply(&mut self, frame: Frame) -> Vec<Effect> {
        let mut effects = Vec::new();
        match frame {
            Frame::Ready(_) => {}
            Frame::Response(response) => self.on_response(&response, &mut effects),
            Frame::PromptResult(result) => self.on_prompt_result(&result),
            Frame::SessionSettled => {
                self.settled = true;
                self.running = false;
                effects.push(Effect::Send(Command::get_state().with_id("settled-state")));
                effects.push(Effect::Send(
                    Command::get_session_stats().with_id("settled-stats"),
                ));
            }
            Frame::Ui(request) => self.on_ui(request, &mut effects),
            Frame::Event { kind, value } => self.on_event(&kind, &value, &mut effects),
            Frame::Unknown(_) => {}
        }
        effects
    }

    /// Fold a subagent frame's payload in: a lifecycle payload carries `id`/`status`, a progress payload carries
    /// the same fields plus a `progress` object with counters.
    fn merge_subagent(&mut self, payload: &Value) {
        let progress = payload.get("progress").unwrap_or(&Value::Null);
        let Some(id) = s(payload, "id").or_else(|| s(progress, "id")) else {
            return;
        };
        let sub = self
            .subagents
            .entry(id.to_owned())
            .or_insert_with(|| Subagent {
                id: id.to_owned(),
                status: SubagentStatus::Started,
                ..Subagent::default()
            });
        if let Some(v) = s(payload, "agent") {
            v.clone_into(&mut sub.agent);
        }
        if let Some(v) = s(payload, "task") {
            v.clone_into(&mut sub.task);
        }
        if let Some(v) = s(payload, "parentToolCallId") {
            v.clone_into(&mut sub.parent_tool_call_id);
        }
        if let Some(v) = s(payload, "sessionFile") {
            sub.session_file = Some(v.to_owned());
        }
        if let Some(v) = s(payload, "status").or_else(|| s(progress, "status")) {
            sub.status = SubagentStatus::parse(v);
        }
        if let Some(v) = progress.get("toolCount").and_then(Value::as_u64) {
            sub.tool_count = v;
        }
        if let Some(v) = progress.get("tokens").and_then(Value::as_u64) {
            sub.tokens = v;
        }
        if let Some(v) = progress.get("durationMs").and_then(Value::as_u64) {
            sub.duration_ms = v;
        }
        if let Some(tool) = progress
            .get("recentTools")
            .and_then(Value::as_array)
            .and_then(|a| a.last())
            .and_then(|t| s(t, "tool"))
        {
            tool.clone_into(&mut sub.current_tool);
        }
        if let Some(lines) = progress.get("recentOutput").and_then(Value::as_array) {
            sub.recent_output = lines
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
        }
    }

    fn notice(&mut self, level: Level, text: impl Into<String>) {
        self.entries.push(Entry::Notice {
            level,
            text: strip_ansi(&text.into()),
        });
    }

    fn on_response(&mut self, response: &Response, effects: &mut Vec<Effect>) {
        if !response.success {
            let text = response
                .error
                .clone()
                .unwrap_or_else(|| format!("{} failed", response.command));
            // A refused fork, a busy session and the like are worth a line; they never end the session.
            self.banner = Some(format!("{}: {text}", response.command));
            return;
        }
        let data = &response.data;
        let cancelled = data.get("cancelled").and_then(Value::as_bool) == Some(true);
        match response.kind() {
            CommandKind::GetState => self.apply_state(data, effects),
            CommandKind::GetAvailableCommands => self.apply_commands(data),
            CommandKind::GetSessionStats => {
                self.stats = Stats {
                    tokens: data
                        .pointer("/tokens/total")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cost: data.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
                    tool_calls: data.get("toolCalls").and_then(Value::as_u64).unwrap_or(0),
                };
            }
            CommandKind::GetBtwHistory => {
                self.btw = data
                    .get("records")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(btw_record).collect())
                    .unwrap_or_default();
            }
            CommandKind::GetSubagents => {
                if let Some(list) = data.get("subagents").and_then(Value::as_array) {
                    for item in list {
                        self.merge_subagent(item);
                    }
                }
            }
            CommandKind::NewSession if !cancelled => {
                self.reset_session_view();
                self.history_gen = self.history_gen.wrapping_add(1);
                self.history_loading = false;
                self.history_last_cursor = None;
                effects.push(Effect::Send(Command::get_state().with_id("session-state")));
                effects.push(Effect::Send(
                    Command::get_session_stats().with_id("session-stats"),
                ));
            }
            CommandKind::OpenSession | CommandKind::Fork if !cancelled => {
                self.reset_session_view();
                effects.push(Effect::Send(Command::get_state().with_id("session-state")));
                self.start_history_load(effects);
            }
            CommandKind::GetMessagesPage => {
                self.apply_messages_page(response.id.as_deref(), data, effects);
            }
            CommandKind::SetSessionName => {
                effects.push(Effect::Send(Command::get_state().with_id("rename-state")));
            }
            CommandKind::SetFastMode => {
                if let Some(enabled) = data.get("enabled").and_then(Value::as_bool) {
                    self.fast_mode = enabled;
                }
            }
            CommandKind::SetSlowMode => {
                if let Some(enabled) = data.get("enabled").and_then(Value::as_bool) {
                    self.slow_mode = enabled;
                }
            }
            CommandKind::ExportHtml => {
                if let Some(path) = s(data, "path") {
                    self.notice(Level::Info, format!("Exported session HTML to {path}"));
                } else {
                    self.notice(Level::Info, "Exported session to HTML");
                }
            }
            _ => {}
        }
    }

    fn reset_session_view(&mut self) {
        self.entries.clear();
        self.tools.clear();
        self.message_index.clear();
        self.queue = QueueState::default();
        self.pending_ui.clear();
        self.btw.clear();
        self.subagents.clear();
        self.todos.clear();
        self.goal = None;
        self.context = None;
        self.stats = Stats::default();
        self.banner = None;
        self.history_insert_at = 0;
    }

    fn history_page_id(&self) -> String {
        format!(
            "session-messages-{}-{}",
            self.history_gen, self.history_page
        )
    }

    fn start_history_load(&mut self, effects: &mut Vec<Effect>) {
        self.history_gen = self.history_gen.wrapping_add(1);
        self.history_page = 1;
        self.history_insert_at = 0;
        self.history_loading = true;
        self.history_last_cursor = None;
        effects.push(Effect::Send(
            Command::get_session_stats().with_id("session-stats"),
        ));
        effects.push(Effect::Send(
            Command::get_messages_page(None, HISTORY_PAGE_LIMIT).with_id(self.history_page_id()),
        ));
        effects.push(Effect::Send(
            Command::get_btw_history().with_id("session-btw"),
        ));
        effects.push(Effect::Send(
            Command::get_subagents().with_id("session-subagents"),
        ));
    }

    fn insert_history_entry(&mut self, entry: Entry) {
        let at = self.history_insert_at.min(self.entries.len());
        self.entries.insert(at, entry);
        for idx in self.message_index.values_mut() {
            if *idx >= at {
                *idx += 1;
            }
        }
        self.history_insert_at = at + 1;
    }

    fn apply_messages_page(&mut self, id: Option<&str>, data: &Value, effects: &mut Vec<Effect>) {
        if let Some(id) = id
            && id.starts_with("session-messages-")
        {
            let expected_prefix = format!("session-messages-{}-", self.history_gen);
            if !id.starts_with(&expected_prefix) {
                return;
            }
        }
        let messages = data
            .get("messages")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for msg in messages {
            self.apply_history_message(msg);
        }
        let next = s(data, "nextCursor").filter(|c| !c.is_empty());
        if let Some(cursor) = next
            && !messages.is_empty()
            && self.history_page < MAX_HISTORY_PAGES
            && self.history_last_cursor.as_deref() != Some(cursor)
        {
            self.history_last_cursor = Some(cursor.to_owned());
            self.history_page += 1;
            effects.push(Effect::Send(
                Command::get_messages_page(Some(cursor), HISTORY_PAGE_LIMIT)
                    .with_id(self.history_page_id()),
            ));
        } else {
            self.history_loading = false;
            self.history_last_cursor = None;
        }
    }

    fn apply_history_message(&mut self, message: &Value) {
        match decode_message(message) {
            Message::User(entry) => self.insert_history_entry(entry),
            Message::Assistant(message) => {
                let id = s(message, "id").unwrap_or_default().to_owned();
                let entry = self.assistant_entry(message, id, false);
                self.insert_history_entry(Entry::Assistant(entry));
            }
            Message::ToolResult(result) => self.apply_tool_result(&result),
            Message::Bash(text) | Message::Summary(text) | Message::Custom(text) => {
                self.insert_history_entry(Entry::Notice {
                    level: Level::Info,
                    text: strip_ansi(&text),
                });
            }
            Message::Hidden => {}
        }
    }

    fn apply_state(&mut self, data: &Value, effects: &mut Vec<Effect>) {
        if let Some(model) = data.get("model").filter(|m| m.is_object()) {
            self.model = Some(ModelInfo {
                provider: s(model, "provider").unwrap_or_default().to_owned(),
                id: s(model, "id").unwrap_or_default().to_owned(),
                name: s(model, "name").map(str::to_owned),
            });
        }
        if let Some(level) = s(data, "thinkingLevel") {
            self.thinking = Some(level.to_owned());
        }
        if data.get("thinkingLevels").is_some() {
            self.thinking_levels = strings(&data["thinkingLevels"]);
        }
        if let Some(streaming) = data.get("isStreaming").and_then(Value::as_bool) {
            self.running = streaming;
        }
        if let Some(compacting) = data.get("isCompacting").and_then(Value::as_bool) {
            self.compacting = compacting;
        }
        if let Some(settled) = data.get("isSettled").and_then(Value::as_bool) {
            self.settled = settled;
        }
        if let Some(fast) = data
            .get("fastModeActive")
            .or_else(|| data.get("fastModeEnabled"))
            .and_then(Value::as_bool)
        {
            self.fast_mode = fast;
        }
        if let Some(supported) = data.get("slowModeSupported").and_then(Value::as_bool) {
            self.slow_mode_supported = supported;
        }
        if let Some(slow) = data.get("slowModeEnabled").and_then(Value::as_bool) {
            self.slow_mode = slow;
        }
        if let Some(usage) = data.get("contextUsage").filter(|u| u.is_object()) {
            self.context = Some(ContextUsage {
                tokens: usage.get("tokens").and_then(Value::as_u64).unwrap_or(0),
                window: usage
                    .get("contextWindow")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                percent: usage.get("percent").and_then(Value::as_f64).unwrap_or(0.0),
            });
        }
        if let Some(phases) = data.get("todoPhases").and_then(Value::as_array) {
            self.todos = phases.iter().map(todo_phase).collect();
        }
        if let Some(q) = data.get("queuedMessages").filter(|q| q.is_object()) {
            self.queue = QueueState {
                steering: strings(&q["steering"]),
                follow_up: strings(&q["followUp"]),
            };
        }
        self.goal = data.get("goal").filter(|g| !g.is_null()).cloned();
        let session = SessionInfo {
            id: s(data, "sessionId").map(str::to_owned),
            file: s(data, "sessionFile").map(str::to_owned),
            name: s(data, "sessionName").map(str::to_owned),
        };
        self.session = session;
        // If omp started directly on a resumed session (e.g. via CLI flags rather than `open_session`)
        // and reports prior messages we have not hydrated yet, fetch its transcript now.
        if data
            .get("messageCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0
            && self.entries.is_empty()
            && !self.history_loading
            && !self.running
        {
            self.start_history_load(effects);
        }
    }

    fn apply_commands(&mut self, data: &Value) {
        self.commands = Arc::new(
            data.get("commands")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(slash_command).collect())
                .unwrap_or_default(),
        );
    }

    fn on_prompt_result(&mut self, result: &PromptResult) {
        if result.status != "error" {
            return;
        }
        let message = result
            .error
            .as_ref()
            .and_then(|e| s(e, "message"))
            .unwrap_or("The turn failed")
            .to_owned();
        self.notice(Level::Error, message);
    }

    fn on_ui(&mut self, request: UiRequest, effects: &mut Vec<Effect>) {
        match &request.method {
            UiMethod::Cancel { target_id } => {
                if let Some(at) = self.pending_ui.iter().position(|r| r.id == *target_id) {
                    self.pending_ui.remove(at);
                }
            }
            UiMethod::Notify { message, level } => {
                let level = match level.as_str() {
                    "error" => Level::Error,
                    "warning" => Level::Warning,
                    _ => Level::Info,
                };
                let message = message.clone();
                self.notice(level, message);
            }
            UiMethod::SetStatus { key, text } => match text {
                Some(text) => {
                    self.status_segments.insert(key.clone(), text.clone());
                }
                None => {
                    self.status_segments.remove(key);
                }
            },
            UiMethod::SetEditorText { text } => self.composer_seed = Some(text.clone()),
            UiMethod::OpenUrl { url, .. } => effects.push(Effect::OpenUrl(url.clone())),
            UiMethod::Ignored { .. } => {}
            _ => self.pending_ui.push(request),
        }
    }

    fn on_event(&mut self, kind: &str, v: &Value, effects: &mut Vec<Effect>) {
        match kind {
            "agent_start" => {
                self.running = true;
                self.settled = false;
            }
            "agent_end" => {
                let terminal = v.get("isTerminal").and_then(Value::as_bool).unwrap_or(true);
                let yielded = v.get("yielded").and_then(Value::as_bool).unwrap_or(true);
                if terminal && yielded {
                    self.running = false;
                    // Only entries that still stream are written, so the rest keep their shared copies.
                    for i in 0..self.entries.len() {
                        if matches!(self.entries.get(i), Some(Entry::Assistant(a)) if a.streaming)
                            && let Some(Entry::Assistant(a)) = self.entries.get_mut(i)
                        {
                            a.streaming = false;
                        }
                    }
                }
            }
            "message_start" => self.on_message_start(v),
            "message_update" => self.on_message_update(v),
            "message_end" => self.on_message_end(v),
            "tool_execution_start" => self.on_tool_start(v),
            "tool_execution_update" | "tool_stream_update" => self.on_tool_update(v),
            "tool_execution_end" => self.on_tool_end(v),
            "queue_update" => {
                self.queue = QueueState {
                    steering: strings(&v["steering"]),
                    follow_up: strings(&v["followUp"]),
                };
            }
            "model_changed" | "thinking_level_changed" => {
                effects.push(Effect::Send(Command::get_state().with_id("model-state")));
            }
            "manual_compaction_start" | "auto_compaction_start" => {
                self.compacting = true;
                self.notice(Level::Info, "Compacting the conversation");
            }
            "manual_compaction_end" | "auto_compaction_end" => {
                self.compacting = false;
                let aborted = v.get("aborted").and_then(Value::as_bool).unwrap_or(false);
                let text = match (aborted, s(v, "errorMessage")) {
                    (_, Some(error)) => format!("Compaction: {error}"),
                    (true, None) => "Compaction cancelled".to_owned(),
                    (false, None) => "Conversation compacted".to_owned(),
                };
                self.notice(Level::Info, text);
                effects.push(Effect::Send(
                    Command::get_state().with_id("compaction-state"),
                ));
            }
            "auto_retry_start" => {
                let text = s(v, "errorMessage")
                    .map_or_else(|| "Retrying".to_owned(), |e| format!("Retrying after: {e}"));
                self.notice(Level::Warning, text);
            }
            "retry_fallback_applied" => {
                let to = s(v, "to").unwrap_or("another model");
                self.notice(Level::Warning, format!("Switched to {to} after a failure"));
            }
            "goal_updated" => self.goal = v.get("goal").filter(|g| !g.is_null()).cloned(),
            "notice" | "command_output" => {
                if let Some(text) = s(v, "message").or_else(|| s(v, "text")) {
                    self.notice(Level::Info, text);
                }
            }
            "extension_error" => {
                let text = format!(
                    "Extension error: {}",
                    s(v, "error").unwrap_or("unknown error")
                );
                self.notice(Level::Warning, text);
            }
            "rpc_frame_error" => {
                self.banner = Some("omp sent a frame that did not fit the transport".into());
            }
            "available_commands_update" => self.apply_commands(v),
            "btw_record" => {
                if let Some(record) = v.get("record").and_then(btw_record) {
                    match self.btw.iter_mut().find(|r| r.id == record.id) {
                        Some(existing) => *existing = record,
                        None => self.btw.push(record),
                    }
                }
            }
            "btw_delta" => {
                if let (Some(id), Some(delta)) = (s(v, "recordId"), s(v, "delta"))
                    && let Some(record) = self.btw.iter_mut().find(|r| r.id == id)
                {
                    record.answer.push_str(delta);
                }
            }
            "subagent_lifecycle" | "subagent_progress" => {
                if let Some(payload) = v.get("payload") {
                    self.merge_subagent(payload);
                }
            }
            _ => {}
        }
    }

    fn assistant_at(&mut self, message_id: &str) -> Option<&mut AssistantEntry> {
        let at = *self.message_index.get(message_id)?;
        match self.entries.get_mut(at) {
            Some(Entry::Assistant(a)) => Some(a),
            _ => None,
        }
    }

    fn blocks_from(&mut self, content: &Value) -> Vec<Block> {
        let Some(parts) = content.as_array() else {
            return Vec::new();
        };
        let mut blocks = Vec::with_capacity(parts.len());
        for part in parts {
            match s(part, "type") {
                Some("text") => blocks.push(Block::Text(s(part, "text").unwrap_or("").to_owned())),
                Some("thinking") => {
                    blocks.push(Block::Thinking(
                        s(part, "thinking").unwrap_or("").to_owned(),
                    ));
                }
                Some("redacted_thinking") => blocks.push(Block::Thinking(String::new())),
                Some("toolCall") => {
                    let id = s(part, "id").unwrap_or_default().to_owned();
                    self.ensure_tool(&id, s(part, "name"), part.get("arguments"));
                    blocks.push(Block::ToolCall(id));
                }
                Some("image") => blocks.push(Block::Image),
                _ => {}
            }
        }
        blocks
    }

    /// Make sure call `id` is known, taking its name and arguments when given. A call that already has them is
    /// not written, so a snapshot keeps sharing it.
    fn ensure_tool(&mut self, id: &str, name: Option<&str>, args: Option<&Value>) {
        if !self.tools.contains_key(id) {
            self.tools.insert(
                id.to_owned(),
                ToolRun {
                    id: id.to_owned(),
                    name: String::new(),
                    args: Value::Null,
                    state: ToolState::Pending,
                    output: String::new(),
                    details: Value::Null,
                },
            );
        }
        let name = name.filter(|n| !n.is_empty());
        let args = args.filter(|a| !a.is_null() && a.as_object().is_none_or(|o| !o.is_empty()));
        let Some(current) = self.tools.get(id) else {
            return;
        };
        let new_name = name.filter(|n| current.name != *n);
        let new_args = args.filter(|a| current.args != **a);
        if new_name.is_none() && new_args.is_none() {
            return;
        }
        if let Some(run) = self.tools.get_mut(id) {
            if let Some(name) = new_name {
                run.name = name.to_owned();
            }
            if let Some(args) = new_args {
                run.args = args.clone();
            }
        }
    }

    fn on_message_start(&mut self, v: &Value) {
        let Some(message) = v.get("message") else {
            return;
        };
        match decode_message(message) {
            Message::User(entry) => self.entries.push(entry),
            Message::Assistant(message) => {
                let id = s(v, "messageId").unwrap_or_default().to_owned();
                let entry = self.assistant_entry(message, id.clone(), true);
                self.message_index.insert(id, self.entries.len());
                self.entries.push(Entry::Assistant(entry));
            }
            Message::Custom(text) => self.notice(Level::Info, text),
            // A result shows on its tool card from `tool_execution_end`; shell runs and summaries arrive live as
            // command output and compaction events.
            Message::ToolResult(_) | Message::Bash(_) | Message::Summary(_) | Message::Hidden => {}
        }
    }

    /// An assistant message read from `message` (its blocks registering their tool calls).
    fn assistant_entry(
        &mut self,
        message: &Value,
        message_id: String,
        streaming: bool,
    ) -> AssistantEntry {
        AssistantEntry {
            blocks: self.blocks_from(&message["content"]),
            message_id,
            streaming,
            stop_reason: s(message, "stopReason").map(StopReason::parse),
            error: s(message, "errorMessage").map(str::to_owned),
            model: s(message, "model").map(str::to_owned),
        }
    }

    /// Record a tool call's result, live or from history.
    fn apply_tool_result(&mut self, result: &ToolResult<'_>) {
        if result.id.is_empty() {
            return;
        }
        self.ensure_tool(result.id, result.name, None);
        if let Some(run) = self.tools.get_mut(result.id) {
            run.state = if result.failed {
                ToolState::Failed
            } else {
                ToolState::Done
            };
            if let Some((content, details)) = result.result {
                run.output = content_text(content);
                run.details = details.cloned().unwrap_or(Value::Null);
            }
        }
    }

    fn on_message_update(&mut self, v: &Value) {
        let Some(id) = s(v, "messageId").map(str::to_owned) else {
            return;
        };
        let Some(event) = v.get("assistantMessageEvent") else {
            return;
        };
        // Whole-message snapshots (the default stream) replace the blocks; deltas patch them.
        let snapshot = event
            .pointer("/partial/content")
            .or_else(|| event.pointer("/message/content"))
            .cloned();
        if let Some(content) = snapshot {
            let blocks = self.blocks_from(&content);
            if let Some(entry) = self.assistant_at(&id) {
                entry.blocks = blocks;
            }
            return;
        }
        let index = event
            .get("contentIndex")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let kind = s(event, "type").unwrap_or_default();
        match kind {
            "text_start" | "thinking_start" | "toolcall_start" | "image_end" => {
                let shell = event.get("block").cloned().unwrap_or(Value::Null);
                let block = match kind {
                    "text_start" => Block::Text(String::new()),
                    "thinking_start" => Block::Thinking(String::new()),
                    "image_end" => Block::Image,
                    _ => {
                        let call = s(&shell, "id").unwrap_or_default().to_owned();
                        self.ensure_tool(&call, s(&shell, "name"), shell.get("arguments"));
                        Block::ToolCall(call)
                    }
                };
                if let Some(entry) = self.assistant_at(&id) {
                    set_block(&mut entry.blocks, index, block);
                }
            }
            "text_delta" | "thinking_delta" => {
                let delta = s(event, "delta").unwrap_or_default().to_owned();
                let thinking = kind == "thinking_delta";
                if let Some(entry) = self.assistant_at(&id) {
                    append_delta(&mut entry.blocks, index, &delta, thinking);
                }
            }
            "text_end" | "thinking_end" => {
                let content = s(event, "content").unwrap_or_default().to_owned();
                let block = if kind == "text_end" {
                    Block::Text(content)
                } else {
                    Block::Thinking(content)
                };
                if let Some(entry) = self.assistant_at(&id) {
                    set_block(&mut entry.blocks, index, block);
                }
            }
            "toolcall_end" => {
                if let Some(call) = event.get("toolCall") {
                    let call_id = s(call, "id").unwrap_or_default().to_owned();
                    self.ensure_tool(&call_id, s(call, "name"), call.get("arguments"));
                    if let Some(entry) = self.assistant_at(&id) {
                        set_block(&mut entry.blocks, index, Block::ToolCall(call_id));
                    }
                }
            }
            "start" => {
                if let Some(content) = event.pointer("/message/content").cloned() {
                    let blocks = self.blocks_from(&content);
                    if let Some(entry) = self.assistant_at(&id) {
                        entry.blocks = blocks;
                    }
                }
            }
            _ => {}
        }
    }

    fn on_message_end(&mut self, v: &Value) {
        let Some(Message::Assistant(message)) = v.get("message").map(decode_message) else {
            return;
        };
        let id = s(v, "messageId").unwrap_or_default().to_owned();
        let ended = self.assistant_entry(message, id.clone(), false);
        if !self.message_index.contains_key(&id) {
            self.message_index.insert(id.clone(), self.entries.len());
            self.entries.push(Entry::Assistant(AssistantEntry {
                message_id: id.clone(),
                ..AssistantEntry::default()
            }));
        }
        if let Some(entry) = self.assistant_at(&id) {
            entry.blocks = ended.blocks;
            entry.streaming = false;
            entry.stop_reason = ended.stop_reason;
            entry.error = ended.error;
            if entry.model.is_none() {
                entry.model = ended.model;
            }
        }
    }

    fn on_tool_start(&mut self, v: &Value) {
        let id = s(v, "toolCallId").unwrap_or_default().to_owned();
        self.ensure_tool(&id, s(v, "toolName"), v.get("args"));
        if let Some(run) = self.tools.get_mut(&id) {
            run.state = ToolState::Running;
        }
    }

    fn on_tool_update(&mut self, v: &Value) {
        let id = s(v, "toolCallId").unwrap_or_default().to_owned();
        let Some(result) = v.get("partialResult").or_else(|| v.get("result")) else {
            return;
        };
        let text = content_text(&result["content"]);
        if text.is_empty() || self.tools.get(&id).is_none_or(|run| run.output == text) {
            return;
        }
        if let Some(run) = self.tools.get_mut(&id) {
            run.output = text;
        }
    }

    fn on_tool_end(&mut self, v: &Value) {
        self.apply_tool_result(&ToolResult::from_event(v));
    }
}

/// One message as omp sends it, decoded the same way from a live `message_start` and from a history page.
enum Message<'a> {
    /// What the user (or an agent) said.
    User(Entry),
    /// What the model said; its content is read into blocks by [`SessionModel::assistant_entry`].
    Assistant(&'a Value),
    /// A tool's result.
    ToolResult(ToolResult<'a>),
    /// A shell command run with `!`, and its output.
    Bash(String),
    /// A compaction or branch summary.
    Summary(String),
    /// Another role's text, such as an extension's custom message.
    Custom(String),
    /// Nothing to show.
    Hidden,
}

fn decode_message(message: &Value) -> Message<'_> {
    match s(message, "role") {
        Some("user") => {
            let content = &message["content"];
            Message::User(Entry::User {
                text: content_text(content),
                images: image_count(content),
                from_agent: s(message, "attribution") == Some("agent"),
            })
        }
        Some("assistant") => Message::Assistant(message),
        Some("toolResult") => Message::ToolResult(ToolResult::from_message(message)),
        Some("bashExecution") => {
            let cmd = s(message, "command").unwrap_or_default();
            let out = s(message, "output").unwrap_or_default();
            match (cmd.is_empty(), out.is_empty()) {
                (false, false) => Message::Bash(format!("$ {cmd}\n{out}")),
                (false, true) => Message::Bash(format!("$ {cmd}")),
                (true, false) => Message::Bash(out.to_owned()),
                (true, true) => Message::Hidden,
            }
        }
        Some("compactionSummary" | "branchSummary") => s(message, "summary")
            .filter(|t| !t.trim().is_empty())
            .map_or(Message::Hidden, |t| Message::Summary(t.to_owned())),
        Some(_) if message.get("display").and_then(Value::as_bool) != Some(false) => {
            let text = content_text(&message["content"]);
            if text.is_empty() {
                Message::Hidden
            } else {
                Message::Custom(text)
            }
        }
        Some(_) | None => Message::Hidden,
    }
}

/// A tool call's result, from a `toolResult` message or a `tool_execution_end` event.
struct ToolResult<'a> {
    id: &'a str,
    name: Option<&'a str>,
    failed: bool,
    /// The result's `content` and `details`, when it carried a result.
    result: Option<(&'a Value, Option<&'a Value>)>,
}

impl<'a> ToolResult<'a> {
    fn from_message(message: &'a Value) -> Self {
        ToolResult {
            id: s(message, "toolCallId").unwrap_or_default(),
            name: s(message, "toolName"),
            failed: message
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            result: Some((&message["content"], message.get("details"))),
        }
    }

    fn from_event(event: &'a Value) -> Self {
        ToolResult {
            id: s(event, "toolCallId").unwrap_or_default(),
            name: s(event, "toolName"),
            failed: event
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            result: event
                .get("result")
                .map(|r| (&r["content"], r.get("details"))),
        }
    }
}

fn set_block(blocks: &mut Vec<Block>, index: usize, block: Block) {
    if index < blocks.len() {
        blocks[index] = block;
    } else {
        blocks.push(block);
    }
}

fn append_delta(blocks: &mut Vec<Block>, index: usize, delta: &str, thinking: bool) {
    match blocks.get_mut(index) {
        Some(Block::Text(text)) if !thinking => text.push_str(delta),
        Some(Block::Thinking(text)) if thinking => text.push_str(delta),
        _ => {
            let text = delta.to_owned();
            set_block(
                blocks,
                index,
                if thinking {
                    Block::Thinking(text)
                } else {
                    Block::Text(text)
                },
            );
        }
    }
}

fn todo_phase(v: &Value) -> TodoPhase {
    TodoPhase {
        name: s(v, "name").unwrap_or_default().to_owned(),
        tasks: v
            .get("tasks")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|t| Todo {
                        content: s(t, "content").unwrap_or_default().to_owned(),
                        status: TodoStatus::parse(s(t, "status").unwrap_or("pending")),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn slash_command(v: &Value) -> Option<SlashCommand> {
    Some(SlashCommand {
        name: s(v, "name")?.to_owned(),
        description: s(v, "description").unwrap_or_default().to_owned(),
        hint: v
            .pointer("/input/hint")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn btw_record(v: &Value) -> Option<BtwRecord> {
    Some(BtwRecord {
        id: s(v, "id")?.to_owned(),
        question: s(v, "question").unwrap_or_default().to_owned(),
        answer: s(v, "answer").unwrap_or_default().to_owned(),
        status: BtwStatus::parse(s(v, "status").unwrap_or_default()),
    })
}

/// `text` without terminal colour and cursor codes: slash-command output arrives dressed for a terminal.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for n in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&n) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(n) = chars.next() {
                    if n == '\u{7}' || (n == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod ansi_tests {
    use serde_json::json;

    use super::{Block, Effect, Entry, Frame, SessionModel, ToolState, strip_ansi};

    #[test]
    fn colour_and_link_codes_go_and_text_stays() {
        assert_eq!(
            strip_ansi("\u{1b}[1m\u{1b}[38;2;0;180;255m░░\u{1b}[22m\u{1b}[39m 1%"),
            "░░ 1%"
        );
        assert_eq!(
            strip_ansi("\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{7}"),
            "link"
        );
        assert_eq!(strip_ansi("plain"), "plain");
    }

    #[test]
    fn open_session_hydrates_paginated_history_and_cross_page_tool_results() {
        let mut model = SessionModel::new();
        let effects = model.apply(Frame::parse(json!({
            "id": "o1",
            "type": "response",
            "command": "open_session",
            "success": true,
            "data": {"cancelled": false, "resumed": true, "sessionId": "s1"}
        })));
        let cmds: Vec<&str> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Send(c) => Some(c.kind()),
                _ => None,
            })
            .collect();
        assert!(cmds.contains(&"get_state"), "{cmds:?}");
        assert!(cmds.contains(&"get_session_stats"), "{cmds:?}");
        assert!(cmds.contains(&"get_messages_page"), "{cmds:?}");
        assert!(cmds.contains(&"get_btw_history"), "{cmds:?}");
        assert!(cmds.contains(&"get_subagents"), "{cmds:?}");

        let page1_id = effects
            .iter()
            .find_map(|e| match e {
                Effect::Send(c) if c.kind() == "get_messages_page" => c.id().map(str::to_owned),
                _ => None,
            })
            .expect("page 1 command");

        // Page 1 has a user prompt and an assistant message calling tool `t1` (whose result is on page 2).
        let next_effects = model.apply(Frame::parse(json!({
            "id": page1_id,
            "type": "response",
            "command": "get_messages_page",
            "success": true,
            "data": {
                "totalMessages": 4,
                "nextCursor": "cur-2",
                "messages": [
                    {
                        "role": "user",
                        "content": [{"type": "text", "text": "Fix checkout retries"}],
                        "attribution": "user"
                    },
                    {
                        "role": "assistant",
                        "model": "claude-sonnet",
                        "stopReason": "toolUse",
                        "content": [
                            {"type": "thinking", "thinking": "Checking files"},
                            {"type": "toolCall", "id": "t1", "name": "read", "arguments": {"path": "src/pay.rs"}}
                        ]
                    }
                ]
            }
        })));
        let page2_cmd = next_effects
            .iter()
            .find_map(|e| match e {
                Effect::Send(c) if c.kind() == "get_messages_page" => Some(c),
                _ => None,
            })
            .expect("requests page 2 with cursor");
        assert_eq!(page2_cmd.as_value()["cursor"], "cur-2");
        assert_eq!(model.tools["t1"].state, ToolState::Pending);

        // Page 2 completes the tool result and adds the final assistant reply.
        let done_effects = model.apply(Frame::parse(json!({
            "id": page2_cmd.id().unwrap(),
            "type": "response",
            "command": "get_messages_page",
            "success": true,
            "data": {
                "totalMessages": 4,
                "messages": [
                    {
                        "role": "toolResult",
                        "toolCallId": "t1",
                        "toolName": "read",
                        "isError": false,
                        "content": [{"type": "text", "text": "fn retry() {}"}]
                    },
                    {
                        "role": "assistant",
                        "model": "claude-sonnet",
                        "stopReason": "stop",
                        "content": [{"type": "text", "text": "Retries now reuse one idempotency key."}]
                    }
                ]
            }
        })));
        assert!(
            !done_effects
                .iter()
                .any(|e| matches!(e, Effect::Send(c) if c.kind() == "get_messages_page")),
            "pagination stops when nextCursor is absent"
        );
        assert_eq!(model.entries.len(), 3);
        assert!(matches!(
            &model.entries[0],
            Entry::User { text, from_agent: false, .. } if text == "Fix checkout retries"
        ));
        assert_eq!(model.tools["t1"].state, ToolState::Done);
        assert_eq!(model.tools["t1"].output, "fn retry() {}");
        assert!(matches!(
            &model.entries[2],
            Entry::Assistant(a) if !a.streaming && a.blocks == vec![Block::Text("Retries now reuse one idempotency key.".into())]
        ));
    }

    #[test]
    fn stale_history_pages_are_ignored_and_live_messages_stay_after_history() {
        let mut model = SessionModel::new();
        let effects = model.apply(Frame::parse(json!({
            "id": "o1",
            "type": "response",
            "command": "open_session",
            "success": true,
            "data": {"cancelled": false, "resumed": true}
        })));
        let page1_id = effects
            .iter()
            .find_map(|e| match e {
                Effect::Send(c) if c.kind() == "get_messages_page" => c.id().map(str::to_owned),
                _ => None,
            })
            .unwrap();

        // A live user prompt arrives before page 1 returns.
        model.apply(Frame::parse(json!({
            "type": "message_start",
            "message": {"role": "user", "content": "live follow-up"}
        })));
        // Page 1 from the current generation inserts before the live message.
        model.apply(Frame::parse(json!({
            "id": page1_id,
            "type": "response",
            "command": "get_messages_page",
            "success": true,
            "data": {
                "totalMessages": 1,
                "messages": [{"role": "user", "content": "earlier prompt"}]
            }
        })));
        assert_eq!(model.entries.len(), 2);
        assert!(matches!(&model.entries[0], Entry::User { text, .. } if text == "earlier prompt"));
        assert!(matches!(&model.entries[1], Entry::User { text, .. } if text == "live follow-up"));

        // A stale page from an older generation is ignored after new_session.
        model.apply(Frame::parse(json!({
            "id": "n1",
            "type": "response",
            "command": "new_session",
            "success": true,
            "data": {"cancelled": false}
        })));
        model.apply(Frame::parse(json!({
            "id": page1_id,
            "type": "response",
            "command": "get_messages_page",
            "success": true,
            "data": {
                "totalMessages": 1,
                "messages": [{"role": "user", "content": "stale"}]
            }
        })));
        assert!(model.entries.is_empty());
    }

    #[test]
    fn live_frames_and_a_history_page_decode_messages_the_same_way() {
        let user = json!({
            "role": "user",
            "content": [{"type": "text", "text": "hi"}, {"type": "image"}],
            "attribution": "agent"
        });
        let assistant = json!({
            "role": "assistant",
            "id": "m1",
            "model": "m",
            "stopReason": "toolUse",
            "content": [
                {"type": "text", "text": "ok"},
                {"type": "toolCall", "id": "t1", "name": "read", "arguments": {"path": "a"}}
            ]
        });
        let output = json!([{"type": "text", "text": "nope"}]);
        let result = json!({
            "role": "toolResult", "toolCallId": "t1", "toolName": "read", "isError": true,
            "content": output, "details": {"x": 1}
        });
        let custom = json!({"role": "custom", "content": "from an extension"});

        let mut live = SessionModel::new();
        for frame in [
            json!({"type": "message_start", "message": user}),
            json!({"type": "message_start", "messageId": "m1", "message": assistant}),
            json!({"type": "message_end", "messageId": "m1", "message": assistant}),
            json!({
                "type": "tool_execution_end", "toolCallId": "t1", "toolName": "read", "isError": true,
                "result": {"content": output, "details": {"x": 1}}
            }),
            json!({"type": "message_start", "message": custom}),
        ] {
            live.apply(Frame::parse(frame));
        }

        let mut history = SessionModel::new();
        history.apply(Frame::parse(json!({
            "type": "response",
            "command": "get_messages_page",
            "success": true,
            "data": {"messages": [user, assistant, result, custom]}
        })));

        assert_eq!(live.entries.len(), 3);
        assert_eq!(live.entries, history.entries);
        assert_eq!(live.tools, history.tools);
        assert_eq!(history.tools["t1"].state, ToolState::Failed);
        assert!(matches!(
            &history.entries[1],
            Entry::Assistant(a) if a.stop_reason == Some(super::StopReason::ToolUse)
        ));
    }

    #[test]
    fn get_state_with_unloaded_messages_triggers_history_load() {
        let mut model = SessionModel::new();
        let effects = model.apply(Frame::parse(json!({
            "id": "startup-state",
            "type": "response",
            "command": "get_state",
            "success": true,
            "data": {
                "sessionId": "s1",
                "isStreaming": false,
                "messageCount": 6
            }
        })));
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::Send(c) if c.kind() == "get_messages_page"))
        );
    }
}
