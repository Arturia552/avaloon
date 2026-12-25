//! Board post creation, queries, auto-handoff publishing, and worker context assembly.

use super::{
    attachments::{self, BoardAttachmentData},
    sleep::{advance_read_cursor, cursor},
    types::{
        ALL_MENTION_KEY, BOARD_POST_COLUMNS, BoardAuthorKind, BoardBreakerReason,
        BoardCircuitBreakerError, BoardCircuitLimits, BoardEvent, BoardPost, BoardPostInput,
        BoardPostKind, BoardReadQuery, BoardReadResult, DEFAULT_READ_LIMIT, MAX_POST_BODY_CHARS,
        MAX_READ_LIMIT, WorkerBoardContext, extract_depends_on, load_task_meta, normalize_key,
        normalize_mentions, row_to_post,
    },
};
use crate::{
    repo::capsule::{
        MAX_OBSERVATION_CHARS, ObservationKind, ObservationPriority, ObservationSourceType,
        RecordObservationInput, record_observation,
    },
    state::{State, now},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use std::{collections::HashSet, sync::Arc};

pub(in crate::repo) fn get_post(
    db: &Connection,
    requirement: &str,
    post_id: i64,
) -> Result<Option<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS} FROM board_posts p WHERE p.id = ?1 AND p.requirement = ?2"
    ))?;
    Ok(stmt
        .query_row(params![post_id, requirement], row_to_post)
        .optional()?)
}

pub(in crate::repo) fn post_exists(
    db: &Connection,
    requirement: &str,
    post_id: i64,
) -> Result<bool> {
    Ok(db
        .prepare_cached("SELECT 1 FROM board_posts WHERE id = ?1 AND requirement = ?2")?
        .exists(params![post_id, requirement])?)
}

pub(in crate::repo) fn validate_post_body(body: &str) -> Result<&str> {
    let body = body.trim();
    ensure!(!body.is_empty(), "公告板帖子内容不能为空");
    ensure!(
        body.chars().count() <= MAX_POST_BODY_CHARS,
        "公告板帖子内容超过字数上限 ({MAX_POST_BODY_CHARS})"
    );
    Ok(body)
}

pub(in crate::repo) fn validate_post_ref_ids(
    reply_to: Option<i64>,
    supersedes: Option<i64>,
) -> Result<()> {
    if let Some(reply_to) = reply_to {
        ensure!(reply_to > 0, "无效的 replyTo 帖子编号");
    }
    if let Some(supersedes) = supersedes {
        ensure!(supersedes > 0, "无效的 supersedes 帖子编号");
    }
    Ok(())
}

pub(in crate::repo) fn validate_post_refs_in_db(
    db: &Connection,
    requirement: &str,
    reply_to: Option<i64>,
    supersedes: Option<i64>,
) -> Result<()> {
    if let Some(reply_to) = reply_to {
        ensure!(reply_to > 0, "无效的 replyTo 帖子编号");
        ensure!(
            post_exists(db, requirement, reply_to)?,
            "回复的目标帖子不存在或不属于当前会话"
        );
    }
    if let Some(supersedes) = supersedes {
        ensure!(supersedes > 0, "无效的 supersedes 帖子编号");
        ensure!(
            post_exists(db, requirement, supersedes)?,
            "替代的目标帖子不存在或不属于当前会话"
        );
    }
    Ok(())
}

/// Returns the latest `board_posts.id` in `requirement`, or `0` if the session board is empty.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn latest_post_id(db: &Connection, requirement: &str) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce(max(id), 0) FROM board_posts WHERE requirement = ?1",
        [requirement],
        |r| r.get(0),
    )?)
}

/// Lists every post in `requirement` (including superseded posts) ordered by ascending `id`.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn list_all_posts(db: &Connection, requirement: &str) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS} FROM board_posts p WHERE p.requirement = ?1 ORDER BY p.id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Validates input, normalizes mentions, enforces worker post circuit breakers, and inserts a post.
///
/// # Errors
/// Returns an error if the session/task/references are invalid, validation fails, or a hard post
/// circuit breaker trips (downcastable to [`BoardCircuitBreakerError`]).
pub fn create_post(
    db: &Connection,
    input: &BoardPostInput,
    limits: &BoardCircuitLimits,
) -> Result<BoardPost> {
    create_post_with_attachments(db, input, &[], limits)
}

