//! Board read cursors, watermark-guarded sleep intents, wake circuit breakers, and runtime mention routing.

use super::{
    posts::{
        PostRouting, WorkerFeed, WorkerRoute, create_post, latest_post_id, worker_posts_after,
    },
    types::{
        BOARD_CURSOR_COLUMNS, BoardAuthorKind, BoardBreakerReason, BoardCircuitBreakerError,
        BoardCircuitLimits, BoardCursor, BoardEvent, BoardEventHook, BoardPost, BoardPostInput,
        BoardPostKind, BoardSleepInput, BoardSleepOutcome, BoardWakeInput, BoardWakeOutcome,
        COORDINATOR_KEY, MAX_SLEEP_REASON_CHARS, USER_KEY, extract_depends_on, is_lead_key,
        load_active_tasks, load_task_meta, normalize_key, normalize_mentions, row_to_cursor,
    },
};
use crate::state::{State, now};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::sync::Arc;

/// Fetches the `board_cursors` row for `(requirement, task_id)`, if present.
///
/// # Errors
/// Returns an error if the SQLite query or row deserialization fails.
pub fn cursor(db: &Connection, requirement: &str, task_id: &str) -> Result<Option<BoardCursor>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT {BOARD_CURSOR_COLUMNS} FROM board_cursors WHERE requirement = ?1 AND task_id = ?2"
            ),
            params![requirement, task_id],
            row_to_cursor,
        )
        .optional()?)
}

/// Lists all `board_cursors` rows for `requirement`, ordered by `task_id`.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn list_cursors(db: &Connection, requirement: &str) -> Result<Vec<BoardCursor>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_CURSOR_COLUMNS} FROM board_cursors WHERE requirement = ?1 ORDER BY task_id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_cursor)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(super) fn advance_read_cursor(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    post_id: i64,
) -> Result<i64> {
    let updated_at = now();
    let last_read: i64 = db.query_row(
        "INSERT INTO board_cursors(requirement, task_id, last_read_post_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             last_read_post_id = max(board_cursors.last_read_post_id, excluded.last_read_post_id),
             updated_at = excluded.updated_at
         RETURNING last_read_post_id",
        params![requirement, task_id, post_id, updated_at],
        |r| r.get(0),
    )?;
    Ok(last_read)
}

/// Atomically checks for missed relevant posts after the watermark and records sleep intent if none arrived.
///
/// # Errors
/// Returns an error if the task does not exist, inputs are invalid, or SQLite operations fail.
pub fn record_sleep_intent(db: &Connection, input: &BoardSleepInput) -> Result<BoardSleepOutcome> {
    let (plan_key, _state, _attempt, definition) =
        load_task_meta(db, &input.requirement, &input.task_id)?;
    let task_key = normalize_key(&plan_key)?.context("任务标识无效")?;
    let depends_on = extract_depends_on(&definition);

    let reason = input.reason.trim();
    ensure!(!reason.is_empty(), "休眠原因不能为空");
    ensure!(
        reason.chars().count() <= MAX_SLEEP_REASON_CHARS,
        "休眠原因超过字数上限 ({MAX_SLEEP_REASON_CHARS})"
    );
    let wait_for = normalize_mentions(&input.wait_for, Some(&task_key))?;

    // Freeze delivery at registration so a later append cannot hide a racing wake.
    let (existing, delivered) = db
        .prepare_cached(&format!(
            "SELECT {BOARD_CURSOR_COLUMNS}, last_delivered_post_id
             FROM board_cursors WHERE requirement=? AND task_id=?"
        ))?
        .query_row(params![input.requirement, input.task_id], |row| {
            let delivered = row.get::<_, i64>("last_delivered_post_id")?;
            Ok((Some(row_to_cursor(row)?), delivered))
        })
        .optional()?
        .unwrap_or((None, 0));
    let watermark = input
        .after_post_id
        .unwrap_or_else(|| existing.as_ref().map_or(0, |c| c.last_read_post_id));
    ensure!(watermark >= 0, "无效的公告板水位线");

    let new_posts = worker_posts_after(
        db,
        &input.requirement,
        &input.task_id,
        &task_key,
        &depends_on,
        watermark,
        WorkerFeed::Sleep {
            wait_for: &wait_for,
            delivered,
        },
    )?;
    if !new_posts.is_empty() {
        let latest = latest_post_id(db, &input.requirement)?;
        let current_cursor = if existing.as_ref().is_some_and(BoardCursor::is_sleeping) {
            clear_sleep_state(db, &input.requirement, &input.task_id)?
        } else {
            existing
        };
        return Ok(BoardSleepOutcome::AbortedNewPosts {
            watermark,
            latest_post_id: latest,
            new_posts,
            cursor: current_cursor,
        });
    }

    let updated_at = now();
    let wait_for_json = serde_json::to_string(&wait_for)?;
    db.execute(
        "INSERT INTO board_cursors(
            requirement, task_id, last_read_post_id,
            sleep_after_post_id, sleep_reason, sleep_wait_for, updated_at
         ) VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             sleep_after_post_id = excluded.sleep_after_post_id,
             sleep_reason = excluded.sleep_reason,
             sleep_wait_for = excluded.sleep_wait_for,
             updated_at = excluded.updated_at",
        params![
            &input.requirement,
            &input.task_id,
            watermark.max(delivered),
            reason,
            wait_for_json,
            updated_at,
        ],
    )?;

    let saved = cursor(db, &input.requirement, &input.task_id)?
        .expect("cursor row exists immediately after upsert");
    Ok(BoardSleepOutcome::Sleeping { cursor: saved })
}

