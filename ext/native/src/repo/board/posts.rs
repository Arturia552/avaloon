//! Board post creation, queries, auto-handoff publishing, and worker context assembly.

use super::{
    attachments::{self, BoardAttachmentData},
    sleep::{advance_read_cursor, cursor},
    types::{
        ALL_MENTION_KEY, BOARD_POST_COLUMNS, BoardAuthorKind, BoardBreakerReason,
        BoardCircuitBreakerError, BoardCircuitLimits, BoardCursor, BoardEvent, BoardPost,
        BoardPostInput, BoardPostKind, BoardReadQuery, BoardReadResult, DEFAULT_READ_LIMIT,
        MAX_POST_BODY_CHARS, MAX_READ_LIMIT, WorkerBoardContext, extract_depends_on, is_lead_key,
        load_task_meta, normalize_key, normalize_mentions, row_to_post,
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
        let worker_blocker: bool = db
            .prepare_cached(
                "SELECT kind = 'blocker' AND author_kind = 'worker'
                 FROM board_posts WHERE id = ?1 AND requirement = ?2",
            )?
            .query_row(params![supersedes, requirement], |row| row.get(0))
            .optional()?
            .context("替代的目标帖子不存在或不属于当前会话")?;
        ensure!(
            !worker_blocker,
            "仅原报告任务可通过 resolveBlocker 关闭 worker 阻塞"
        );
    }
    Ok(())
}

pub(in crate::repo) const ACTIVE_WORKER_BLOCKER_SQL: &str = "
    p.kind = 'blocker' AND p.author_kind = 'worker'
    AND EXISTS(
        SELECT 1 FROM tasks t
        WHERE t.requirement = p.requirement AND t.id = p.author_task_id
          AND t.enabled = 1 AND t.state != 'artifact_ready'
    )
    AND NOT EXISTS(
        SELECT 1 FROM board_posts newer
        WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
    )";

pub(crate) fn active_worker_blockers(db: &Connection, requirement: &str) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS} FROM board_posts p
         WHERE p.requirement = ?1 AND {ACTIVE_WORKER_BLOCKER_SQL}
         ORDER BY p.id ASC"
    ))?;
    Ok(stmt
        .query_map([requirement], row_to_post)?
        .collect::<rusqlite::Result<_>>()?)
}