/// Validates input and attachment snapshots, enforces post circuit breakers, inserts the post,
/// and persists any attached `board-file:<id>` rows atomically within the caller's connection.
///
/// # Errors
/// Returns an error if post or attachment validation fails, a hard post circuit breaker trips
/// (downcastable to [`BoardCircuitBreakerError`]), or SQLite operations fail.
pub fn create_post_with_attachments(
    db: &Connection,
    input: &BoardPostInput,
    files: &[BoardAttachmentData],
    limits: &BoardCircuitLimits,
) -> Result<BoardPost> {
    if !files.is_empty() {
        attachments::validate_attachment_batch(files)?;
    }

    let session_rev: i64 = db
        .query_row(
            "SELECT rev FROM sessions WHERE id = ?1",
            [&input.requirement],
            |r| r.get(0),
        )
        .optional()?
        .context("会话不存在")?;
    let rev = input.rev.unwrap_or(session_rev);
    ensure!(rev >= 0, "无效的会话版本号");

    let (author_task_id, author_key, author_attempt) = match input.author_kind {
        BoardAuthorKind::Worker => {
            let task_id = input
                .author_task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("worker 发帖必须指定 authorTaskId")?
                .to_owned();
            let (plan_key, _state, current_attempt, _def) =
                load_task_meta(db, &input.requirement, &task_id)?;
            let expected_key = normalize_key(&plan_key)?.context("任务标识无效")?;
            let author_key = match normalize_key(&input.author_key)? {
                Some(provided) => {
                    ensure!(
                        provided == expected_key,
                        "worker authorKey ({provided}) 与任务标识 ({expected_key}) 不匹配"
                    );
                    provided
                }
                None => expected_key,
            };
            let attempt = input
                .author_attempt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or(current_attempt);
            (Some(task_id), author_key, attempt)
        }
        BoardAuthorKind::Coordinator | BoardAuthorKind::User | BoardAuthorKind::System => {
            ensure!(
                input
                    .author_task_id
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty),
                "非 worker 发帖不能指定 authorTaskId"
            );
            let author_key = match normalize_key(&input.author_key)? {
                Some(provided) => provided,
                None => input.author_kind.default_key().to_owned(),
            };
            let attempt = input
                .author_attempt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            (None, author_key, attempt)
        }
    };

    let body = validate_post_body(&input.body)?;
    let mentions = normalize_mentions(&input.mentions, Some(&author_key))?;
    validate_post_refs_in_db(db, &input.requirement, input.reply_to, input.supersedes)?;

    if input.author_kind == BoardAuthorKind::Worker {
        let task_id = author_task_id
            .as_deref()
            .expect("worker posts always carry author_task_id");
        let task_posts: i64 = db.query_row(
            "SELECT count(*) FROM board_posts WHERE requirement = ?1 AND author_task_id = ?2",
            params![&input.requirement, task_id],
            |r| r.get(0),
        )?;
        if task_posts >= i64::from(limits.max_posts_per_task) {
            return Err(
                BoardCircuitBreakerError::new(BoardBreakerReason::TaskPostLimit {
                    task_id: task_id.to_owned(),
                    author_key,
                    count: u32::try_from(task_posts).unwrap_or(u32::MAX),
                    limit: limits.max_posts_per_task,
                })
                .into(),
            );
        }
        let session_posts: i64 = db.query_row(
            "SELECT count(*) FROM board_posts WHERE requirement = ?1",
            [&input.requirement],
            |r| r.get(0),
        )?;
        if session_posts >= i64::from(limits.max_posts_per_session) {
            return Err(
                BoardCircuitBreakerError::new(BoardBreakerReason::SessionPostLimit {
                    count: u32::try_from(session_posts).unwrap_or(u32::MAX),
                    limit: limits.max_posts_per_session,
                })
                .into(),
            );
        }
    }

    let created_at = now();
    let mentions_json = serde_json::to_string(&mentions)?;
    let pinned_int = i64::from(input.pinned);
    let id: i64 = db.query_row(
        "INSERT INTO board_posts(
            requirement, rev, author_kind, author_task_id, author_key, author_attempt,
            kind, body, mentions, reply_to, supersedes, pinned, created_at, attachments
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, '[]')
         RETURNING id",
        params![
            &input.requirement,
            rev,
            input.author_kind.as_str(),
            author_task_id.as_deref(),
            &author_key,
            author_attempt.as_deref(),
            input.kind.as_str(),
            body,
            mentions_json,
            input.reply_to,
            input.supersedes,
            pinned_int,
            created_at,
        ],
        |r| r.get(0),
    )?;

    let saved_attachments = if files.is_empty() {
        Vec::new()
    } else {
        attachments::save_post_attachments(db, id, files)?
    };

    let post = BoardPost {
        id,
        requirement: input.requirement.clone(),
        rev,
        author_kind: input.author_kind,
        author_task_id,
        author_key,
        author_attempt,
        kind: input.kind,
        body: body.to_owned(),
        mentions,
        reply_to: input.reply_to,
        supersedes: input.supersedes,
        pinned: input.pinned,
        created_at,
        attachments: saved_attachments,
    };
    record_board_post_observation(db, &post);
    Ok(post)
}

