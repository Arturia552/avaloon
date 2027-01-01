//! Thin facade for the session-scoped coordination board.
//!
//! Splits board domain logic across `board/{types,posts,attachments,sleep,tests}.rs` while
//! preserving every existing `pub` / `pub(crate)` / `pub(super)` export path.

pub mod attachments;
mod posts;
mod sleep;
mod types;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use attachments::{
    BOARD_FILE_PREFIX, BoardAttachmentData, BoardPostFile, MAX_BOARD_ATTACHMENT_BYTES,
    MAX_BOARD_ATTACHMENTS, MAX_BOARD_ATTACHMENTS_TOTAL_BYTES,
};
#[allow(unused_imports)]
pub(super) use posts::{
    ACTIVE_WORKER_BLOCKER_SQL, get_post, post_exists, recent_coordinator_posts, validate_post_body,
    validate_post_ref_ids, validate_post_refs_in_db,
};
#[allow(unused_imports)]
pub use posts::{
    active_contracts, create_post, create_post_with_attachments, latest_post_id, list_all_posts,
    publish_post, publish_post_with_attachments, read_posts, worker_board_context,
};
#[allow(unused_imports)]
pub(crate) use posts::{
    active_worker_blockers, create_auto_handoff_post, delivery_batch, has_attempt_handoff_post,
    live_mentions_after, mark_live_mentions_delivered, pending_important,
};
#[allow(unused_imports)]
pub use sleep::{
    RuntimeBoardRouter, check_and_record_wake, clear_sleep_state, cursor, list_cursors,
    record_sleep_intent, submit_sleep_intent,
};
#[allow(unused_imports)]
pub(crate) use sleep::{
    SleepCommitCheck, deps_ready_in_db, invalidate_ready_downstream_tasks, record_manual_wake,
    verify_sleep_before_commit, wake_unblocked_sleeping_tasks,
};
#[allow(unused_imports)]
pub(super) use sleep::{TaskWakeResult, WakeTrigger, try_wake_task};
#[allow(unused_imports)]
pub use types::{
    ALL_MENTION_KEY, BoardAuthorKind, BoardBreakerReason, BoardCircuitBreakerError,
    BoardCircuitLimits, BoardCursor, BoardEvent, BoardEventHook, BoardPost, BoardPostAttachment,
    BoardPostInput, BoardPostKind, BoardReadQuery, BoardReadResult, BoardSleepInput,
    BoardSleepOutcome, BoardWakeInput, BoardWakeOutcome, COORDINATOR_CURSOR_ID, COORDINATOR_KEY,
    DEFAULT_READ_LIMIT, LEAD_ALIAS_KEY, MAX_KEY_CHARS, MAX_MENTIONS_PER_POST, MAX_POST_BODY_CHARS,
    MAX_READ_LIMIT, MAX_SLEEP_REASON_CHARS, ParseBoardEnumError, SYSTEM_KEY, USER_KEY,
    WorkerBoardContext, normalize_key, normalize_mentions,
};
#[allow(unused_imports)]
pub(crate) use types::is_lead_key;
#[allow(unused_imports)]
pub(super) use types::{ActiveTask, extract_depends_on, load_active_tasks};
