//! Thin facade for repository worker scheduling, execution lifecycle, and context rollover.
//!
//! Splits worker responsibilities across `worker/{schedule,direct,rollover,fork,events,lifecycle}.rs`
//! while preserving every existing `pub(crate)` / `pub(super)` export path and test visibility.

#[cfg(test)]
#[allow(unused_imports)]
use super::*;

mod direct;
mod events;
mod fork;
mod lifecycle;
mod rollover;
mod schedule;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(super) use direct::{
    DIRECT_REF_PREFIX, direct_paths_conflict, direct_snapshot_ref, expand_direct_turn_scope,
    has_concurrent_direct_activity_in,
};
#[allow(unused_imports)]
pub(crate) use lifecycle::{acknowledge_task_inputs, parse_name_status};
#[allow(unused_imports)]
pub(crate) use rollover::MAX_WORKER_COMPACT_RECOVERIES;
#[allow(unused_imports)]
pub(crate) use schedule::recover_task_sessions;
#[allow(unused_imports)]
pub(super) use schedule::{can_resume_tasks, schedule};

#[cfg(test)]
#[allow(unused_imports)]
use direct::{
    DirectBaseline, DirectScopeInput, DirectScopes, direct_scopes,
    load_direct_baseline_for_attempt, merge_direct_scope, resolve_direct_schedule_context,
};
#[cfg(test)]
#[allow(unused_imports)]
use events::{
    WORKER_EVENT_CHANNEL_CAPACITY, WorkerEventSender, WorkerEventWriter, WorkerEvents,
    run_with_worker_events,
};
#[cfg(test)]
#[allow(unused_imports)]
use fork::{
    CrossTaskFork, CrossTaskForkFallback, CrossTaskForkResolution, TaskSessionPlan,
    load_previous_run, resolve_attempt_artifact, resolve_attempt_task, resolve_cross_task_fork,
    resolve_previous_run,
};
#[cfg(test)]
#[allow(unused_imports)]
use lifecycle::{
    AttemptEnd, FinishAttemptOutcome, StopCheck, await_stop_after_interrupt,
    carry_forward_changed_files, check_codex_worktree, check_reports, check_resume_dir,
    claim_task_inputs, collect_attempt_changed_files, effective_task_skills, finish_stop_check,
    finish_task_attempt, finish_task_attempt_detailed, has_attempt_direct_snapshot,
    has_attempt_files_event, received_task_inputs, record_stop_target,
    record_worker_error_observation, record_worker_summary_observation, stop_check,
    watch_task_signals, worker_session_purpose,
};
#[cfg(test)]
#[allow(unused_imports)]
use rollover::{clear_attempt_task_run, run_context_window};
#[cfg(test)]
#[allow(unused_imports)]
use schedule::{ActiveWorkerSlot, TaskPriority, task_priorities};