fn bounded_body_excerpt(body: &str) -> &str {
    let trimmed = body.trim();
    match trimmed.char_indices().nth(MAX_OBSERVATION_CHARS) {
        Some((idx, _)) => &trimmed[..idx],
        None => trimmed,
    }
}

fn record_board_post_observation(db: &Connection, post: &BoardPost) {
    if let Some(superseded_id) = post.supersedes
        && let Err(err) = db.execute(
            "DELETE FROM session_observations
             WHERE requirement = ?1
               AND source_type = 'board_post'
               AND source_ref = ?2
               AND superseded_by_capsule_version IS NULL",
            params![&post.requirement, format!("post:{superseded_id}")],
        )
    {
        log::warn!(
            "清理被替代公告板观察条目失败 (session={}, post={}, supersedes={}): {err:#}",
            post.requirement,
            post.id,
            superseded_id
        );
    }

    let (kind, priority) = match post.kind {
        BoardPostKind::Contract => (ObservationKind::Constraint, ObservationPriority::High),
        BoardPostKind::Decision => (ObservationKind::Decision, ObservationPriority::High),
        BoardPostKind::Handoff => (
            ObservationKind::Progress,
            if post.pinned {
                ObservationPriority::High
            } else {
                ObservationPriority::Normal
            },
        ),
        BoardPostKind::Blocker => (ObservationKind::Pitfall, ObservationPriority::High),
        BoardPostKind::Question
        | BoardPostKind::Answer
        | BoardPostKind::Request
        | BoardPostKind::Status
        | BoardPostKind::Notice => return,
    };

    let excerpt = bounded_body_excerpt(&post.body);
    if excerpt.is_empty() {
        return;
    }

    if post.kind == BoardPostKind::Handoff
        && let (Some(task_id), Some(attempt)) = (
            post.author_task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            post.author_attempt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        )
        && let Err(err) = db.execute(
            "DELETE FROM session_observations
             WHERE requirement = ?1
               AND source_type = 'task'
               AND source_ref = ?2
               AND superseded_by_capsule_version IS NULL",
            params![&post.requirement, format!("task:{task_id}:{attempt}:summary")],
        )
    {
        log::warn!(
            "清理同任务摘要观察条目失败 (session={}, post={}, task={}, attempt={}): {err:#}",
            post.requirement,
            post.id,
            task_id,
            attempt
        );
    }

    let input = RecordObservationInput {
        kind,
        priority,
        source_type: ObservationSourceType::BoardPost,
        source_ref: Some(format!("post:{}", post.id)),
        content: format!("[board#{} {}] {excerpt}", post.id, post.author_key),
    };
    if let Err(err) = record_observation(db, &post.requirement, &input) {
        log::warn!(
            "记录公告板观察条目失败 (session={}, post={}): {err:#}",
            post.requirement,
            post.id
        );
    }
}

