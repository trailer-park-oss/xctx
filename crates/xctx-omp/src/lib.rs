//! omp's RPC protocol for xctx, with no window in sight.
//!
//! omp (oh-my-pi) runs as `omp --mode rpc-ui`: commands go in as JSON lines on its input, frames come back on its
//! output (`omp://rpc.md` in omp itself is the reference). This crate has four parts, each testable alone:
//!
//! - [`codec`]: lines to logical frames, including protocol v2's `rpc_chunk` reassembly.
//! - [`frame`] and [`command`]: what omp says ([`Frame`]) and what xctx says ([`Command`]). Decoding never
//!   fails on something new: an unknown frame is kept as it is.
//! - [`client`]: the child process, its two threads and the handshake.
//! - [`model`]: [`SessionModel`], a pure reducer from frames to the state a pane draws, and the [`Effect`]s the
//!   host carries out. Replaying a recorded conversation (`tests/fixtures`) reproduces a session exactly. Its
//!   entries and tool calls are shared between clones ([`Entries`], [`ToolRuns`]), so a snapshot is cheap.
//! - [`tool`]: what a tool call is about ([`ToolKind`], [`ToolInput`]), read from its arguments once.
//! - [`form`]: omp's `ask` tool sends an HTML form; this parses the subset omp produces and checks answers the
//!   way omp does, so a reply omp would reject is never sent.
//!
//! Nothing here approves anything: a tool approval is a request the user answers.

#![warn(missing_docs)]

pub mod client;
pub mod codec;
pub mod command;
mod error;
pub mod form;
pub mod frame;
pub mod model;
mod shared;
mod status;
pub mod tool;

pub use client::{Incoming, LaunchSpec, OmpClient, Started};
pub use command::{Command, CommandKind, Image, Queue, Streaming, SubagentLevel};
pub use error::{OmpError, Result};
pub use frame::{Approval, Frame, PromptResult, Ready, Response, UiMethod, UiRequest};
pub use model::{
    AssistantEntry, Block, BtwRecord, Effect, Entries, Entry, Level, Phase, SessionInfo,
    SessionModel, Subagent, Todo, TodoPhase, ToolRun, ToolRuns, ToolState,
};
pub use status::{BtwStatus, StopReason, SubagentStatus, TodoStatus};
pub use tool::{ToolInput, ToolKind};