fn find_waker_cursor(
    db: &Connection,
    requirement: &str,
    waker_task_id: Option<&str>,
    waker_key: &str,
) -> Result<Option<BoardCursor>> {
    if let Some(task_id) = waker_task_id.map(str::trim).filter(|s| !s.is_empty()) {
        return cursor(db, requirement, task_id);
    }
    let resolved_task_id: Option<String> = db
        .query_row(
            "SELECT id FROM tasks
             WHERE requirement = ?1 AND plan_key = ?2
             ORDER BY enabled DESC, ordinal DESC, rowid DESC
             LIMIT 1",
            params![requirement, waker_key],
            |r| r.get(0),
        )
        .optional()?;
    match resolved_task_id {
        Some(task_id) => cursor(db, requirement, &task_id),
        None => Ok(None),
    }
}

/// Evaluates self-mention ignore and wake/rework/A-B ping-pong hard circuit breakers, atomically
/// updating `board_cursors` and clearing sleep intent when the wake is permitted.
///
/// # Errors
/// Returns an error if the target task does not exist, waker key is invalid, or SQLite fails.
pub fn check_and_record_wake(
    db: &Connection,
    input: &BoardWakeInput,
    limits: &BoardCircuitLimits,
) -> Result<BoardWakeOutcome> {
    let (target_plan_key, target_state, _attempt, _def) =
        load_task_meta(db, &input.requirement, &input.target_task_id)?;
    let target_key = normalize_key(&target_plan_key)?.context("目标任务标识无效")?;
    let is_rework = input.rework || target_state == "artifact_ready";

    let waker_task_id = input
        .waker_task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let waker_key = match normalize_key(&input.waker_key)? {
        Some(key) => key,
        None => match (input.waker_kind, waker_task_id) {
            (BoardAuthorKind::Worker, Some(wid)) => {
                let (plan_key, _, _, _) = load_task_meta(db, &input.requirement, wid)?;
                normalize_key(&plan_key)?.context("唤醒来源任务标识无效")?
            }
            (BoardAuthorKind::Worker, None) => {
                anyhow::bail!("worker 唤醒必须指定 wakerKey 或 wakerTaskId")
            }
            (kind, _) => kind.default_key().to_owned(),
        },
    };

    if waker_task_id == Some(input.target_task_id.as_str()) || waker_key == target_key {
        return Ok(BoardWakeOutcome::IgnoredSelfMention);
    }

    let existing_target = cursor(db, &input.requirement, &input.target_task_id)?;
    let current_wakes = existing_target.as_ref().map_or(0, |c| c.wake_count);
    let current_rework_wakes = existing_target.as_ref().map_or(0, |c| c.rework_wake_count);
    let target_ping_pong = existing_target.as_ref().map_or(0, |c| c.ping_pong_count);

    if current_wakes >= limits.max_wakes_per_task {
        return Ok(BoardWakeOutcome::Tripped {
            reason: BoardBreakerReason::WakeLimit {
                task_id: input.target_task_id.clone(),
                target_key,
                wake_count: current_wakes,
                limit: limits.max_wakes_per_task,
            },
            cursor: existing_target,
        });
    }

    if is_rework && current_rework_wakes >= limits.max_rework_wakes_per_task {
        return Ok(BoardWakeOutcome::Tripped {
            reason: BoardBreakerReason::ReworkWakeLimit {
                task_id: input.target_task_id.clone(),
                target_key,
                rework_wake_count: current_rework_wakes,
                limit: limits.max_rework_wakes_per_task,
            },
            cursor: existing_target,
        });
    }

    let next_ping_pong = if input.waker_kind == BoardAuthorKind::Worker {
        let waker_cursor = find_waker_cursor(db, &input.requirement, waker_task_id, &waker_key)?;
        let is_reciprocal = waker_cursor
            .as_ref()
            .and_then(|c| c.last_waker_key.as_deref())
            == Some(target_key.as_str());
        if is_reciprocal {
            let waker_pp = waker_cursor.as_ref().map_or(0, |c| c.ping_pong_count);
            let prev_pp = target_ping_pong.max(waker_pp);
            if prev_pp >= limits.max_ping_pong_rounds {
                return Ok(BoardWakeOutcome::Tripped {
                    reason: BoardBreakerReason::PingPongLimit {
                        task_id: input.target_task_id.clone(),
                        target_key,
                        waker_key,
                        ping_pong_count: prev_pp,
                        limit: limits.max_ping_pong_rounds,
                    },
                    cursor: existing_target,
                });
            }
            prev_pp.saturating_add(1)
        } else {
            0
        }
    } else {
        0
    };

    let updated_at = now();
    let rework_delta = i64::from(is_rework);
    db.execute(
        "INSERT INTO board_cursors(
            requirement, task_id, last_read_post_id,
            sleep_after_post_id, sleep_reason, sleep_wait_for,
            wake_count, rework_wake_count, last_waker_key, ping_pong_count, updated_at
         ) VALUES (?1, ?2, 0, NULL, NULL, '[]', 1, ?3, ?4, ?5, ?6)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             sleep_after_post_id = NULL,
             sleep_reason = NULL,
             sleep_wait_for = '[]',
             wake_count = board_cursors.wake_count + 1,
             rework_wake_count = board_cursors.rework_wake_count + excluded.rework_wake_count,
             last_waker_key = excluded.last_waker_key,
             ping_pong_count = excluded.ping_pong_count,
             updated_at = excluded.updated_at",
        params![
            &input.requirement,
            &input.target_task_id,
            rework_delta,
            &waker_key,
            i64::from(next_ping_pong),
            updated_at,
        ],
    )?;

    let saved = cursor(db, &input.requirement, &input.target_task_id)?
        .expect("cursor row exists immediately after wake upsert");
    Ok(BoardWakeOutcome::Allowed {
        cursor: saved,
        rework: is_rework,
        ping_pong_count: next_ping_pong,
    })
}