/// Queries posts from `requirement` with optional cursor incremental reading and filters.
///
/// # Errors
/// Returns an error if query parameters are invalid or SQLite access fails.
pub fn read_posts(
    db: &Connection,
    requirement: &str,
    query: &BoardReadQuery,
) -> Result<BoardReadResult> {
    let cursor_task_id = query
        .cursor_task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    ensure!(
        !query.advance_cursor || cursor_task_id.is_some(),
        "更新公告板读游标需要指定 cursorTaskId"
    );

    let existing_cursor_id = match cursor_task_id {
        Some(task_id) => cursor(db, requirement, task_id)?.map(|c| c.last_read_post_id),
        None => None,
    };
    let effective_after_id = match query.after_id {
        Some(id) => {
            ensure!(id >= 0, "无效的 afterId");
            Some(id)
        }
        None => existing_cursor_id,
    };

    let limit = query
        .limit
        .unwrap_or(DEFAULT_READ_LIMIT)
        .clamp(1, MAX_READ_LIMIT);

    let mut sql = format!("SELECT {BOARD_POST_COLUMNS} FROM board_posts p WHERE p.requirement = ?");
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(requirement.to_owned())];

    if let Some(after_id) = effective_after_id {
        sql.push_str(" AND p.id > ?");
        values.push(SqlValue::Integer(after_id));
    }

    if !query.kinds.is_empty() {
        let mut unique_kinds = Vec::with_capacity(query.kinds.len());
        for &kind in &query.kinds {
            if !unique_kinds.contains(&kind) {
                unique_kinds.push(kind);
            }
        }
        sql.push_str(" AND p.kind IN (");
        for (idx, kind) in unique_kinds.iter().enumerate() {
            if idx > 0 {
                sql.push(',');
            }
            sql.push('?');
            values.push(SqlValue::Text(kind.as_str().to_owned()));
        }
        sql.push(')');
    }

    if let Some(raw_author) = query.author_key.as_deref()
        && let Some(author_key) = normalize_key(raw_author)?
    {
        sql.push_str(" AND p.author_key = ?");
        values.push(SqlValue::Text(author_key));
    }

    if let Some(raw_mention) = query.mention.as_deref()
        && let Some(mention) = normalize_key(raw_mention)?
    {
        sql.push_str(" AND EXISTS(SELECT 1 FROM json_each(p.mentions) m WHERE m.value = ?)");
        values.push(SqlValue::Text(mention));
    }

    if let Some(reply_to) = query.reply_to {
        ensure!(reply_to > 0, "无效的 replyTo");
        sql.push_str(" AND p.reply_to = ?");
        values.push(SqlValue::Integer(reply_to));
    }

    if query.pinned_only {
        sql.push_str(" AND p.pinned = 1");
    }

    if !query.include_superseded {
        sql.push_str(
            " AND NOT EXISTS(SELECT 1 FROM board_posts newer \
              WHERE newer.requirement = p.requirement AND newer.supersedes = p.id)",
        );
    }

    sql.push_str(" ORDER BY p.id ASC LIMIT ?");
    values.push(SqlValue::Integer((limit + 1) as i64));

    let mut stmt = db.prepare(&sql)?;
    let mut posts = stmt
        .query_map(params_from_iter(values), row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let has_more = posts.len() > limit;
    if has_more {
        posts.truncate(limit);
    }

    let latest = latest_post_id(db, requirement)?;
    let cursor_post_id = if let Some(task_id) = cursor_task_id {
        if query.advance_cursor {
            let target_id = posts
                .last()
                .map(|p| p.id)
                .unwrap_or_else(|| effective_after_id.unwrap_or(0));
            Some(advance_read_cursor(db, requirement, task_id, target_id)?)
        } else {
            Some(existing_cursor_id.unwrap_or(0))
        }
    } else {
        None
    };

    Ok(BoardReadResult {
        posts,
        latest_post_id: latest,
        cursor_post_id,
        has_more,
    })
}

