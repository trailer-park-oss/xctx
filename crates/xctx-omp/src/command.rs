//! What xctx sends to omp: commands (`RpcCommand`) and answers to its UI requests (`extension_ui_response`).

use serde_json::{Map, Value, json};

use crate::status::wire_enum;

wire_enum! {
    /// The commands xctx sends and omp answers, by their `type`. A [`crate::Response`] names the command it
    /// answers the same way ([`crate::Response::kind`]); [`Command::raw`] still sends one this list lacks.
    pub enum CommandKind {
        /// Switch the transport's protocol version.
        NegotiateProtocol = "negotiate_protocol",
        /// Choose which events omp forwards.
        SetEventFilter = "set_event_filter",
        /// A user message.
        Prompt = "prompt",
        /// A message that interrupts the running turn.
        Steer = "steer",
        /// A message for after the running turn.
        FollowUp = "follow_up",
        /// Stop the running turn.
        Abort = "abort",
        /// Drop a queued message.
        RemoveQueuedMessage = "remove_queued_message",
        /// Move a follow-up to the steering queue.
        PromoteQueuedMessage = "promote_queued_message",
        /// The whole session state.
        GetState = "get_state",
        /// Token, cost and message counts.
        GetSessionStats = "get_session_stats",
        /// The slash commands.
        GetAvailableCommands = "get_available_commands",
        /// The model picker's rows.
        GetModelPicker = "get_model_picker",
        /// Switch the model.
        SetModel = "set_model",
        /// Set the thinking level.
        SetThinkingLevel = "set_thinking_level",
        /// One page of the transcript.
        GetMessagesPage = "get_messages_page",
        /// Choose which subagent frames omp forwards.
        SetSubagentSubscription = "set_subagent_subscription",
        /// The subagent registry.
        GetSubagents = "get_subagents",
        /// Stop a subagent.
        CancelSubagent = "cancel_subagent",
        /// Message a subagent.
        SteerSubagent = "steer_subagent",
        /// Start a fresh session.
        NewSession = "new_session",
        /// Open a saved session.
        OpenSession = "open_session",
        /// Rename the session.
        SetSessionName = "set_session_name",
        /// Toggle fast mode.
        SetFastMode = "set_fast_mode",
        /// Toggle slow mode.
        SetSlowMode = "set_slow_mode",
        /// Export the session as HTML.
        ExportHtml = "export_html",
        /// Fork the session.
        Fork = "fork",
        /// Compact the conversation.
        Compact = "compact",
        /// A side question.
        Btw = "btw",
        /// The side-question history.
        GetBtwHistory = "get_btw_history",
        /// A shell command run the way `!` does.
        Bash = "bash",
        /// An answer to a UI request.
        ExtensionUiResponse = "extension_ui_response",
    }
}

/// An image attached to a prompt, as omp's `ImageContent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// The media type, such as `image/png`.
    pub mime_type: String,
    /// The image bytes, base64 encoded.
    pub data: String,
}

impl Image {
    fn to_value(&self) -> Value {
        json!({"type": "image", "mimeType": self.mime_type, "data": self.data})
    }
}

/// How a prompt sent while the agent is running is queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Streaming {
    /// Interrupt: delivered at the next step boundary.
    Steer,
    /// Wait: delivered once the agent would otherwise stop.
    FollowUp,
}

/// Which pending-message queue a command addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Queue {
    /// Messages that interrupt the running turn.
    Steering,
    /// Messages that wait for the turn to end.
    FollowUp,
}

/// How much of its subagents' work omp forwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentLevel {
    /// Nothing.
    Off,
    /// Lifecycle and progress frames.
    Progress,
    /// Also every event of every subagent.
    Events,
}

/// One frame for omp's standard input: a command with an optional `id` the response echoes, or a UI answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    value: Value,
}

impl Command {
    /// Command `kind` with `fields` (a JSON object) merged in.
    pub fn new(kind: CommandKind, fields: Value) -> Command {
        Command::raw(kind.as_str(), fields)
    }

