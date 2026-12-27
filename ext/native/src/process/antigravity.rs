//! Thin facade for the Antigravity ACP backend.
//!
//! Splits tool-call tracking, protocol helpers, options caching, session opening,
//! turn execution, and unit tests across `antigravity/*` while preserving every
//! existing export and `server.rs` / `tests.rs` visibility contract.

mod options;
mod protocol;
mod runner;
mod server;
mod session;
mod tool_call;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use protocol::AntigravityCapabilities;

#[allow(unused_imports)]
pub(crate) use options::{OptionsCachePolicy, SessionOptions};
#[allow(unused_imports)]
pub(crate) use protocol::{MIN_CLI_VERSION, is_version_supported, parse_cli_version};
#[allow(unused_imports)]
pub(crate) use runner::{clean_validated_conversations, valid_conversation_ids};
#[allow(unused_imports)]
pub(crate) use server::{Config, Error, Manager, ProcessMode};
#[allow(unused_imports)]
pub(crate) use session::EphemeralCleanup;

#[allow(unused_imports)]
use options::DefaultOptionsCache;
#[allow(unused_imports)]
use protocol::{agent_capabilities, prompt_stopped, supports_session_capability};

#[cfg(test)]
#[allow(unused_imports)]
use super::{
    AgentSession, BoardMcpEndpoint, COMMAND_ERROR_TAIL_CHARS, Cancellation, Cli, CodexPolicy,
    ExecutionTimeouts, Invocation, NativeNextTurn, NativeTurnCommand, NativeTurnControl,
    NativeTurnOutcome, NativeTurnRequest, RoleConfig, SessionPurpose, StopTarget, TaskControl,
    TaskControlEvent, TaskInstruction, TaskRunError, command_error_tail,
};
#[cfg(test)]
#[allow(unused_imports)]
use crate::prompts;
#[cfg(test)]
#[allow(unused_imports)]
use anyhow::{Context, Result, anyhow};
#[cfg(test)]
#[allow(unused_imports)]
use protocol::{
    SESSION_TITLE_MAX_CHARS, emit_prompt_usage, emit_session_title, is_rpc_error,
    merge_eager_mcp_meta, parse_session_title, parse_usage_report, sanitize_session_title,
};
#[cfg(test)]
#[allow(unused_imports)]
use runner::{
    CONTROL_TIMEOUT, PromptEventState, PromptWatchdog, ReasoningAccumulator, STOP_CONFIRM_TIMEOUT,
    TURN_USAGE_TIMEOUT, clean_validated_conversations_with_timeout,
};
#[cfg(test)]
#[allow(unused_imports)]
use serde_json::{Value, json};
#[cfg(test)]
#[allow(unused_imports)]
use server::SessionEvent;
#[cfg(test)]
#[allow(unused_imports)]
use session::{
    EarlySessionUpdates, SessionMeta, apply_open_event, open_new_session, open_restore_session,
    open_session,
};
#[cfg(test)]
#[allow(unused_imports)]
use std::{
    collections::HashMap,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};
#[cfg(test)]
#[allow(unused_imports)]
use tokio::time::timeout;
#[cfg(test)]
#[allow(unused_imports)]
use tool_call::{
    new_tool_call, record_permission_cancelled, tool_progress, update_tool_call_fields,
};
