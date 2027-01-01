//! Thin facade for centralized prompt builders and UTF-8 safe character-budget truncation helpers.
//!
//! Splits static templates/budgets, truncation/summary helpers, coordinator prompts, worker/review
//! prompts, and unit tests into `prompts/{rules,truncate,coordinator,worker,tests}.rs` while
//! preserving `prompts::context` and every existing `pub(crate)` export path.

#[path = "repo/coordinator/context.rs"]
pub(crate) mod context;
pub(crate) use context::coordinator_model_context;

mod coordinator;
mod rules;
mod truncate;
mod worker;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub(crate) use coordinator::{
    ComposerPredictPrompt, CoordinatorMode, CoordinatorPrompt, CoordinatorScene,
    ReviewRepairPrompt, acp_correction_prompt, acp_schema_instruction,
    composer_predict_invocation_prompt, coordinator_system_digest,
    is_coordinator_slim_resume_system_prompt, review_repair_prompt, session_capsule_extract_prompt,
};
#[cfg(test)]
#[allow(unused_imports)]
use coordinator::coordinator_sections;

#[allow(unused_imports)]
pub(crate) use rules::{
    BOARD_POST_ITEM_MAX_CHARS, COORDINATOR_SLIM_RESUME_HEADER, COORDINATOR_STATIC_PREFIX,
    COORDINATOR_VERIFICATION_ITEM_MAX_CHARS, COORDINATOR_VERIFICATION_TOTAL_CHARS,
    HISTORY_MESSAGE_MAX_CHARS, HISTORY_MESSAGES_TOTAL_CHARS, LATEST_LEAD_MESSAGE_MAX_CHARS,
    NATIVE_READONLY_SYSTEM_PROMPT, PRIOR_VERIFICATION_KEY_TAIL_MAX_CHARS,
    PRIOR_VERIFICATION_MAX_ITEMS, PRIOR_VERIFICATION_TOTAL_CHARS, TEST_REVIEW_REQUEST_MAX_CHARS,
    VERIFICATION_DIAGNOSTIC_MESSAGE_MAX_CHARS, VERIFICATION_DIAGNOSTICS_MAX_ITEMS,
    VERIFICATION_DIAGNOSTICS_TOTAL_CHARS, VERIFICATION_KEY_TAIL_MAX_CHARS,
    VERIFICATION_LOG_MAX_CHARS, WORKER_BOARD_MENTIONS_CHARS, WORKER_COMPACT_BOARD_MENTIONS_CHARS,
    WORKER_COMPACT_BOARD_POST_MAX_CHARS, WORKER_COMPACT_ROLLOVER_MAX_CHARS,
    WORKER_CROSS_TASK_FORK_MAX_CHARS, WORKER_ROLLOVER_MAX_CHARS,
};
#[allow(unused_imports)]
use rules::{HANDOFF_MAX_CHARS, PLAN_TASKS_TOTAL_CHARS};
#[cfg(test)]
#[allow(unused_imports)]
use rules::{
    DATA_BOUNDARY, HEAD_TAIL_MARKER, READ_ONLY_RULES, READ_ONLY_VERIFICATION, TRUNCATED_SUFFIX,
    WORKER_NSH_CONSTRAINTS, WORKER_VERIFICATION,
};

#[allow(unused_imports)]
pub(crate) use truncate::{
    RequestBudget, SkillReference, SplitPrompt, budget_prior_verification_logs,
    compact_verification_diagnostics_vec, compact_verification_summary,
    extract_verification_key_tail, request_tokens, take_suffix_chars, truncate_chars_counted,
    truncate_head_tail_counted, truncate_history_messages, truncate_verification_log,
    truncate_verification_logs,
};
#[allow(unused_imports)]
use truncate::{
    budget_discussion, budget_history, budget_plan, budget_question, budget_task, budget_tasks,
    cap_field, is_non_user_message,
};

#[allow(unused_imports)]
pub(crate) use worker::{
    CandidateReviewPrompt, CandidateSimplifyPrompt, TestReviewPrompt, VerificationFailurePrompt,
    WorkerBudgetMode, WorkerHandoffSummary, WorkerPrompt, WorkerRolloverSection, WorkerSessionMode,
    candidate_merge_review_prompt, candidate_review_prompt, candidate_simplify_prompt,
    format_canvas_index_line, format_cross_task_fork_header, format_memory_item_line,
    format_review_board_posts, format_worker_handoff_summary, format_worker_rollover_section,
    merge_conflict_prompt, merge_review_prompt, squash_commit_prompt, test_review_prompt,
    trim_worker_board_mentions, verification_failure_prompt, worker_board_mention_cost,
    worker_board_mention_prompt, worker_board_upper_post_ids, worker_correction_prompt,
    worker_handoff_extract_prompt, worker_handoff_schema, worker_invocation_prompt,
    worker_rollover_summary_budget,
};
#[cfg(test)]
#[allow(unused_imports)]
use worker::{worker_prompt, worker_prompt_parts};