fn validate_blocker_resolution(
    db: &Connection,
    input: &BoardPostInput,
    task_id: Option<&str>,
    id: i64,
) -> Result<()> {
    ensure!(id > 0, "无效的 resolveBlocker 帖子编号");
    ensure!(
        input.author_kind == BoardAuthorKind::Worker && input.kind == BoardPostKind::Status,
        "resolveBlocker 仅适用于 worker 的 status 帖"
    );
    ensure!(
        input.reply_to.is_none_or(|target| target == id)
            && input.supersedes.is_none_or(|target| target == id),
        "replyTo 和 supersedes 必须与 resolveBlocker 指向同一原帖"
    );
    let mut stmt = db.prepare_cached(&format!(
        "SELECT 1 FROM board_posts p
         WHERE p.requirement = ?1 AND p.id = ?2 AND p.author_task_id = ?3
           AND {ACTIVE_WORKER_BLOCKER_SQL}"
    ))?;
    ensure!(
        stmt.exists(params![input.requirement, id, task_id])?,
        "resolveBlocker 只能关闭当前会话中本任务报告且仍有效的阻塞"
    );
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
    create_post_with_attachments(db, input, &[], None, limits)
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
    resolve_blocker: Option<i64>,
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
    let (reply_to, supersedes) = if let Some(id) = resolve_blocker {
        validate_blocker_resolution(db, input, author_task_id.as_deref(), id)?;
        (Some(id), Some(id))
    } else {
        validate_post_refs_in_db(db, &input.requirement, input.reply_to, input.supersedes)?;
        (input.reply_to, input.supersedes)
    };

    if input.author_kind == BoardAuthorKind::Worker && resolve_blocker.is_none() {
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
            reply_to,
            supersedes,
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
        reply_to,
        supersedes,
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
    if let Some(superseded_id) = post.supersedes {
        if let Err(err) = db.execute(
            "DELETE FROM session_observations
             WHERE requirement = ?1
               AND source_type = 'board_post'
               AND source_ref = ?2
               AND superseded_by_capsule_version IS NULL",
            params![&post.requirement, format!("post:{superseded_id}")],
        ) {
            log::warn!(
                "清理被替代公告板观察条目失败 (session={}, post={}, supersedes={}): {err:#}",
                post.requirement,
                post.id,
                superseded_id
            );
        }
        if let Err(err) =
            crate::repo::capsule::prune_superseded_from_persisted_capsule(db, &post.requirement)
        {
            log::warn!(
                "清理胶囊中被替代公告板约束失败 (session={}, post={}, supersedes={}): {err:#}",
                post.requirement,
                post.id,
                superseded_id
            );
        }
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

pub(in crate::repo) fn recent_coordinator_posts(
    db: &Connection,
    requirement: &str,
    exclude_post_id: Option<i64>,
    limit: i64,
) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS} FROM board_posts p
         WHERE p.requirement = ?1 AND p.id IS NOT ?2
           AND p.kind NOT IN ('contract', 'blocker')
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
         ORDER BY p.id DESC LIMIT ?3"
    ))?;
    let mut posts = stmt
        .query_map(params![requirement, exclude_post_id, limit], row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    posts.reverse();
    Ok(posts)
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerRoute {
    Ignore,
    Notify,
    Resume,
}

pub(super) struct PostRouting {
    post: BoardPost,
    parent_task: Option<String>,
    parent_key: Option<String>,
    active_parent_kind: Option<String>,
    active_handoff: bool,
}

impl PostRouting {
    fn select() -> String {
        format!(
            "SELECT {BOARD_POST_COLUMNS}, parent.author_task_id AS parent_task,
                    parent.author_key AS parent_key,
                    CASE WHEN parent.id IS NOT NULL AND NOT EXISTS(
                        SELECT 1 FROM board_posts replacement
                        WHERE replacement.requirement=p.requirement AND replacement.supersedes=parent.id
                    ) THEN parent.kind END AS active_parent_kind,
                    (author.enabled IS 1) AS active_handoff
             FROM board_posts p
             LEFT JOIN board_posts parent ON parent.id=p.reply_to AND parent.requirement=p.requirement
             LEFT JOIN tasks author ON p.kind='handoff' AND author.id=p.author_task_id
                                   AND author.requirement=p.requirement
             WHERE p.requirement=?1 AND NOT EXISTS(
                 SELECT 1 FROM board_posts newer
                 WHERE newer.requirement=p.requirement AND newer.supersedes=p.id
             )"
        )
    }

    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            post: row_to_post(row)?,
            parent_task: row.get("parent_task")?,
            parent_key: row.get("parent_key")?,
            active_parent_kind: row.get("active_parent_kind")?,
            active_handoff: row.get("active_handoff")?,
        })
    }

    pub(super) fn load(db: &Connection, post: &BoardPost) -> Result<Option<Self>> {
        Ok(db
            .prepare_cached(&format!("{} AND p.id=?2", Self::select()))?
            .query_row(params![post.requirement, post.id], Self::from_row)
            .optional()?)
    }

    pub(super) fn worker_route(
        &self,
        task_id: &str,
        key: &str,
        depends_on: &[String],
        wait_for: &[String],
    ) -> WorkerRoute {
        let post = &self.post;
        if post.author_task_id.as_deref() == Some(task_id) || post.author_key == key {
            return WorkerRoute::Ignore;
        }
        let direct = post.mentions.iter().any(|m| m == key);
        let broadcast = post.mentions.iter().any(|m| m == ALL_MENTION_KEY);
        let reply = self.parent_task.as_deref() == Some(task_id)
            || (self.parent_task.is_none() && self.parent_key.as_deref() == Some(key));
        let open = post.mentions.is_empty() && post.reply_to.is_none();
        let awaited = wait_for.iter().any(|w| {
            *w == post.author_key
                || (post.author_kind == BoardAuthorKind::Coordinator && is_lead_key(w))
        }) && (open || direct || reply);
        let resume = match post.kind {
            BoardPostKind::Question | BoardPostKind::Request => direct,
            BoardPostKind::Answer => match self.active_parent_kind.as_deref() {
                Some("question") => reply,
                Some("request" | "blocker") => reply && awaited,
                _ => post.reply_to.is_none() && awaited,
            },
            BoardPostKind::Contract | BoardPostKind::Decision => {
                direct || broadcast || open || reply
            }
            BoardPostKind::Handoff => {
                self.active_handoff && (depends_on.contains(&post.author_key) || awaited)
            }
            BoardPostKind::Blocker | BoardPostKind::Status | BoardPostKind::Notice => false,
        };
        if resume {
            WorkerRoute::Resume
        } else if direct || broadcast || reply || (open && post.pinned) {
            WorkerRoute::Notify
        } else {
            WorkerRoute::Ignore
        }
    }
}