/// Returns all non-superseded `contract` posts in `requirement`, ordered chronologically.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn active_contracts(db: &Connection, requirement: &str) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?1
           AND p.kind = 'contract'
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
         ORDER BY p.id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn active_pinned_posts(db: &Connection, requirement: &str) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?1
           AND p.pinned = 1
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
         ORDER BY p.id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn active_upstream_handoffs(
    db: &Connection,
    requirement: &str,
    depends_on: &[String],
) -> Result<Vec<BoardPost>> {
    if depends_on.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?
           AND p.kind = 'handoff'
           AND p.author_key IN ("
    );
    let mut values = Vec::with_capacity(depends_on.len() + 1);
    values.push(SqlValue::Text(requirement.to_owned()));
    for (idx, dep) in depends_on.iter().enumerate() {
        if idx > 0 {
            sql.push(',');
        }
        sql.push('?');
        values.push(SqlValue::Text(dep.clone()));
    }
    sql.push_str(
        ")
           AND (
               p.author_task_id IS NULL
               OR EXISTS(
                   SELECT 1 FROM tasks t
                   WHERE t.id = p.author_task_id
                     AND t.requirement = p.requirement
                     AND t.enabled = 1
               )
           )
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
         ORDER BY p.id ASC",
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(values), row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// Shared with sleep checks. ?3 is the task ID, ?4 its key and ?5 the broadcast key.
pub(super) const LIVE_MENTION_SQL: &str = "(
    EXISTS(SELECT 1 FROM json_each(p.mentions) m WHERE m.value IN (?4,?5))
    OR (json_array_length(p.mentions)=0 AND p.reply_to IS NULL
        AND (p.pinned=1 OR p.kind IN ('contract','decision')))
    OR EXISTS(SELECT 1 FROM board_posts parent
              WHERE parent.id=p.reply_to AND parent.requirement=p.requirement
                AND (parent.author_task_id=?3 OR parent.author_key=?4))
)";

pub(crate) fn live_mentions_after(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    task_key: &str,
    after_post_id: i64,
) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?1
           AND p.id > ?2
           AND p.id > coalesce((SELECT max(last_read_post_id,last_delivered_post_id) FROM board_cursors
                                WHERE requirement=?1 AND task_id=?3),0)
           AND (p.author_task_id IS NULL OR p.author_task_id != ?3)
           AND p.author_key != ?4
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
           AND {LIVE_MENTION_SQL}
         ORDER BY p.id ASC"
    ))?;
    let rows = stmt
        .query_map(
            params![
                requirement,
                after_post_id,
                task_id,
                task_key,
                ALL_MENTION_KEY
            ],
            row_to_post,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

impl WorkerBoardContext {
    /// Returns the IDs of posts rendered in the upper `active_contracts`, `pinned_posts`,
    /// and `upstream_handoffs` sections under `budget_mode`.
    #[must_use]
    pub(crate) fn displayed_upper_post_ids(
        &self,
        budget_mode: crate::prompts::WorkerBudgetMode,
    ) -> HashSet<i64> {
        crate::prompts::worker_board_upper_post_ids(self, budget_mode)
    }
}

pub(crate) fn delivery_batch(posts: &mut Vec<BoardPost>, upper_post_ids: &HashSet<i64>) {
    // The formatter takes the newest posts first. Only acknowledge a contiguous prefix.
    let mut budget = crate::prompts::WORKER_BOARD_MENTIONS_CHARS;
    for (i, post) in posts.iter().enumerate() {
        let cost = crate::prompts::worker_board_mention_cost(
            post,
            crate::prompts::BOARD_POST_ITEM_MAX_CHARS,
            upper_post_ids,
        );
        if cost > budget {
            posts.truncate(i);
            break;
        }
        budget -= cost;
    }
}

pub(crate) fn pending_important(db: &Connection, requirement: &str, task_id: &str) -> Result<bool> {
    let (key, _, _, _) = load_task_meta(db, requirement, task_id)?;
    let key = normalize_key(&key)?.context("任务标识无效")?;
    Ok(live_mentions_after(db, requirement, task_id, &key, 0)?
        .iter()
        .any(|p| p.pinned || !matches!(p.kind, BoardPostKind::Notice | BoardPostKind::Status)))
}

/// Assembles active contracts, pinned posts, upstream dependency handoffs, and unread mentions for a task.
///
/// # Errors
/// Returns an error if the task does not exist in `requirement` or SQLite queries fail.
pub fn worker_board_context(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<WorkerBoardContext> {
    let (plan_key, _state, _attempt, definition) = load_task_meta(db, requirement, task_id)?;
    let task_key = normalize_key(&plan_key)?.context("任务标识无效")?;
    let depends_on = extract_depends_on(&definition);
    let task_cursor = cursor(db, requirement, task_id)?;
    let last_read = task_cursor.as_ref().map_or(0, |c| c.last_read_post_id);
    let latest = latest_post_id(db, requirement)?;

    let contracts = active_contracts(db, requirement)?;
    let pinned = active_pinned_posts(db, requirement)?;
    let handoffs = active_upstream_handoffs(db, requirement, &depends_on)?;
    let unread = live_mentions_after(db, requirement, task_id, &task_key, last_read)?;

    Ok(WorkerBoardContext {
        requirement: requirement.to_owned(),
        task_id: task_id.to_owned(),
        task_key,
        depends_on,
        latest_post_id: latest,
        cursor: task_cursor,
        active_contracts: contracts,
        pinned_posts: pinned,
        upstream_handoffs: handoffs,
        unread_mentions: unread,
    })
}

/// Acknowledge only the filtered delivery stream. A board read may still need earlier posts.
///
/// # Errors
/// Returns an error if SQLite upsert fails.
pub(crate) fn mark_live_mentions_delivered(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    attempt: &str,
    post_id: i64,
) -> Result<()> {
    if post_id == 0 || !db.prepare_cached(
        "SELECT 1 FROM tasks WHERE requirement=? AND id=? AND current_attempt=? AND enabled=1 AND state='running'"
    )?.exists(params![requirement, task_id, attempt])? {
        return Ok(());
    }
    let updated_at = now();
    db.execute(
        "INSERT INTO board_cursors(requirement, task_id, last_delivered_post_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             last_delivered_post_id = max(board_cursors.last_delivered_post_id, excluded.last_delivered_post_id),
             sleep_after_post_id = CASE
                 WHEN board_cursors.sleep_after_post_id IS NOT NULL
                      AND board_cursors.sleep_after_post_id < excluded.last_delivered_post_id
                 THEN NULL
                 ELSE board_cursors.sleep_after_post_id
             END,
             sleep_reason = CASE
                 WHEN board_cursors.sleep_after_post_id IS NOT NULL
                      AND board_cursors.sleep_after_post_id < excluded.last_delivered_post_id
                 THEN NULL
                 ELSE board_cursors.sleep_reason
             END,
             sleep_wait_for = CASE
                 WHEN board_cursors.sleep_after_post_id IS NOT NULL
                      AND board_cursors.sleep_after_post_id < excluded.last_delivered_post_id
                 THEN '[]'
                 ELSE board_cursors.sleep_wait_for
             END,
             updated_at = excluded.updated_at
         WHERE board_cursors.last_delivered_post_id < excluded.last_delivered_post_id",
        params![requirement, task_id, post_id, updated_at],
    )?;
    Ok(())
}

/// Returns whether `(requirement, task_id, attempt)` already published a `handoff` post.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub(crate) fn has_attempt_handoff_post(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    attempt: &str,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM board_posts
             WHERE requirement = ?1
               AND author_task_id = ?2
               AND author_attempt = ?3
               AND kind = 'handoff'
         )",
        params![requirement, task_id, attempt],
        |r| r.get(0),
    )?)
}