/// Clears sleep intent fields on `(requirement, task_id)` while preserving read cursor and breaker counters.
///
/// # Errors
/// Returns an error if SQLite update or cursor lookup fails.
pub fn clear_sleep_state(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<Option<BoardCursor>> {
    let updated_at = now();
    db.execute(
        "UPDATE board_cursors
         SET sleep_after_post_id = NULL,
             sleep_reason = NULL,
             sleep_wait_for = '[]',
             updated_at = ?3
         WHERE requirement = ?1 AND task_id = ?2",
        params![requirement, task_id, updated_at],
    )?;
    cursor(db, requirement, task_id)
}

/// Result of atomically re-validating a worker's sleep watermark before committing `state='sleeping'`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SleepCommitCheck {
    /// No relevant posts arrived after `sleep_after_post_id`; task may safely enter `sleeping`.
    Confirmed(BoardCursor),
    /// Sleep intent was already cleared or invalidated by newer relevant posts; task should resume.
    Aborted(Option<i64>),
}

/// Atomically re-checks a task's `sleep_after_post_id` watermark before committing `sleeping`.
/// Clears sleep state if relevant newer posts arrived to guarantee zero lost wakeups.
///
/// # Errors
/// Returns an error if the task does not exist or SQLite queries fail.
pub(crate) fn verify_sleep_before_commit(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<SleepCommitCheck> {
    let Some(existing) = cursor(db, requirement, task_id)? else {
        return Ok(SleepCommitCheck::Aborted(None));
    };
    let Some(watermark) = existing.sleep_after_post_id else {
        return Ok(SleepCommitCheck::Aborted(None));
    };
    let (plan_key, _state, _attempt, definition) = load_task_meta(db, requirement, task_id)?;
    let task_key = normalize_key(&plan_key)?.context("任务标识无效")?;
    let depends_on = extract_depends_on(&definition);
    let missed = worker_posts_after(
        db,
        requirement,
        task_id,
        &task_key,
        &depends_on,
        watermark,
        WorkerFeed::Sleep {
            wait_for: &existing.sleep_wait_for,
            delivered: 0,
        },
    )?;
    if let Some(post) = missed.last() {
        clear_sleep_state(db, requirement, task_id)?;
        return Ok(SleepCommitCheck::Aborted(Some(post.id)));
    }
    Ok(SleepCommitCheck::Confirmed(existing))
}

/// Clears sleep intent and resets ping-pong streak when a human manually wakes a task.
///
/// # Errors
/// Returns an error if SQLite upsert fails.
pub(crate) fn record_manual_wake(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<BoardCursor> {
    let updated_at = now();
    db.execute(
        "INSERT INTO board_cursors(
            requirement, task_id, last_read_post_id,
            sleep_after_post_id, sleep_reason, sleep_wait_for,
            wake_count, rework_wake_count, last_waker_key, ping_pong_count, updated_at
         ) VALUES (?1, ?2, 0, NULL, NULL, '[]', 0, 0, ?3, 0, ?4)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             sleep_after_post_id = NULL,
             sleep_reason = NULL,
             sleep_wait_for = '[]',
             last_waker_key = excluded.last_waker_key,
             ping_pong_count = 0,
             updated_at = excluded.updated_at",
        params![requirement, task_id, USER_KEY, updated_at],
    )?;
    cursor(db, requirement, task_id)?.context("更新人工唤醒游标后记录缺失")
}

pub(in crate::repo) enum TaskWakeResult {
    Skipped,
    Woken(BoardEvent),
    Tripped(BoardBreakerReason),
}

pub(in crate::repo) enum WakeTrigger {
    BoardPost(i64),
    WatchdogL1(i64),
}

pub(in crate::repo) fn try_wake_task(
    db: &Connection,
    root: &str,
    input: &BoardWakeInput,
    depends_on: Option<&[String]>,
    trigger: WakeTrigger,
    limits: &BoardCircuitLimits,
) -> Result<TaskWakeResult> {
    if let Some(deps) = depends_on
        && !deps_ready_in_db(db, &input.requirement, deps)?
    {
        return Ok(TaskWakeResult::Skipped);
    }
    match check_and_record_wake(db, input, limits)? {
        BoardWakeOutcome::IgnoredSelfMention => Ok(TaskWakeResult::Skipped),
        BoardWakeOutcome::Allowed { cursor, rework, .. } => {
            let (stage, source, post_id) = match trigger {
                WakeTrigger::BoardPost(id) => ("等待公告板唤醒", "board_post", id),
                WakeTrigger::WatchdogL1(id) => ("Watchdog L1 唤醒", "watchdog_l1", id),
            };
            let updated = db.execute(
                "UPDATE tasks SET state = 'waiting', stage = ?1, error = NULL
                 WHERE id = ?2 AND state = 'sleeping'",
                params![stage, &input.target_task_id],
            )?;
            if updated == 1 {
                if rework {
                    invalidate_ready_downstream_tasks(
                        db,
                        &input.requirement,
                        &input.target_task_id,
                    )?;
                }
                crate::repo::log(
                    db,
                    &input.requirement,
                    Some(&input.target_task_id),
                    None,
                    &serde_json::json!({
                        "kind": "board_wake",
                        "source": source,
                        "postId": post_id,
                        "rework": rework,
                    }),
                )?;
                Ok(TaskWakeResult::Woken(BoardEvent::WakeRecorded {
                    root: root.to_owned(),
                    requirement: input.requirement.clone(),
                    task_id: input.target_task_id.clone(),
                    waker_key: input.waker_key.clone(),
                    rework,
                    cursor,
                }))
            } else {
                Ok(TaskWakeResult::Skipped)
            }
        }
        BoardWakeOutcome::Tripped { reason, .. } => Ok(TaskWakeResult::Tripped(reason)),
    }
}

/// Wakes any `sleeping` tasks in `requirement` whose `dependsOn` are now all `artifact_ready`
/// and whose `sleep_after_post_id` watermark already has missed relevant posts.
///
/// # Errors
/// Returns an error if SQLite queries or wake updates fail.
pub(crate) fn wake_unblocked_sleeping_tasks(
    db: &Connection,
    root: &str,
    requirement: &str,
    limits: &BoardCircuitLimits,
) -> Result<(Vec<BoardEvent>, Vec<BoardBreakerReason>)> {
    let mut stmt = db.prepare_cached(
        "SELECT id, plan_key, definition
         FROM tasks
         WHERE requirement = ?1 AND enabled = 1 AND state = 'sleeping'
         ORDER BY ordinal, rowid",
    )?;
    let sleeping: Vec<(String, String, String)> = stmt
        .query_map([requirement], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut wake_events = Vec::new();
    let mut breaker_trips = Vec::new();
    for (task_id, plan_key, definition) in sleeping {
        let Some(task_key) = normalize_key(&plan_key)? else {
            continue;
        };
        let depends_on = extract_depends_on(&definition);
        if !deps_ready_in_db(db, requirement, &depends_on)? {
            continue;
        }
        let Some(cur) = cursor(db, requirement, &task_id)? else {
            continue;
        };
        let Some(watermark) = cur.sleep_after_post_id else {
            continue;
        };
        let missed = worker_posts_after(
            db,
            requirement,
            &task_id,
            &task_key,
            &depends_on,
            watermark,
            WorkerFeed::Sleep {
                wait_for: &cur.sleep_wait_for,
                delivered: 0,
            },
        )?;
        let Some(trigger_post) = missed.last() else {
            continue;
        };
        match try_wake_task(
            db,
            root,
            &BoardWakeInput {
                requirement: requirement.to_owned(),
                target_task_id: task_id,
                waker_kind: trigger_post.author_kind,
                waker_task_id: trigger_post.author_task_id.clone(),
                waker_key: trigger_post.author_key.clone(),
                rework: false,
            },
            None,
            WakeTrigger::BoardPost(trigger_post.id),
            limits,
        )? {
            TaskWakeResult::Skipped => {}
            TaskWakeResult::Woken(ev) => wake_events.push(ev),
            TaskWakeResult::Tripped(reason) => breaker_trips.push(reason),
        }
    }
    Ok((wake_events, breaker_trips))
}

/// Checks whether all `depends_on` task keys in `requirement` are currently enabled and `artifact_ready`.
///
/// # Errors
/// Returns an error if SQLite queries fail.
pub(crate) fn deps_ready_in_db(
    db: &Connection,
    requirement: &str,
    depends_on: &[String],
) -> Result<bool> {
    let mut stmt = db.prepare_cached(
        "SELECT EXISTS(
             SELECT 1 FROM tasks
             WHERE requirement = ?1 AND enabled = 1 AND plan_key = ?2 AND state = 'artifact_ready'
         )",
    )?;
    for dep in depends_on {
        let ready: bool = stmt.query_row(params![requirement, dep], |r| r.get(0))?;
        if !ready {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Resets any `artifact_ready` downstream tasks of `root_task_id` back to `waiting` when
/// `root_task_id` is woken for pre-candidate rework, preventing stale downstream commits from
/// masking reworked upstream artifacts during candidate synthesis.
///
/// # Errors
/// Returns an error if dependency traversal or SQLite updates fail.
pub(crate) fn invalidate_ready_downstream_tasks(
    db: &Connection,
    requirement: &str,
    root_task_id: &str,
) -> Result<Vec<String>> {
    let mut invalidated = Vec::new();
    for dep in crate::repo::repair_dependencies(db, requirement, &[root_task_id.to_owned()])? {
        if dep["downstream"] != 1 {
            continue;
        }
        let dep_id = crate::state::field(&dep, "id")?;
        let state: Option<String> = db
            .query_row(
                "SELECT state FROM tasks WHERE id = ?1 AND requirement = ?2 AND enabled = 1",
                params![dep_id, requirement],
                |r| r.get(0),
            )
            .optional()?;
        if state.as_deref() != Some("artifact_ready") {
            continue;
        }
        let retained = db.execute(
            "UPDATE tasks SET state = 'waiting', stage = '等待依赖', artifact = NULL, error = NULL
             WHERE id = ?1 AND state = 'artifact_ready' AND fresh_session = 0
               AND EXISTS(SELECT 1 FROM task_runs WHERE attempt = tasks.current_attempt AND provider = 'codex')",
            [dep_id],
        )? == 1;
        if !retained {
            db.execute(
                "UPDATE tasks
                 SET state = 'waiting', stage = '等待依赖', current_attempt = NULL,
                     artifact = NULL, dir = NULL, error = NULL, fresh_session = 1,
                     definition = json_set(definition, '$.reuseAttempt', NULL, '$.reusePaths', json('[]'))
                 WHERE id = ?1 AND state = 'artifact_ready'",
                [dep_id],
            )?;
        }
        clear_sleep_state(db, requirement, dep_id)?;
        invalidated.push(dep_id.to_owned());
    }
    Ok(invalidated)
}

/// Full-role runtime `@mention` router and circuit-breaker escalator mounted on [`State`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RuntimeBoardRouter;

impl BoardEventHook for RuntimeBoardRouter {
    fn on_board_event(&self, st: &Arc<State>, event: BoardEvent) {
        match event {
            BoardEvent::PostCreated { root, post } => {
                if let Err(err) = route_post_created(st, &root, &post) {
                    log::warn!("公告板帖子 #{} 路由失败: {err:#}", post.id);
                }
            }
            BoardEvent::CircuitBreakerTripped {
                root,
                requirement,
                reason,
            } => {
                if let Err(err) = handle_circuit_breaker_tripped(st, &root, &requirement, &reason) {
                    log::warn!("公告板熔断升级处理失败: {err:#}");
                }
            }
            BoardEvent::SleepIntentRecorded {
                root,
                requirement,
                task_id,
                ..
            } => {
                st.watchdog.ensure_started(st);
                let already_sleeping = st
                    .read(|db| {
                        Ok(db
                            .query_row(
                                "SELECT state = 'sleeping' FROM tasks WHERE id = ?1 AND requirement = ?2 AND enabled = 1",
                                params![task_id, requirement],
                                |r| r.get::<_, bool>(0),
                            )
                            .optional()?
                            .unwrap_or(false))
                    })
                    .unwrap_or(false);
                if already_sleeping {
                    crate::repo::watchdog::on_transition(st, &root, &requirement);
                }
            }
            BoardEvent::WakeRecorded { .. }
            | BoardEvent::SleepStateCleared { .. }
            | BoardEvent::SleepIntentAborted { .. } => {}
        }
    }
}

struct RoutePlan {
    session_delivered: bool,
    live_notify_tasks: Vec<String>,
    wake_events: Vec<BoardEvent>,
    breaker_trips: Vec<BoardBreakerReason>,
    need_schedule: bool,
}

impl BoardPost {
    pub(in crate::repo) fn requests_arbitration(&self) -> bool {
        matches!(
            self.author_kind,
            BoardAuthorKind::Worker | BoardAuthorKind::User
        ) && matches!(self.kind, BoardPostKind::Question | BoardPostKind::Blocker)
            && self.mentions.iter().any(|m| is_lead_key(m))
    }
}

fn route_post_created(st: &Arc<State>, root: &str, post: &BoardPost) -> Result<()> {
    let requirement = &post.requirement;
    let mentions_user = post.author_kind != BoardAuthorKind::User
        && post
            .mentions
            .iter()
            .any(|m| m.eq_ignore_ascii_case(USER_KEY));
    let limits = st.board_limits();

    let gate = st.gate("session", requirement);
    let guard = gate.lock().expect("session lock poisoned");
    let plan = st.write(root, |db| -> Result<Option<RoutePlan>> {
        let Some(r) = crate::state::rows(
            db,
            "SELECT root, state FROM sessions WHERE id = ?1",
            [requirement],
        )?
        .pop() else {
            return Ok(None);
        };
        if r["root"].as_str() != Some(root)
            || matches!(
                r["state"].as_str(),
                Some("deleting" | "handed_off" | "handing_off")
            )
        {
            return Ok(None);
        }
        let session_state = r["state"].as_str().unwrap_or("");
        let session_delivered = matches!(
            session_state,
            "delivering" | "delivery_interrupted" | "merged" | "applied"
        );
        if session_delivered {
            return Ok(Some(RoutePlan {
                session_delivered: true,
                live_notify_tasks: Vec::new(),
                wake_events: Vec::new(),
                breaker_trips: Vec::new(),
                need_schedule: false,
            }));
        }

        let Some(routing) = PostRouting::load(db, post)? else {
            return Ok(None);
        };
        let mut live_notify_tasks = Vec::new();
        let mut wake_events = Vec::new();
        let mut breaker_trips = Vec::new();
        let mut need_schedule = false;

        for task in load_active_tasks(db, requirement)? {
            let sleep = match task.state.as_str() {
                "running" | "waiting" => None,
                "sleeping" if session_state == "running" => {
                    let Some(cur) = cursor(db, requirement, &task.id)? else {
                        continue;
                    };
                    if cur.sleep_after_post_id.is_none_or(|id| post.id <= id) {
                        continue;
                    }
                    Some(cur)
                }
                _ => continue,
            };
            let route = routing.worker_route(
                &task.id,
                &task.key,
                &task.depends_on,
                sleep
                    .as_ref()
                    .map_or(&[], |cur| cur.sleep_wait_for.as_slice()),
            );
            match (task.state.as_str(), route) {
                ("running", WorkerRoute::Resume | WorkerRoute::Notify) => {
                    live_notify_tasks.push(task.id);
                }
                ("waiting", WorkerRoute::Resume) if session_state == "running" => {
                    need_schedule = true;
                }
                ("sleeping", WorkerRoute::Resume) => {
                    match try_wake_task(
                        db,
                        root,
                        &BoardWakeInput {
                            requirement: requirement.clone(),
                            target_task_id: task.id,
                            waker_kind: post.author_kind,
                            waker_task_id: post.author_task_id.clone(),
                            waker_key: post.author_key.clone(),
                            rework: false,
                        },
                        Some(&task.depends_on),
                        WakeTrigger::BoardPost(post.id),
                        &limits,
                    )? {
                        TaskWakeResult::Skipped => {}
                        TaskWakeResult::Woken(ev) => {
                            need_schedule = true;
                            wake_events.push(ev);
                        }
                        TaskWakeResult::Tripped(reason) => breaker_trips.push(reason),
                    }
                }
                _ => {}
            }
        }

        Ok(Some(RoutePlan {
            session_delivered: false,
            live_notify_tasks,
            wake_events,
            breaker_trips,
            need_schedule,
        }))
    })?;
    drop(guard);

    let Some(plan) = plan else {
        return Ok(());
    };

    for tid in &plan.live_notify_tasks {
        st.notify(&format!("board_mention:{tid}:{}", post.id));
    }
    if mentions_user {
        st.notify("attention");
        crate::gateway::repo_notice(
            root,
            requirement,
            "公告板有待您关注的消息",
            crate::repo::reply_excerpt(&post.body),
        );
    }
    if post.requests_arbitration()
        && !plan.session_delivered
        && let Err(err) =
            crate::repo::enqueue_board_escalation(st, root, requirement, "mention", Some(post.id))
    {
        log::warn!("@lead 公告板升级触发失败: {err:#}");
    }
    for wake_event in plan.wake_events {
        st.emit_board_event(wake_event);
    }
    for reason in plan.breaker_trips {
        st.emit_board_event(BoardEvent::CircuitBreakerTripped {
            root: root.to_owned(),
            requirement: requirement.clone(),
            reason,
        });
    }
    if plan.need_schedule {
        crate::repo::worker::schedule(st, root, requirement)?;
    }
    if post.kind == BoardPostKind::Blocker
        && post.author_kind == BoardAuthorKind::Worker
        && !plan.session_delivered
    {
        st.watchdog.ensure_started(st);
    }
    Ok(())
}

fn breaker_dedup_key(reason: &BoardBreakerReason) -> String {
    match reason {
        BoardBreakerReason::TaskPostLimit { task_id, .. } => format!("task_post:{task_id}"),
        BoardBreakerReason::SessionPostLimit { .. } => "session_post".to_owned(),
        BoardBreakerReason::WakeLimit { task_id, .. } => format!("wake:{task_id}"),
        BoardBreakerReason::ReworkWakeLimit { task_id, .. } => format!("rework:{task_id}"),
        BoardBreakerReason::PingPongLimit {
            task_id, waker_key, ..
        } => format!("ping_pong:{task_id}:{waker_key}"),
    }
}

fn handle_circuit_breaker_tripped(
    st: &Arc<State>,
    root: &str,
    requirement: &str,
    reason: &BoardBreakerReason,
) -> Result<()> {
    let key = breaker_dedup_key(reason);
    let message = BoardCircuitBreakerError::new(reason.clone()).to_string();
    let gate = st.gate("session", requirement);
    let guard = gate.lock().expect("session lock poisoned");
    let recorded = st.write(root, |db| -> Result<Option<(i64, String)>> {
        let Some(r) = crate::state::rows(
            db,
            "SELECT root, rev, state FROM sessions WHERE id = ?1",
            [requirement],
        )?
        .pop() else {
            return Ok(None);
        };
        if r["root"].as_str() != Some(root)
            || matches!(
                r["state"].as_str(),
                Some("deleting" | "handed_off" | "handing_off" | "merged" | "applied")
            )
        {
            return Ok(None);
        }
        let rev = r["rev"].as_i64().unwrap_or(0);
        let duplicate: bool = db.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM timeline
                 WHERE requirement = ?1 AND task IS NULL
                   AND json_extract(event, '$.kind') = 'board_breaker'
                   AND json_extract(event, '$.rev') = ?2
                   AND json_extract(event, '$.key') = ?3
             )",
            params![requirement, rev, key],
            |row| row.get(0),
        )?;
        if duplicate {
            return Ok(None);
        }
        let post = create_post(
            db,
            &BoardPostInput {
                requirement: requirement.to_owned(),
                rev: Some(rev),
                author_kind: BoardAuthorKind::System,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: BoardPostKind::Blocker,
                body: format!("{message}，已自动升级协调员裁决。"),
                mentions: vec![COORDINATOR_KEY.to_owned()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        crate::repo::log(
            db,
            requirement,
            None,
            None,
            &serde_json::json!({
                "kind": "board_breaker",
                "rev": rev,
                "key": key,
                "postId": post.id,
                "reason": reason,
                "text": message,
            }),
        )?;
        Ok(Some((post.id, message.clone())))
    })?;
    drop(guard);

    if let Some((post_id, text)) = recorded {
        let escalated = crate::repo::enqueue_board_escalation(
            st,
            root,
            requirement,
            "circuit_breaker",
            Some(post_id),
        )
        .unwrap_or(false);
        if !escalated {
            st.notify("attention");
            crate::gateway::repo_notice(
                root,
                requirement,
                "公告板熔断触发，需要人工介入",
                Some(text),
            );
        }
    }
    Ok(())
}

/// Records or aborts sleep intent inside a `State` transaction and dispatches [`BoardEvent`] after commit.
///
/// # Errors
/// Propagates any validation or database error from [`record_sleep_intent`].
pub fn submit_sleep_intent(
    st: &Arc<State>,
    root: &str,
    input: &BoardSleepInput,
) -> Result<BoardSleepOutcome> {
    let outcome = st.write(root, |db| record_sleep_intent(db, input))?;
    match &outcome {
        BoardSleepOutcome::Sleeping { cursor } => {
            st.emit_board_event(BoardEvent::SleepIntentRecorded {
                root: root.to_owned(),
                requirement: input.requirement.clone(),
                task_id: input.task_id.clone(),
                cursor: cursor.clone(),
            });
        }
        BoardSleepOutcome::AbortedNewPosts {
            watermark,
            latest_post_id,
            new_posts,
            ..
        } => {
            st.emit_board_event(BoardEvent::SleepIntentAborted {
                root: root.to_owned(),
                requirement: input.requirement.clone(),
                task_id: input.task_id.clone(),
                watermark: *watermark,
                latest_post_id: *latest_post_id,
                new_post_ids: new_posts.iter().map(|p| p.id).collect(),
            });
        }
    }
    Ok(outcome)
}
