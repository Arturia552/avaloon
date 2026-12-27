//! Thin facade for process runtime, control channels, process trees, command execution, and agent dispatch.
//!
//! Splits core responsibilities across `process/{host_runtime,control,tree,exec,agent,tests}.rs`
//! while preserving every existing `pub`, `pub(crate)`, `pub(super)`, and child-module `super::` export.

mod agent;
pub(crate) mod antigravity;
pub mod codex;
mod codex_events;
mod codex_policy;
mod command_event;
mod control;
mod exec;
mod host_runtime;
mod models;
mod tree;

#[cfg(test)]
mod tests;

#[cfg(test)]
#[allow(unused_imports)]
use agent::AGY_OPTIONS_TTL;
#[cfg(test)]
#[allow(unused_imports)]
pub use agent::MockAgent;
#[allow(unused_imports)]
pub use agent::{
    Agent, AgentSession, Cli, Invocation, RoleConfig, antigravity_command, codex_command,
};
#[allow(unused_imports)]
pub(crate) use agent::{
    AgentSelection, CodexBaseline, CodexBaselineMode, CodexUsageCounters, SessionPurpose,
    UsageCapture, UsageNormalizer, apply_codex_usage_delta, build_codex_usage_snapshot,
    has_usage_counts, is_activity_event, probe_antigravity_status, probe_command,
    trim_explicit_model, uses_system_prompt,
};
#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use agent::{MockNativeLoopAgent, MockSessionAgent};
#[allow(unused_imports)]
use agent::{combined_prompt, encode_image, git_safe_directory};

pub(crate) use crate::board_mcp::BoardMcpEndpoint;
pub(crate) use codex_policy::{CodexPolicy, Subagents};

#[allow(unused_imports)]
pub(crate) use control::{
    NativeNextTurn, NativeTurnCommand, NativeTurnControl, NativeTurnControlSender,
    NativeTurnOutcome, NativeTurnRequest, StopTarget, TaskControl, TaskControlEvent,
    TaskControlSender, TaskInstruction, TaskReceipt, TaskRunError,
};

#[cfg(test)]
#[allow(unused_imports)]
use exec::{
    AGENT_SILENCE_TIMEOUT_ENV, AGENT_TOTAL_TIMEOUT_ENV, VERIFICATION_SILENCE_TIMEOUT_ENV,
    VERIFICATION_TOTAL_TIMEOUT_ENV, stream_output,
};
#[allow(unused_imports)]
pub(super) use exec::{COMMAND_ERROR_TAIL_CHARS, bound_command_output};
#[allow(unused_imports)]
pub(crate) use exec::{
    CapturedOutput, IdleLifecycleDecision, LifecycleAction, MAX_CAPTURED_COMMAND_OUTPUT_CHARS,
    TimeoutKind, command_failure, run_separated, run_separated_async, run_separated_bounded,
    run_separated_bounded_async, run_separated_with_timeouts, run_separated_with_timeouts_async,
    run_streaming, run_streaming_async, watch_lifecycle,
};
#[allow(unused_imports)]
pub use exec::{
    DEFAULT_AGENT_SILENCE_TIMEOUT, DEFAULT_AGENT_TOTAL_TIMEOUT,
    DEFAULT_VERIFICATION_SILENCE_TIMEOUT, DEFAULT_VERIFICATION_TOTAL_TIMEOUT, ExecutionTimeouts,
    LifecyclePolicy, Output, RpcError, cancellable_output, cancellable_output_async, run,
    run_observing, run_observing_bounded, run_observing_with_timeouts, run_piped_async,
    run_piped_bounded_async, run_piped_with_timeouts_async,
};
#[allow(unused_imports)]
use exec::{
    FRAME_LIMIT, JsonRpcReadError, command_error_tail, parse_jsonrpc_response, read_jsonrpc_frame,
    write_frame,
};

#[allow(unused_imports)]
pub use host_runtime::Cancellation;
#[allow(unused_imports)]
pub(crate) use host_runtime::{RuntimeSlot, register_host_runtime, runtime};

#[allow(unused_imports)]
pub use tree::FULL_VERIFICATION_LOG_MAX_BYTES;
#[cfg(test)]
#[allow(unused_imports)]
use tree::{DEFAULT_LOG_HEAD_BYTES, DEFAULT_LOG_TAIL_BYTES, Log};
#[allow(unused_imports)]
pub(crate) use tree::{Pipes, ProcessTree, instance_stopped};