fn latest_active_task_handoff_id(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT p.id FROM board_posts p
             WHERE p.requirement = ?1
               AND p.author_task_id = ?2
               AND p.kind = 'handoff'
               AND NOT EXISTS(
                   SELECT 1 FROM board_posts newer
                   WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
               )
             ORDER BY p.id DESC LIMIT 1",
            params![requirement, task_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Publishes an automatic completion `handoff` post on behalf of a worker attempt when the worker
/// did not publish one itself, superseding any earlier active handoff from the same task.
/// Bypasses worker post circuit-breaker counts so completed work is never dropped.
///
/// # Errors
/// Returns an error if the task/session does not exist or SQLite insert fails.
pub(crate) fn create_auto_handoff_post(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    attempt: &str,
    body: String,
) -> Result<BoardPost> {
    let supersedes = latest_active_task_handoff_id(db, requirement, task_id)?;
    let unlimited = BoardCircuitLimits {
        max_posts_per_task: u32::MAX,
        max_posts_per_session: u32::MAX,
        ..BoardCircuitLimits::default()
    };
    create_post(
        db,
        &BoardPostInput {
            requirement: requirement.to_owned(),
            rev: None,
            author_kind: BoardAuthorKind::Worker,
            author_task_id: Some(task_id.to_owned()),
            author_key: String::new(),
            author_attempt: Some(attempt.to_owned()),
            kind: BoardPostKind::Handoff,
            body,
            mentions: Vec::new(),
            reply_to: None,
            supersedes,
            pinned: false,
        },
        &unlimited,
    )
}

/// Writes a board post inside a `State` transaction and dispatches [`BoardEvent`] after commit.
///
/// # Errors
/// Propagates any validation, database, or [`BoardCircuitBreakerError`] from [`create_post`].
pub fn publish_post(
    st: &Arc<State>,
    root: &str,
    input: &BoardPostInput,
    limits: &BoardCircuitLimits,
) -> Result<BoardPost> {
    publish_post_with_attachments(st, root, input, &[], limits)
}

/// Writes a board post with attachments inside a `State` transaction and dispatches [`BoardEvent`] after commit.
///
/// # Errors
/// Propagates any validation, database, or [`BoardCircuitBreakerError`] from [`create_post_with_attachments`].
pub fn publish_post_with_attachments(
    st: &Arc<State>,
    root: &str,
    input: &BoardPostInput,
    files: &[BoardAttachmentData],
    limits: &BoardCircuitLimits,
) -> Result<BoardPost> {
    match st.write(root, |db| {
        create_post_with_attachments(db, input, files, limits)
    }) {
        Ok(post) => {
            st.emit_board_event(BoardEvent::PostCreated {
                root: root.to_owned(),
                post: post.clone(),
            });
            Ok(post)
        }
        Err(err) => {
            if let Some(breaker) = err.downcast_ref::<BoardCircuitBreakerError>() {
                st.emit_board_event(BoardEvent::CircuitBreakerTripped {
                    root: root.to_owned(),
                    requirement: input.requirement.clone(),
                    reason: breaker.reason.clone(),
                });
            }
            Err(err)
        }
    }
}

#[cfg(test)]
mod observation_tests {
    use super::*;
    use crate::repo::capsule::load_active_observations;

    fn setup_db() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../schema.sql"))?;
        db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s1', '/repo', '公告板观察钩子测试', 'running', 1, 'main', 'base1')",
            [],
        )?;
        Ok(db)
    }

    fn post_input(kind: BoardPostKind, body: &str, supersedes: Option<i64>, pinned: bool) -> BoardPostInput {
        BoardPostInput {
            requirement: "s1".into(),
            rev: Some(1),
            author_kind: BoardAuthorKind::Coordinator,
            author_task_id: None,
            author_key: "coordinator".into(),
            author_attempt: None,
            kind,
            body: body.into(),
            mentions: Vec::new(),
            reply_to: None,
            supersedes,
            pinned,
        }
    }

    #[test]
    fn board_post_hook_records_high_signal_kinds_dedups_and_clears_superseded() -> Result<()> {
        let db = setup_db()?;
        let limits = BoardCircuitLimits::default();

        // Non-high-signal kinds do not pollute session_observations.
        for kind in [
            BoardPostKind::Question,
            BoardPostKind::Answer,
            BoardPostKind::Request,
            BoardPostKind::Status,
            BoardPostKind::Notice,
        ] {
            create_post(&db, &post_input(kind, "低信号帖", None, false), &limits)?;
        }
        assert!(load_active_observations(&db, "s1")?.is_empty());

        let c1 = create_post(
            &db,
            &post_input(BoardPostKind::Contract, "契约 v1", None, true),
            &limits,
        )?;
        let d1 = create_post(
            &db,
            &post_input(BoardPostKind::Decision, "裁决：统一使用 camelCase", None, false),
            &limits,
        )?;
        let h1 = create_post(
            &db,
            &post_input(BoardPostKind::Handoff, "交接：接口已完成", None, false),
            &limits,
        )?;
        let b1 = create_post(
            &db,
            &post_input(BoardPostKind::Blocker, "阻塞：缺少迁移脚本", None, false),
            &limits,
        )?;

        let active = load_active_observations(&db, "s1")?;
        assert_eq!(active.len(), 4);
        assert_eq!(active[0].kind, ObservationKind::Constraint);
        assert_eq!(active[0].priority, ObservationPriority::High);
        assert_eq!(active[0].source_type, ObservationSourceType::BoardPost);
        assert_eq!(active[0].source_ref.as_deref(), Some(format!("post:{}", c1.id).as_str()));
        assert!(active[0].content.contains(&format!("[board#{} coordinator]", c1.id)));

        assert_eq!(active[1].kind, ObservationKind::Decision);
        assert_eq!(active[1].priority, ObservationPriority::High);
        assert_eq!(active[1].source_ref.as_deref(), Some(format!("post:{}", d1.id).as_str()));

        assert_eq!(active[2].kind, ObservationKind::Progress);
        assert_eq!(active[2].priority, ObservationPriority::Normal);
        assert_eq!(active[2].source_ref.as_deref(), Some(format!("post:{}", h1.id).as_str()));

        assert_eq!(active[3].kind, ObservationKind::Pitfall);
        assert_eq!(active[3].priority, ObservationPriority::High);
        assert_eq!(active[3].source_ref.as_deref(), Some(format!("post:{}", b1.id).as_str()));

        // Re-invoking the hook for the same post is idempotent.
        record_board_post_observation(&db, &c1);
        record_board_post_observation(&db, &b1);
        assert_eq!(load_active_observations(&db, "s1")?.len(), 4);

        // Superseding c1 replaces its active observation with c2.
        let c2 = create_post(
            &db,
            &post_input(BoardPostKind::Contract, "契约 v2", Some(c1.id), true),
            &limits,
        )?;
        let after = load_active_observations(&db, "s1")?;
        assert_eq!(after.len(), 4);
        assert!(
            after
                .iter()
                .all(|obs| obs.source_ref.as_deref() != Some(format!("post:{}", c1.id).as_str()))
        );
        assert!(
            after
                .iter()
                .any(|obs| obs.source_ref.as_deref() == Some(format!("post:{}", c2.id).as_str())
                    && obs.content.contains("契约 v2"))
        );
        Ok(())
    }

    #[test]
    fn board_post_hook_failure_logs_without_blocking_post_creation() -> Result<()> {
        let db = setup_db()?;
        db.execute_batch(
            "CREATE TRIGGER fail_obs_insert BEFORE INSERT ON session_observations
             BEGIN
                 SELECT RAISE(ABORT, 'simulated observation write failure');
             END;",
        )?;
        let post = create_post(
            &db,
            &post_input(BoardPostKind::Contract, "即使观察失败仍须成功发帖", None, true),
            &BoardCircuitLimits::default(),
        )?;
        assert_eq!(post.body, "即使观察失败仍须成功发帖");
        assert!(load_active_observations(&db, "s1")?.is_empty());
        assert_eq!(list_all_posts(&db, "s1")?.len(), 1);
        Ok(())
    }

    #[test]
    fn handoff_post_clears_matching_active_task_summary_observation_only() -> Result<()> {
        use crate::repo::capsule::load_all_observations;

        let db = setup_db()?;
        let limits = BoardCircuitLimits::default();
        db.execute(
            "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, current_attempt)
             VALUES('t-api', 's1', 'api', '{\"title\":\"后端接口\"}', 0, 'running', 'att-1'),
                   ('t-ui', 's1', 'ui', '{\"title\":\"前端界面\"}', 1, 'running', 'att-1')",
            [],
        )?;

        // Seed active task summary/error observations plus a superseded historical summary row.
        record_observation(
            &db,
            "s1",
            &RecordObservationInput {
                kind: ObservationKind::Progress,
                priority: ObservationPriority::Normal,
                source_type: ObservationSourceType::Task,
                source_ref: Some("task:t-api:att-1:summary".into()),
                content: "任务 api 完成摘要：初版摘要".into(),
            },
        )?;
        record_observation(
            &db,
            "s1",
            &RecordObservationInput {
                kind: ObservationKind::Pitfall,
                priority: ObservationPriority::High,
                source_type: ObservationSourceType::Task,
                source_ref: Some("task:t-api:att-1:error".into()),
                content: "任务 api 曾遇阻塞".into(),
            },
        )?;
        record_observation(
            &db,
            "s1",
            &RecordObservationInput {
                kind: ObservationKind::Progress,
                priority: ObservationPriority::Normal,
                source_type: ObservationSourceType::Task,
                source_ref: Some("task:t-api:att-0:summary".into()),
                content: "上一轮 attempt 摘要".into(),
            },
        )?;
        record_observation(
            &db,
            "s1",
            &RecordObservationInput {
                kind: ObservationKind::Progress,
                priority: ObservationPriority::Normal,
                source_type: ObservationSourceType::Task,
                source_ref: Some("task:t-ui:att-1:summary".into()),
                content: "其他任务摘要".into(),
            },
        )?;
        db.execute(
            "INSERT INTO session_observations(
                requirement, kind, priority, source_type, source_ref, content,
                superseded_by_capsule_version, created_at
             ) VALUES('s1', 'progress', 'normal', 'task', 'task:t-api:att-1:summary', '已归档历史摘要', 1, 10)",
            [],
        )?;

        // Non-handoff post from the same task/attempt must NOT delete task:t-api:att-1:summary.
        create_post(
            &db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(1),
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("t-api".into()),
                author_key: "api".into(),
                author_attempt: Some("att-1".into()),
                kind: BoardPostKind::Blocker,
                body: "遇到临时阻塞".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        assert!(
            load_active_observations(&db, "s1")?
                .iter()
                .any(|o| o.source_ref.as_deref() == Some("task:t-api:att-1:summary"))
        );

        // Handoff post from (t-api, att-1) clears only active task:t-api:att-1:summary and records post:{id}.
        let handoff = create_post(
            &db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(1),
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("t-api".into()),
                author_key: "api".into(),
                author_attempt: Some("att-1".into()),
                kind: BoardPostKind::Handoff,
                body: "接口已交付".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;

        let active = load_active_observations(&db, "s1")?;
        assert!(
            active
                .iter()
                .all(|o| o.source_ref.as_deref() != Some("task:t-api:att-1:summary")),
            "matching active task summary observation must be cleared on handoff"
        );
        assert!(
            active
                .iter()
                .any(|o| o.source_type == ObservationSourceType::BoardPost
                    && o.source_ref.as_deref() == Some(format!("post:{}", handoff.id).as_str())
                    && o.kind == ObservationKind::Progress)
        );
        // Unrelated active observations stay untouched.
        for kept_ref in [
            "task:t-api:att-1:error",
            "task:t-api:att-0:summary",
            "task:t-ui:att-1:summary",
        ] {
            assert!(
                active.iter().any(|o| o.source_ref.as_deref() == Some(kept_ref)),
                "unrelated observation {kept_ref} must remain active"
            );
        }
        // Historical superseded observation row is never deleted.
        assert!(
            load_all_observations(&db, "s1")?.iter().any(|o| {
                o.source_ref.as_deref() == Some("task:t-api:att-1:summary")
                    && o.superseded_by_capsule_version == Some(1)
            })
        );
        Ok(())
    }
}