pub(super) enum WorkerFeed<'a> {
    Live,
    Pending,
    Sleep {
        wait_for: &'a [String],
        delivered: i64,
    },
}

pub(super) fn worker_posts_after(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    task_key: &str,
    depends_on: &[String],
    after_post_id: i64,
    feed: WorkerFeed<'_>,
) -> Result<Vec<BoardPost>> {
    let (wait_for, delivered) = match feed {
        WorkerFeed::Sleep {
            wait_for,
            delivered,
        } => (wait_for, delivered),
        _ => (&[][..], 0),
    };
    let mut stmt = db.prepare_cached(&format!(
        "{} AND p.id > ?2
            AND (?3 OR p.id > coalesce((SELECT max(last_read_post_id,last_delivered_post_id)
                       FROM board_cursors WHERE requirement=?1 AND task_id=?4),0))
            AND p.author_key != ?5
            ORDER BY p.id ASC",
        PostRouting::select()
    ))?;
    let rows = stmt.query_map(
        params![
            requirement,
            after_post_id,
            matches!(feed, WorkerFeed::Sleep { .. }),
            task_id,
            task_key
        ],
        PostRouting::from_row,
    )?;
    let mut posts = Vec::new();
    for row in rows {
        let routing = row?;
        // A wait can match an unaddressed post outside the acknowledged live stream.
        if routing.post.id <= delivered
            && routing.worker_route(task_id, task_key, depends_on, &[]) != WorkerRoute::Ignore
        {
            continue;
        }
        let route = routing.worker_route(task_id, task_key, depends_on, wait_for);
        if route == WorkerRoute::Resume
            || (matches!(feed, WorkerFeed::Live) && route == WorkerRoute::Notify)
        {
            posts.push(routing.post);
            if matches!(feed, WorkerFeed::Pending) {
                break;
            }
        }
    }
    Ok(posts)
}

pub(crate) fn live_mentions_after(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    task_key: &str,
    after_post_id: i64,
) -> Result<Vec<BoardPost>> {
    let (_, _, _, definition) = load_task_meta(db, requirement, task_id)?;
    worker_posts_after(
        db,
        requirement,
        task_id,
        task_key,
        &extract_depends_on(&definition),
        after_post_id,
        WorkerFeed::Live,
    )
}

impl BoardCursor {
    pub(crate) fn advance_read(
        db: &Connection,
        requirement: &str,
        task_id: &str,
        post_id: i64,
    ) -> Result<i64> {
        advance_read_cursor(db, requirement, task_id, post_id)
    }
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
    crate::prompts::trim_worker_board_mentions(
        posts,
        crate::prompts::WorkerBudgetMode::Normal,
        upper_post_ids,
    );
}

pub(crate) fn pending_important(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<Option<i64>> {
    let (key, _, _, definition) = load_task_meta(db, requirement, task_id)?;
    let key = normalize_key(&key)?.context("任务标识无效")?;
    Ok(worker_posts_after(
        db,
        requirement,
        task_id,
        &key,
        &extract_depends_on(&definition),
        0,
        WorkerFeed::Pending,
    )?
    .first()
    .map(|post| post.id))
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
    let unread = worker_posts_after(
        db,
        requirement,
        task_id,
        &task_key,
        &depends_on,
        last_read,
        WorkerFeed::Live,
    )?;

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
    publish_post_with_attachments(st, root, input, &[], None, limits)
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
    resolve_blocker: Option<i64>,
    limits: &BoardCircuitLimits,
) -> Result<BoardPost> {
    match st.write(root, |db| {
        create_post_with_attachments(db, input, files, resolve_blocker, limits)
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
}