    /// A command of type `kind` with `fields` (a JSON object) merged in, for one [`CommandKind`] does not list.
    pub fn raw(kind: &str, fields: Value) -> Command {
        let mut map = match fields {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        map.insert("type".into(), Value::String(kind.to_owned()));
        Command {
            value: Value::Object(map),
        }
    }

    /// The same command asking omp to echo `id` in its response.
    #[must_use]
    pub fn with_id(mut self, id: impl Into<String>) -> Command {
        if let Value::Object(map) = &mut self.value {
            map.insert("id".into(), Value::String(id.into()));
        }
        self
    }

    /// The command's `id`, if it has one.
    pub fn id(&self) -> Option<&str> {
        self.value.get("id").and_then(Value::as_str)
    }

    /// The command's `type`.
    pub fn kind(&self) -> &str {
        self.value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// The JSON object that goes on the wire.
    pub fn as_value(&self) -> &Value {
        &self.value
    }

    /// Switch the transport to protocol v2 (lossless chunked frames).
    pub fn negotiate_protocol() -> Command {
        Command::new(
            CommandKind::NegotiateProtocol,
            json!({"protocolVersion": 2}),
        )
    }

    /// Forward every event, and send message updates as deltas instead of whole-message snapshots.
    pub fn set_event_filter_delta() -> Command {
        Command::new(
            CommandKind::SetEventFilter,
            json!({"events": null, "messageUpdates": "delta"}),
        )
    }

    /// Send a user message; `streaming` says how to queue it when the agent is already running.
    pub fn prompt(message: &str, images: &[Image], streaming: Option<Streaming>) -> Command {
        let mut fields = json!({"message": message});
        if !images.is_empty() {
            fields["images"] = Value::Array(images.iter().map(Image::to_value).collect());
        }
        match streaming {
            Some(Streaming::Steer) => fields["streamingBehavior"] = json!("steer"),
            Some(Streaming::FollowUp) => fields["streamingBehavior"] = json!("followUp"),
            None => {}
        }
        Command::new(CommandKind::Prompt, fields)
    }

    /// Interrupt the running turn with a message.
    pub fn steer(message: &str) -> Command {
        Command::new(CommandKind::Steer, json!({"message": message}))
    }

    /// Queue a message for after the running turn.
    pub fn follow_up(message: &str) -> Command {
        Command::new(CommandKind::FollowUp, json!({"message": message}))
    }

    /// Stop the running turn.
    pub fn abort() -> Command {
        Command::new(CommandKind::Abort, json!({}))
    }

    /// Remove one queued message (the queue chip's text).
    pub fn remove_queued_message(message: &str, queue: Queue) -> Command {
        let queue = match queue {
            Queue::Steering => "steering",
            Queue::FollowUp => "followUp",
        };
        Command::new(
            CommandKind::RemoveQueuedMessage,
            json!({"message": message, "queue": queue}),
        )
    }

    /// Move a queued follow-up to the steering queue.
    pub fn promote_queued_message(message: &str) -> Command {
        Command::new(
            CommandKind::PromoteQueuedMessage,
            json!({"message": message}),
        )
    }

    /// The whole session state.
    pub fn get_state() -> Command {
        Command::new(CommandKind::GetState, json!({}))
    }

    /// Token, cost and message counts.
    pub fn get_session_stats() -> Command {
        Command::new(CommandKind::GetSessionStats, json!({}))
    }

    /// The slash commands omp offers.
    pub fn get_available_commands() -> Command {
        Command::new(CommandKind::GetAvailableCommands, json!({}))
    }

    /// omp's model picker rows for `query` (blank browses).
    pub fn get_model_picker(query: &str, limit: u32) -> Command {
        Command::new(
            CommandKind::GetModelPicker,
            json!({"query": query, "limit": limit}),
        )
    }

    /// Switch the session's model.
    pub fn set_model(provider: &str, model_id: &str) -> Command {
        Command::new(
            CommandKind::SetModel,
            json!({"provider": provider, "modelId": model_id}),
        )
    }

    /// Set the thinking level (`off`, `low`, `medium`, `high`, ...).
    pub fn set_thinking_level(level: &str) -> Command {
        Command::new(CommandKind::SetThinkingLevel, json!({"level": level}))
    }

    /// One page of the transcript so far.
    pub fn get_messages_page(cursor: Option<&str>, limit: u32) -> Command {
        let mut fields = json!({"limit": limit});
        if let Some(cursor) = cursor {
            fields["cursor"] = json!(cursor);
        }
        Command::new(CommandKind::GetMessagesPage, fields)
    }

    /// Choose which subagent frames omp forwards.
    pub fn set_subagent_subscription(level: SubagentLevel) -> Command {
        let level = match level {
            SubagentLevel::Off => "off",
            SubagentLevel::Progress => "progress",
            SubagentLevel::Events => "events",
        };
        Command::new(
            CommandKind::SetSubagentSubscription,
            json!({"level": level}),
        )
    }

    /// The registry of running and finished subagents.
    pub fn get_subagents() -> Command {
        Command::new(CommandKind::GetSubagents, json!({}))
    }

    /// Stop one running subagent.
    pub fn cancel_subagent(subagent_id: &str) -> Command {
        Command::new(
            CommandKind::CancelSubagent,
            json!({"subagentId": subagent_id}),
        )
    }

    /// Message a running subagent as its user.
    pub fn steer_subagent(subagent_id: &str, message: &str) -> Command {
        Command::new(
            CommandKind::SteerSubagent,
            json!({"subagentId": subagent_id, "message": message}),
        )
    }

    /// Start a fresh session in the current process.
    pub fn new_session() -> Command {
        Command::new(CommandKind::NewSession, json!({}))
    }

    /// Rename the active session.
    pub fn set_session_name(name: &str) -> Command {
        Command::new(CommandKind::SetSessionName, json!({"name": name}))
    }

    /// Toggle fast mode (when the active provider/model supports it).
    pub fn set_fast_mode(enabled: bool) -> Command {
        Command::new(CommandKind::SetFastMode, json!({"enabled": enabled}))
    }

    /// Toggle slow mode (when supported).
    pub fn set_slow_mode(enabled: bool) -> Command {
        Command::new(CommandKind::SetSlowMode, json!({"enabled": enabled}))
    }

    /// Export the persisted session transcript to an HTML file.
    pub fn export_html() -> Command {
        Command::new(CommandKind::ExportHtml, json!({}))
    }

    /// Fork the session (at `entry_id`, or whole when `None`).
    pub fn fork(entry_id: Option<&str>) -> Command {
        match entry_id {
            Some(id) => Command::new(CommandKind::Fork, json!({"entryId": id})),
            None => Command::new(CommandKind::Fork, json!({})),
        }
    }

    /// Compact the conversation.
    pub fn compact(custom_instructions: Option<&str>) -> Command {
        match custom_instructions {
            Some(text) => Command::new(CommandKind::Compact, json!({"customInstructions": text})),
            None => Command::new(CommandKind::Compact, json!({})),
        }
    }

    /// Ask a side question that is not added to the conversation.
    pub fn btw(question: &str) -> Command {
        Command::new(CommandKind::Btw, json!({"question": question}))
    }

    /// The session's side-question (`btw`) history.
    pub fn get_btw_history() -> Command {
        Command::new(CommandKind::GetBtwHistory, json!({}))
    }

    /// Run a shell command the way omp's `!` prefix does; `exclude_from_context` is omp's `!!`.
    pub fn bash(command: &str, exclude_from_context: bool) -> Command {
        let mut fields = json!({"command": command});
        if exclude_from_context {
            fields["excludeFromContext"] = json!(true);
        }
        Command::new(CommandKind::Bash, fields)
    }

    /// Answer a `select` or `input` or `editor` request with the chosen or typed text.
    pub fn ui_value(request_id: &str, value: &str) -> Command {
        ui_response(request_id, json!({"value": value}))
    }

    /// Answer a `confirm` request.
    pub fn ui_confirmed(request_id: &str, confirmed: bool) -> Command {
        ui_response(request_id, json!({"confirmed": confirmed}))
    }

    /// Dismiss a request without answering it (a `select` is then undecided, a `confirm` is no).
    pub fn ui_cancelled(request_id: &str) -> Command {
        ui_response(request_id, json!({"cancelled": true}))
    }

    /// Answer a `form` request with the submitted values by control name.
    pub fn ui_form(request_id: &str, data: Map<String, Value>) -> Command {
        ui_response(request_id, json!({"data": data}))
    }
}

fn ui_response(request_id: &str, body: Value) -> Command {
    let mut command = Command::new(CommandKind::ExtensionUiResponse, body);
    if let Value::Object(map) = &mut command.value {
        map.insert("id".into(), Value::String(request_id.to_owned()));
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_carries_images_and_the_queue_mode_only_when_given() {
        let plain = Command::prompt("hi", &[], None).with_id("p1");
        assert_eq!(
            plain.as_value(),
            &json!({"id": "p1", "type": "prompt", "message": "hi"})
        );
        let image = Image {
            mime_type: "image/png".into(),
            data: "AAAA".into(),
        };
        let queued = Command::prompt("hi", &[image], Some(Streaming::FollowUp));
        assert_eq!(queued.as_value()["streamingBehavior"], "followUp");
        assert_eq!(
            queued.as_value()["images"],
            json!([{"type": "image", "mimeType": "image/png", "data": "AAAA"}])
        );
    }

    #[test]
    fn a_ui_answer_carries_the_request_id_and_no_command_id() {
        let answer = Command::ui_value("abc", "Approve");
        assert_eq!(
            answer.as_value(),
            &json!({"type": "extension_ui_response", "id": "abc", "value": "Approve"})
        );
        assert_eq!(answer.kind(), "extension_ui_response");
    }

    #[test]
    fn queues_and_levels_use_omp_spelling() {
        let remove = Command::remove_queued_message("x", Queue::FollowUp);
        assert_eq!(remove.as_value()["queue"], "followUp");
        let sub = Command::set_subagent_subscription(SubagentLevel::Events);
        assert_eq!(sub.as_value()["level"], "events");
    }
}
