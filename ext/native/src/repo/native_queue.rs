//! SQLite-backed pending queue storage and attachment migration for native direct and orchestration conversations.

use crate::{
    files,
    repo::{timeline::log, viewmodel},
    state::{State, id, now},
    uploads::{self, MAX_ATTACHMENTS, MAX_MEDIA_TOTAL_BYTES, REPO_FILE_PREFIX, Upload},
};
#[cfg(test)]
use crate::uploads::MAX_FILE_BYTES;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
};

/// Inline file payload persisted in `native_queued_files` for a queued native message.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct QueuedFileInput {
    pub name: String,
    pub mime: String,
    /// Base64-encoded bytes for `image/*`, or LF-normalized UTF-8 text otherwise.
    pub content: String,
    pub bytes: i64,
}

impl From<Upload> for QueuedFileInput {
    fn from(upload: Upload) -> Self {
        Self {
            name: upload.name,
            mime: upload.mime,
            content: upload.content,
            bytes: upload.bytes,
        }
    }
}

/// Attachment entry accepted by [`enqueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum QueuedAttachmentInput {
    /// Stored in `native_queued_files` and referenced via `repo-file:<id>`.
    Stored(QueuedFileInput),
    /// Existing `message_files` entry from the same session kept as `repo-file:<fid>` while
    /// queued, preserved on [`recall`], and cloned to a fresh `message_files` row on promotion.
    ReusedRepoFile {
        fid: String,
        name: String,
        mime: String,
        bytes: i64,
    },
    /// Desktop local filesystem reference kept as metadata without DB blob storage.
    LocalPath {
        path: String,
        name: String,
        mime: Option<String>,
        bytes: Option<i64>,
    },
}

/// Payload for appending a pending user message to a session queue.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct EnqueueInput {
    pub requirement: String,
    pub content: String,
    pub attachments: Vec<QueuedAttachmentInput>,
    pub author_device: Option<String>,
    pub author_name: Option<String>,
    pub target_task_id: Option<String>,
}

/// Attachment metadata matching frontend `RepoMessageAttachment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueuedAttachmentMeta {
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<i64>,
}

/// Snapshot view of a pending queued user message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QueuedNativeMessage {
    pub id: i64,
    pub content: String,
    pub attachments: String,
    pub parsed_attachments: Vec<QueuedAttachmentMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_task_id: Option<String>,
    pub created_at: i64,
}

/// Target `messages.analysis_state` when promoting a queued item into `messages`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum PromotedAnalysisState {
    Queued,
    Running,
}

impl PromotedAnalysisState {
    #[allow(dead_code)]
    const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
        }
    }
}

/// Result of atomically moving a queued message into `messages` and `message_files`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct PromotedNativeMessage {
    pub queue_id: i64,
    pub message_id: i64,
    pub content: String,
    pub attachments: String,
    pub target_task_id: Option<String>,
    pub created_at: i64,
}

/// Result returned when recalling a queued message back into a user draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub(crate) struct RecalledNativeMessage {
    pub id: i64,
    pub content: String,
    pub attachments: Vec<QueuedAttachmentMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_task_id: Option<String>,
}

struct QueuedRow {
    id: i64,
    content: String,
    attachments: String,
    author_device: Option<String>,
    author_name: Option<String>,
    target_task_id: Option<String>,
    created_at: i64,
}

struct StoredQueuedFile {
    name: String,
    mime: String,
    content: String,
}

struct StagedCleanupGuard {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    disarmed: bool,
}

impl StagedCleanupGuard {
    fn new() -> Self {
        Self {
            files: Vec::new(),
            dirs: Vec::new(),
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for StagedCleanupGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        for path in &self.files {
            let _ = fs::remove_file(path);
        }
        for dir in &self.dirs {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn parse_queued_attachments(raw: &str) -> Vec<QueuedAttachmentMeta> {
    viewmodel::parse_attachments(Some(raw))
        .into_iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let name = obj.get("name")?.as_str()?.to_owned();
            let path = obj.get("path")?.as_str()?.to_owned();
            let mime = obj.get("mime").and_then(Value::as_str).map(str::to_owned);
            let bytes = obj
                .get("bytes")
                .and_then(Value::as_u64)
                .and_then(|v| i64::try_from(v).ok());
            Some(QueuedAttachmentMeta {
                name,
                path,
                mime,
                bytes,
            })
        })
        .collect()
}

fn build_queued_message(
    id: i64,
    content: String,
    attachments: String,
    target_task_id: Option<String>,
    created_at: i64,
) -> QueuedNativeMessage {
    let parsed_attachments = parse_queued_attachments(&attachments);
    QueuedNativeMessage {
        id,
        content,
        attachments,
        parsed_attachments,
        target_task_id,
        created_at,
    }
}

/// Appends a pending user message and its inline files to `native_queued_messages`.
#[allow(dead_code)]
pub(crate) fn enqueue(db: &Connection, input: &EnqueueInput) -> Result<QueuedNativeMessage> {
    let exists: bool = db
        .prepare_cached("SELECT 1 FROM sessions WHERE id = ?1")?
        .exists([&input.requirement])?;
    ensure!(exists, "会话不存在");
    if let Some(target_task_id) = input.target_task_id.as_deref() {
        ensure!(
            db.prepare_cached("SELECT 1 FROM tasks WHERE id = ?1 AND requirement = ?2")?
                .exists(params![target_task_id, input.requirement])?,
            "目标任务不属于当前会话"
        );
    }
    ensure!(
        input.attachments.len() <= MAX_ATTACHMENTS,
        "最多 16 个附件"
    );
    ensure!(
        !input.content.trim().is_empty() || !input.attachments.is_empty(),
        "请输入消息"
    );

    let mut total_bytes: i64 = 0;
    let mut has_media = false;
    for attachment in &input.attachments {
        let size = match attachment {
            QueuedAttachmentInput::Stored(file) => {
                ensure!(!file.name.trim().is_empty(), "附件名称无效");
                ensure!(file.bytes >= 0, "附件大小无效");
                let max_single =
                    i64::try_from(uploads::max_single_file_bytes_for_mime(&file.mime))?;
                ensure!(
                    file.bytes <= max_single,
                    uploads::single_limit_error(&file.mime)
                );
                if uploads::is_media_mime(&file.mime) {
                    has_media = true;
                }
                file.bytes
            }
            QueuedAttachmentInput::ReusedRepoFile {
                fid,
                name,
                mime,
                bytes,
            } => {
                ensure!(!fid.trim().is_empty(), "复用附件标识无效");
                ensure!(!name.trim().is_empty(), "附件名称无效");
                ensure!(*bytes >= 0, "附件大小无效");
                let max_single = i64::try_from(uploads::max_single_file_bytes_for_mime(mime))?;
                ensure!(*bytes <= max_single, uploads::single_limit_error(mime));
                if uploads::is_media_mime(mime) {
                    has_media = true;
                }
                let exists = db
                    .prepare_cached(
                        "SELECT 1 FROM message_files f
                         JOIN messages m ON m.id = f.message
                         WHERE f.id = ?1 AND m.requirement = ?2",
                    )?
                    .exists(params![fid, input.requirement])?;
                ensure!(exists, "复用附件不存在或无权访问");
                *bytes
            }
            QueuedAttachmentInput::LocalPath {
                path,
                name,
                mime,
                bytes,
            } => {
                ensure!(!path.trim().is_empty() && !name.trim().is_empty(), "附件路径无效");
                let size = bytes.unwrap_or(0);
                ensure!(size >= 0, "附件大小无效");
                if mime.as_deref().is_some_and(uploads::is_media_mime)
                    || files::media_mime(std::path::Path::new(path)).is_some()
                    || files::media_mime(std::path::Path::new(name)).is_some()
                {
                    has_media = true;
                }
                size
            }
        };
        total_bytes = total_bytes.saturating_add(size);
        ensure!(total_bytes <= MAX_MEDIA_TOTAL_BYTES, "附件合计超过 128 MiB");
    }
    ensure!(
        total_bytes <= uploads::max_total_bytes(has_media),
        uploads::total_limit_error(has_media)
    );

    let created_at = now();
    db.execute(
        "INSERT INTO native_queued_messages(requirement, content, attachments, author_device, author_name, target_task_id, created_at)
         VALUES(?1, ?2, '[]', ?3, ?4, ?5, ?6)",
        params![
            input.requirement,
            input.content,
            input.author_device,
            input.author_name,
            input.target_task_id,
            created_at
        ],
    )?;
    let queue_id = db.last_insert_rowid();

    let mut metas = Vec::with_capacity(input.attachments.len());
    for attachment in &input.attachments {
        match attachment {
            QueuedAttachmentInput::Stored(file) => {
                let fid = id();
                db.execute(
                    "INSERT INTO native_queued_files(id, queue_id, requirement, name, mime, content)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        fid,
                        queue_id,
                        input.requirement,
                        file.name,
                        file.mime,
                        file.content
                    ],
                )?;
                metas.push(QueuedAttachmentMeta {
                    name: file.name.clone(),
                    path: format!("{REPO_FILE_PREFIX}{fid}"),
                    mime: (!file.mime.is_empty()).then(|| file.mime.clone()),
                    bytes: Some(file.bytes),
                });
            }
            QueuedAttachmentInput::ReusedRepoFile {
                fid,
                name,
                mime,
                bytes,
            } => {
                metas.push(QueuedAttachmentMeta {
                    name: name.clone(),
                    path: format!("{REPO_FILE_PREFIX}{fid}"),
                    mime: (!mime.is_empty()).then(|| mime.clone()),
                    bytes: Some(*bytes),
                });
            }
            QueuedAttachmentInput::LocalPath {
                path,
                name,
                mime,
                bytes,
            } => {
                metas.push(QueuedAttachmentMeta {
                    name: name.clone(),
                    path: path.clone(),
                    mime: mime.as_ref().filter(|m| !m.is_empty()).cloned(),
                    bytes: *bytes,
                });
            }
        }
    }

    let attachments_json = if metas.is_empty() {
        "[]".to_owned()
    } else {
        let encoded = serde_json::to_string(&metas)?;
        db.execute(
            "UPDATE native_queued_messages SET attachments = ?1 WHERE id = ?2",
            params![encoded, queue_id],
        )?;
        encoded
    };

    Ok(QueuedNativeMessage {
        id: queue_id,
        content: input.content.clone(),
        attachments: attachments_json,
        parsed_attachments: metas,
        target_task_id: input.target_task_id.clone(),
        created_at,
    })
}

/// Lists all pending queued messages for a single session in FIFO order.
#[allow(dead_code)]
pub(crate) fn list_for_session(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<QueuedNativeMessage>> {
    let mut stmt = db.prepare_cached(
        "SELECT id, content, attachments, target_task_id, created_at
         FROM native_queued_messages
         WHERE requirement = ?1
         ORDER BY id ASC",
    )?;
    let mut rows = stmt.query([requirement])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(build_queued_message(
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        ));
    }
    Ok(out)
}

/// Lists all pending queued messages grouped by session ID for every session under `root`.
pub(crate) fn list_for_root(
    db: &Connection,
    root: &str,
) -> Result<HashMap<String, Vec<QueuedNativeMessage>>> {
    let mut stmt = db.prepare_cached(
        "SELECT q.requirement, q.id, q.content, q.attachments, q.target_task_id, q.created_at
         FROM native_queued_messages q
         JOIN sessions s ON s.id = q.requirement
         WHERE s.root = ?1
         ORDER BY q.id ASC",
    )?;
    let mut rows = stmt.query([root])?;
    let mut grouped: HashMap<String, Vec<QueuedNativeMessage>> = HashMap::new();
    while let Some(row) = rows.next()? {
        let requirement: String = row.get(0)?;
        let item = build_queued_message(
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
        );
        grouped.entry(requirement).or_default().push(item);
    }
    Ok(grouped)
}

#[allow(dead_code)]
fn move_queued_row_to_message(
    db: &Connection,
    requirement: &str,
    row: QueuedRow,
    analysis_state: PromotedAnalysisState,
) -> Result<PromotedNativeMessage> {
    let created_at = now().max(row.created_at);
    let delivery_status = row.target_task_id.as_deref().map(|_| "coordinatorReceived");
    db.execute(
        "INSERT INTO messages(
             requirement, role, content, attachments,
             author_device, author_name, target_task_id, delivery_status,
             delivery_seq, analysis_state, created_at
         )
         VALUES(
             ?1, 'user', ?2, ?3,
             ?4, ?5, ?6, ?7,
             (SELECT n + 1 FROM sequence), ?8, ?9
         )",
        params![
            requirement,
            row.content,
            row.attachments,
            row.author_device,
            row.author_name,
            row.target_task_id,
            delivery_status,
            analysis_state.as_str(),
            created_at
        ],
    )?;
    let message_id = db.last_insert_rowid();

    if let Some(target) = row.target_task_id.as_deref() {
        let question_raw: Option<String> = db
            .prepare_cached("SELECT question FROM sessions WHERE id = ?1")?
            .query_row([requirement], |r| r.get(0))
            .optional()?
            .flatten();
        if let Some(raw) = question_raw
            && let Ok(question) = serde_json::from_str::<Value>(&raw)
            && question["targetTaskId"] == target
            && question["sourceMessages"].is_array()
        {
            log(
                db,
                requirement,
                Some(target),
                None,
                &json!({
                    "kind": "clarification_answer",
                    "answerMessage": message_id,
                    "sourceMessages": question["sourceMessages"],
                }),
            )?;
        }
    }

    let migrated_ids: HashSet<String> = {
        let mut stmt = db.prepare_cached(
            "SELECT id FROM native_queued_files WHERE queue_id = ?1 AND requirement = ?2",
        )?;
        stmt.query_map(params![row.id, requirement], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?
    };

    db.execute(
        "INSERT INTO message_files(id, message, name, mime, content)
         SELECT id, ?1, name, mime, content
         FROM native_queued_files
         WHERE queue_id = ?2 AND requirement = ?3
         ORDER BY rowid ASC",
        params![message_id, row.id, requirement],
    )?;

    // Clone any reused message_files references so the promoted message owns its own message_files rows.
    let mut attachments = row.attachments;
    let mut parsed = parse_queued_attachments(&attachments);
    let mut rewritten = false;
    for item in &mut parsed {
        let Some(orig_fid) = item.path.strip_prefix(REPO_FILE_PREFIX) else {
            continue;
        };
        if migrated_ids.contains(orig_fid) {
            continue;
        }
        let (name, mime, content): (String, String, String) = db
            .prepare_cached(
                "SELECT f.name, f.mime, f.content
                 FROM message_files f
                 JOIN messages m ON m.id = f.message
                 WHERE f.id = ?1 AND m.requirement = ?2",
            )?
            .query_row(params![orig_fid, requirement], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .context("复用附件不存在或无权访问")?;
        let new_fid = id();
        db.execute(
            "INSERT INTO message_files(id, message, name, mime, content) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![new_fid, message_id, name, mime, content],
        )?;
        item.path = format!("{REPO_FILE_PREFIX}{new_fid}");
        rewritten = true;
    }
    if rewritten {
        attachments = serde_json::to_string(&parsed)?;
        db.execute(
            "UPDATE messages SET attachments = ?1 WHERE id = ?2",
            params![attachments, message_id],
        )?;
    }

    let deleted = db.execute(
        "DELETE FROM native_queued_messages WHERE id = ?1 AND requirement = ?2",
        params![row.id, requirement],
    )?;
    ensure!(deleted == 1, "待发送消息状态已变化");

    Ok(PromotedNativeMessage {
        queue_id: row.id,
        message_id,
        content: row.content,
        attachments,
        target_task_id: row.target_task_id,
        created_at,
    })
}

/// Atomically pops the oldest queued message for `requirement` into `messages` and `message_files`.
#[allow(dead_code)]
pub(crate) fn pop_head_to_message(
    db: &Connection,
    requirement: &str,
    analysis_state: PromotedAnalysisState,
) -> Result<Option<PromotedNativeMessage>> {
    let row = db
        .prepare_cached(
            "SELECT id, content, attachments, author_device, author_name, target_task_id, created_at
             FROM native_queued_messages
             WHERE requirement = ?1
             ORDER BY id ASC
             LIMIT 1",
        )?
        .query_row([requirement], |r| {
            Ok(QueuedRow {
                id: r.get(0)?,
                content: r.get(1)?,
                attachments: r.get(2)?,
                author_device: r.get(3)?,
                author_name: r.get(4)?,
                target_task_id: r.get(5)?,
                created_at: r.get(6)?,
            })
        })
        .optional()?;
    match row {
        Some(row) => Ok(Some(move_queued_row_to_message(
            db,
            requirement,
            row,
            analysis_state,
        )?)),
        None => Ok(None),
    }
}

/// Atomically promotes a specific queued message into `messages` and `message_files`.
#[allow(dead_code)]
pub(crate) fn promote_to_message(
    db: &Connection,
    requirement: &str,
    queue_id: i64,
    analysis_state: PromotedAnalysisState,
) -> Result<Option<PromotedNativeMessage>> {
    let row = db
        .prepare_cached(
            "SELECT id, content, attachments, author_device, author_name, target_task_id, created_at
             FROM native_queued_messages
             WHERE id = ?1 AND requirement = ?2",
        )?
        .query_row(params![queue_id, requirement], |r| {
            Ok(QueuedRow {
                id: r.get(0)?,
                content: r.get(1)?,
                attachments: r.get(2)?,
                author_device: r.get(3)?,
                author_name: r.get(4)?,
                target_task_id: r.get(5)?,
                created_at: r.get(6)?,
            })
        })
        .optional()?;
    match row {
        Some(row) => Ok(Some(move_queued_row_to_message(
            db,
            requirement,
            row,
            analysis_state,
        )?)),
        None => Ok(None),
    }
}

/// Removes a queued item and converts its `native_queued_files` into draft-reusable references.
///
/// Remote/mobile callers (`device = Some(id)`) receive re-staged `mobile-upload/<handle>/<bytes>/<name>`
/// paths backed by `uploads`; desktop callers (`device = None`) receive materialized local paths under
/// `<state_dir>/recalled-files/<uuid>/<name>`.
#[allow(dead_code)]
pub(crate) fn recall(
    db: &Connection,
    st: &State,
    requirement: &str,
    queue_id: i64,
    device: Option<&str>,
) -> Result<RecalledNativeMessage> {
    let (content, attachments_raw, target_task_id): (String, String, Option<String>) = db
        .prepare_cached(
            "SELECT content, attachments, target_task_id
             FROM native_queued_messages
             WHERE id = ?1 AND requirement = ?2",
        )?
        .query_row(params![queue_id, requirement], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?
        .context("待发送消息不存在或已处理")?;

    let mut files_by_id: HashMap<String, StoredQueuedFile> = HashMap::new();
    {
        let mut stmt = db.prepare_cached(
            "SELECT id, name, mime, content
             FROM native_queued_files
             WHERE queue_id = ?1 AND requirement = ?2
             ORDER BY rowid ASC",
        )?;
        let mut rows = stmt.query(params![queue_id, requirement])?;
        while let Some(row) = rows.next()? {
            files_by_id.insert(
                row.get(0)?,
                StoredQueuedFile {
                    name: row.get(1)?,
                    mime: row.get(2)?,
                    content: row.get(3)?,
                },
            );
        }
    }

    let parsed = parse_queued_attachments(&attachments_raw);
    let mut guard = StagedCleanupGuard::new();
    let mut recalled_attachments = Vec::with_capacity(parsed.len());

    for item in parsed {
        let stored = item
            .path
            .strip_prefix(REPO_FILE_PREFIX)
            .and_then(|fid| files_by_id.remove(fid));
        let Some(stored) = stored else {
            recalled_attachments.push(item);
            continue;
        };

        let mime = (!stored.mime.is_empty()).then(|| stored.mime.clone());
        let (path, byte_len) = if uploads::parse_disk_blob_name(&stored.content).is_some()
            || uploads::is_media_mime(&stored.mime)
        {
            let blob_path = uploads::disk_blob_path(st, &stored.content)?;
            match device {
                Some(device_id) => {
                    let (staged, byte_len) = uploads::stage_recalled_media_from_blob(
                        db,
                        st,
                        device_id,
                        &stored.name,
                        &stored.mime,
                        &blob_path,
                    )?;
                    guard.files.push(staged.disk_path);
                    (
                        uploads::format_mobile_upload_path(&staged.handle, byte_len, &staged.name),
                        byte_len,
                    )
                }
                None => {
                    let (materialized, byte_len) = uploads::materialize_recalled_media_from_blob(
                        st,
                        &stored.name,
                        &stored.mime,
                        &blob_path,
                    )?;
                    guard.files.push(materialized.file_path.clone());
                    guard.dirs.push(materialized.parent_dir);
                    (
                        materialized.file_path.to_string_lossy().into_owned(),
                        byte_len,
                    )
                }
            }
        } else {
            let raw_bytes = uploads::decode_stored_file_bytes(&stored.mime, &stored.content)?;
            let byte_len = i64::try_from(raw_bytes.len())?;
            let path = match device {
                Some(device_id) => {
                    let staged = uploads::stage_recalled_upload(
                        db,
                        st,
                        device_id,
                        &stored.name,
                        &stored.mime,
                        &raw_bytes,
                    )?;
                    guard.files.push(staged.disk_path);
                    uploads::format_mobile_upload_path(&staged.handle, byte_len, &staged.name)
                }
                None => {
                    let materialized = uploads::materialize_recalled_file(
                        st,
                        &stored.name,
                        &stored.mime,
                        &raw_bytes,
                    )?;
                    guard.files.push(materialized.file_path.clone());
                    guard.dirs.push(materialized.parent_dir);
                    materialized.file_path.to_string_lossy().into_owned()
                }
            };
            (path, byte_len)
        };
        recalled_attachments.push(QueuedAttachmentMeta {
            name: stored.name,
            path,
            mime,
            bytes: Some(byte_len),
        });
    }

    let deleted = db.execute(
        "DELETE FROM native_queued_messages WHERE id = ?1 AND requirement = ?2",
        params![queue_id, requirement],
    )?;
    ensure!(deleted == 1, "待发送消息不存在或已处理");
    guard.disarm();

    Ok(RecalledNativeMessage {
        id: queue_id,
        content,
        attachments: recalled_attachments,
        target_task_id,
    })
}

/// Deletes a queued message and cascade-deletes its `native_queued_files`.
#[allow(dead_code)]
pub(crate) fn delete(db: &Connection, requirement: &str, queue_id: i64) -> Result<bool> {
    let deleted = db.execute(
        "DELETE FROM native_queued_messages WHERE id = ?1 AND requirement = ?2",
        params![queue_id, requirement],
    )?;
    Ok(deleted == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ImageFormat, Rgb, RgbImage};
    use serde_json::json;
    use std::io::Cursor;

    fn tiny_png() -> Result<Vec<u8>> {
        let mut out = Cursor::new(Vec::new());
        RgbImage::from_pixel(2, 2, Rgb([10, 20, 30])).write_to(&mut out, ImageFormat::Png)?;
        Ok(out.into_inner())
    }

    fn seed_native_sessions(st: &State) -> Result<()> {
        st.write_silent(|db| {
            db.execute_batch(
                "INSERT INTO projects(root) VALUES('root-a'), ('root-b');
                 INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
                   ('s-native', 'root-a', '原生会话', 'draft', 0, 'main', 'base1'),
                   ('s-other', 'root-a', '同仓另一原生会话', 'draft', 0, 'main', 'base1'),
                   ('s-code', 'root-a', '编排会话', 'draft', 0, 'main', 'base1'),
                   ('s-root-b', 'root-b', '他仓原生会话', 'draft', 0, 'main', 'base1');
                 INSERT INTO remote_devices(id, name, public_key, created_at, last_seen_at, kind)
                   VALUES('dev-phone', 'Phone', 'pk-phone', 1, 1, 'mobile');",
            )?;
            Ok(())
        })
    }

    #[test]
    fn enqueue_validates_session_mode_and_attachment_bounds() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_native_sessions(&st)?;

        st.write_silent(|db| {
            // Non-existent session rejected.
            let err = enqueue(
                db,
                &EnqueueInput {
                    requirement: "missing".into(),
                    content: "hi".into(),
                    attachments: vec![],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )
            .expect_err("missing session must fail");
            assert!(err.to_string().contains("会话不存在"));

            // Unknown target_task_id rejected.
            let err = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-code".into(),
                    content: "hi".into(),
                    attachments: vec![],
                    author_device: None,
                    author_name: None,
                    target_task_id: Some("missing-task".into()),
                },
            )
            .expect_err("unknown target_task_id must fail");
            assert!(err.to_string().contains("目标任务不属于当前会话"));

            // Empty content without attachments rejected.
            let err = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "   ".into(),
                    attachments: vec![],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )
            .expect_err("empty message must fail");
            assert!(err.to_string().contains("请输入消息"));

            // >16 attachments rejected.
            let too_many: Vec<QueuedAttachmentInput> = (0..=MAX_ATTACHMENTS)
                .map(|i| QueuedAttachmentInput::LocalPath {
                    path: format!("/tmp/f{i}.txt"),
                    name: format!("f{i}.txt"),
                    mime: None,
                    bytes: Some(1),
                })
                .collect();
            let err = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "many".into(),
                    attachments: too_many,
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )
            .expect_err(">16 attachments must fail");
            assert!(err.to_string().contains("最多 16 个附件"));

            // Single stored file > 8 MiB rejected.
            let err = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "big".into(),
                    attachments: vec![QueuedAttachmentInput::Stored(QueuedFileInput {
                        name: "big.txt".into(),
                        mime: "text/plain".into(),
                        content: "x".into(),
                        bytes: i64::try_from(MAX_FILE_BYTES)? + 1,
                    })],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )
            .expect_err(">8MiB file must fail");
            assert!(err.to_string().contains("附件超过 8 MiB"));

            // Cumulative > 32 MiB rejected.
            let five_big: Vec<QueuedAttachmentInput> = (0..5)
                .map(|i| QueuedAttachmentInput::Stored(QueuedFileInput {
                    name: format!("chunk{i}.txt"),
                    mime: "text/plain".into(),
                    content: "x".into(),
                    bytes: i64::try_from(MAX_FILE_BYTES).unwrap(),
                }))
                .collect();
            let err = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "total big".into(),
                    attachments: five_big,
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )
            .expect_err(">32MiB total must fail");
            assert!(err.to_string().contains("附件合计超过 32 MiB"));
            Ok(())
        })
    }

    #[test]
    fn fifo_promote_delete_and_attachment_migration_preserve_monotonic_message_ids() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_native_sessions(&st)?;
        let png = tiny_png()?;
        let png_b64 = STANDARD.encode(&png);

        st.write("root-a", |db| {
            // Existing active turn: user message #1.
            db.execute(
                "INSERT INTO messages(requirement, role, content, analysis_state, created_at)
                 VALUES('s-native', 'user', '首轮输入', 'running', 100)",
                [],
            )?;
            let first_msg_id = db.last_insert_rowid();

            // Enqueue 3 items in s-native and 1 in s-root-b.
            let q1 = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "排队第一条".into(),
                    attachments: vec![QueuedAttachmentInput::Stored(QueuedFileInput {
                        name: "notes.txt".into(),
                        mime: "text/plain".into(),
                        content: "queued text body".into(),
                        bytes: 16,
                    })],
                    author_device: Some("dev-phone".into()),
                    author_name: Some("Phone".into()),
                    target_task_id: None,
                },
            )?;
            let q2 = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "排队第二条插队".into(),
                    attachments: vec![
                        QueuedAttachmentInput::Stored(QueuedFileInput {
                            name: "shot.png".into(),
                            mime: "image/png".into(),
                            content: png_b64.clone(),
                            bytes: i64::try_from(png.len())?,
                        }),
                        QueuedAttachmentInput::LocalPath {
                            path: "/repo/src/lib.rs".into(),
                            name: "lib.rs".into(),
                            mime: None,
                            bytes: None,
                        },
                    ],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )?;
            let q3 = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "排队第三条待删".into(),
                    attachments: vec![QueuedAttachmentInput::Stored(QueuedFileInput {
                        name: "drop.txt".into(),
                        mime: "text/plain".into(),
                        content: "drop me".into(),
                        bytes: 7,
                    })],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )?;
            let q_other_root = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-root-b".into(),
                    content: "他仓排队".into(),
                    attachments: vec![],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )?;

            assert!(q1.id < q2.id && q2.id < q3.id);
            assert_eq!(q2.parsed_attachments.len(), 2);
            assert!(q2.parsed_attachments[0].path.starts_with(REPO_FILE_PREFIX));
            assert_eq!(q2.parsed_attachments[1].path, "/repo/src/lib.rs");

            // list_for_root isolates by root.
            let by_root_a = list_for_root(db, "root-a")?;
            assert_eq!(by_root_a.len(), 1);
            assert_eq!(
                by_root_a["s-native"]
                    .iter()
                    .map(|q| q.id)
                    .collect::<Vec<_>>(),
                vec![q1.id, q2.id, q3.id]
            );
            let by_root_b = list_for_root(db, "root-b")?;
            assert_eq!(by_root_b["s-root-b"][0].id, q_other_root.id);

            // Cross-session delete/promote are rejected without affecting other sessions.
            assert!(!delete(db, "s-other", q3.id)?);
            assert!(
                promote_to_message(db, "s-other", q2.id, PromotedAnalysisState::Running)?.is_none()
            );

            // Delete q3 and confirm cascade delete of native_queued_files and AUTOINCREMENT non-reuse.
            assert!(delete(db, "s-native", q3.id)?);
            assert!(!delete(db, "s-native", q3.id)?);
            let q3_files: i64 = db.query_row(
                "SELECT count(*) FROM native_queued_files WHERE queue_id = ?1",
                [q3.id],
                |r| r.get(0),
            )?;
            assert_eq!(q3_files, 0);

            // Simulate interrupted assistant partial reply inserted into messages AFTER enqueueing q1/q2.
            db.execute(
                "INSERT INTO messages(requirement, role, content, interrupted, created_at)
                 VALUES('s-native', 'lead', '半截回复', 1, 200)",
                [],
            )?;
            let interrupted_msg_id = db.last_insert_rowid();
            assert!(interrupted_msg_id > first_msg_id);

            // Promote q2 (jump ahead of q1): inserts strictly newer message id and migrates files.
            let promoted_q2 =
                promote_to_message(db, "s-native", q2.id, PromotedAnalysisState::Running)?
                    .expect("q2 promoted");
            assert_eq!(promoted_q2.queue_id, q2.id);
            assert!(
                promoted_q2.message_id > interrupted_msg_id,
                "promoted message id must strictly exceed existing messages"
            );
            assert_eq!(promoted_q2.content, "排队第二条插队");

            // Migrated image file now resides in message_files with exact fid and is reusable.
            let q2_fid = q2.parsed_attachments[0]
                .path
                .strip_prefix(REPO_FILE_PREFIX)
                .context("q2 fid")?;
            let reused = uploads::load_reused_file(db, "root-a", "s-native", q2_fid)?;
            assert_eq!(reused.name, "shot.png");
            assert_eq!(reused.mime, "image/png");
            assert_eq!(reused.content, png_b64);
            assert_eq!(reused.bytes, i64::try_from(png.len())?);
            let q2_leftover_files: i64 = db.query_row(
                "SELECT count(*) FROM native_queued_files WHERE queue_id = ?1",
                [q2.id],
                |r| r.get(0),
            )?;
            assert_eq!(q2_leftover_files, 0);

            // Remaining queue keeps q1 in FIFO order; pop_head_to_message pops q1 with even higher message id.
            let remaining = list_for_session(db, "s-native")?;
            assert_eq!(remaining.len(), 1);
            assert_eq!(remaining[0].id, q1.id);

            let popped_q1 = pop_head_to_message(db, "s-native", PromotedAnalysisState::Queued)?
                .expect("q1 popped");
            assert_eq!(popped_q1.queue_id, q1.id);
            assert!(popped_q1.message_id > promoted_q2.message_id);
            let (state, dev, name, interrupted): (
                Option<String>,
                Option<String>,
                Option<String>,
                i64,
            ) = db.query_row(
                "SELECT analysis_state, author_device, author_name, interrupted
                 FROM messages WHERE id = ?1",
                [popped_q1.message_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            assert_eq!(state.as_deref(), Some("queued"));
            assert_eq!(dev.as_deref(), Some("dev-phone"));
            assert_eq!(name.as_deref(), Some("Phone"));
            assert_eq!(interrupted, 0);

            let q1_fid = q1.parsed_attachments[0]
                .path
                .strip_prefix(REPO_FILE_PREFIX)
                .context("q1 fid")?;
            let q1_file = uploads::load_reused_file(db, "root-a", "s-native", q1_fid)?;
            assert_eq!(q1_file.content, "queued text body");

            // FTS5 index sees promoted messages automatically.
            let fts_hits: i64 = db.query_row(
                "SELECT count(*) FROM messages_fts WHERE requirement='s-native' AND messages_fts MATCH '\"插队\"'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(fts_hits, 1);

            // Queue is now empty, and subsequent enqueue gets a strictly higher queue id than deleted q3.
            assert!(pop_head_to_message(db, "s-native", PromotedAnalysisState::Running)?.is_none());
            let q4 = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "新排队项".into(),
                    attachments: vec![],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )?;
            assert!(q4.id > q3.id, "AUTOINCREMENT queue id must not be reused");
            Ok(())
        })
    }

    #[test]
    fn recall_converts_queued_files_for_desktop_and_remote_draft_reuse() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_native_sessions(&st)?;
        let png = tiny_png()?;
        let png_b64 = STANDARD.encode(&png);
        let local_doc = dir.path().join("notes.md");
        fs::write(&local_doc, "# notes")?;

        // 1. Desktop recall materializes stored image + text files and preserves local path attachments.
        let desktop_recalled = st.write("root-a", |db| {
            let queued = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "桌面撤回测试".into(),
                    attachments: vec![
                        QueuedAttachmentInput::Stored(QueuedFileInput {
                            name: "diagram.png".into(),
                            mime: "image/png".into(),
                            content: png_b64.clone(),
                            bytes: i64::try_from(png.len())?,
                        }),
                        QueuedAttachmentInput::LocalPath {
                            path: local_doc.to_string_lossy().into_owned(),
                            name: "notes.md".into(),
                            mime: None,
                            bytes: Some(7),
                        },
                        QueuedAttachmentInput::Stored(QueuedFileInput {
                            name: "snippet.txt".into(),
                            mime: "text/plain".into(),
                            content: "recalled text payload".into(),
                            bytes: 21,
                        }),
                    ],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )?;
            let recalled = recall(db, &st, "s-native", queued.id, None)?;
            assert_eq!(recalled.id, queued.id);
            assert_eq!(recalled.content, "桌面撤回测试");
            assert!(list_for_session(db, "s-native")?.is_empty());
            let leftover_files: i64 = db.query_row(
                "SELECT count(*) FROM native_queued_files WHERE queue_id = ?1",
                [queued.id],
                |r| r.get(0),
            )?;
            assert_eq!(leftover_files, 0);
            Ok(recalled)
        })?;

        assert_eq!(desktop_recalled.attachments.len(), 3);
        let img_path = PathBuf::from(&desktop_recalled.attachments[0].path);
        assert!(img_path.is_absolute() && img_path.is_file());
        assert_eq!(fs::read(&img_path)?, png);
        assert_eq!(desktop_recalled.attachments[0].name, "diagram.png");
        assert_eq!(
            desktop_recalled.attachments[1].path,
            local_doc.to_string_lossy().as_ref()
        );
        let txt_path = PathBuf::from(&desktop_recalled.attachments[2].path);
        assert!(txt_path.is_absolute() && txt_path.is_file());
        assert_eq!(fs::read_to_string(&txt_path)?, "recalled text payload");

        // All 3 desktop recalled paths pass /attachments/check and the image passes /attachments/preview.
        let checked = crate::files::check_attachments(
            &st,
            &json!({
                "root": "root-a",
                "requirement": "s-native",
                "paths": [
                    desktop_recalled.attachments[0].path,
                    desktop_recalled.attachments[1].path,
                    desktop_recalled.attachments[2].path,
                ]
            }),
        )?;
        for entry in checked["results"].as_array().context("check results")? {
            assert_eq!(entry["available"], json!(true), "path check failed: {entry}");
        }
        let preview = crate::files::preview_response(
            &st,
            &json!({"path": desktop_recalled.attachments[0].path}),
            false,
        )?;
        assert!(matches!(preview, crate::remote_storage::Response::Json(_)));

        // 2. Remote/mobile recall re-stages stored files into uploads with mobile-upload/<handle>/<bytes>/<name>.
        let mobile_recalled = st.write("root-a", |db| {
            let queued = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "移动端撤回测试".into(),
                    attachments: vec![
                        QueuedAttachmentInput::Stored(QueuedFileInput {
                            name: "mobile.png".into(),
                            mime: "image/png".into(),
                            content: png_b64.clone(),
                            bytes: i64::try_from(png.len())?,
                        }),
                        QueuedAttachmentInput::Stored(QueuedFileInput {
                            name: "log.txt".into(),
                            mime: "text/plain".into(),
                            content: "mobile log line".into(),
                            bytes: 15,
                        }),
                    ],
                    author_device: Some("dev-phone".into()),
                    author_name: Some("Phone".into()),
                    target_task_id: None,
                },
            )?;
            let recalled = recall(db, &st, "s-native", queued.id, Some("dev-phone"))?;
            assert!(list_for_session(db, "s-native")?.is_empty());
            Ok(recalled)
        })?;

        assert_eq!(mobile_recalled.attachments.len(), 2);
        let extract_handle = |path: &str| -> String {
            let rest = path
                .strip_prefix(uploads::MOBILE_UPLOAD_PREFIX)
                .expect("mobile-upload prefix");
            rest.split('/').next().expect("handle segment").to_owned()
        };
        let img_handle = extract_handle(&mobile_recalled.attachments[0].path);
        let txt_handle = extract_handle(&mobile_recalled.attachments[1].path);
        assert!(
            mobile_recalled.attachments[0]
                .path
                .ends_with(&format!("/{}/mobile.png", png.len()))
        );
        assert!(mobile_recalled.attachments[1].path.ends_with("/15/log.txt"));

        // Re-staged image can be previewed via uploads::read_image and both can be claimed again.
        st.write_silent(|db| {
            let (mime, raw) = uploads::read_image(db, &st, "dev-phone", &img_handle)?;
            assert_eq!(mime, "image/png");
            assert_eq!(raw, png);

            let claimed = uploads::claim(
                db,
                &st,
                "dev-phone",
                "root-a",
                "s-native",
                &json!({"attachments": [&img_handle, &txt_handle]}),
            )?;
            assert_eq!(claimed.len(), 2);
            assert_eq!(claimed[0].name, "mobile.png");
            assert_eq!(claimed[0].content, png_b64);
            assert_eq!(claimed[1].name, "log.txt");
            assert_eq!(claimed[1].content, "mobile log line");
            Ok(())
        })?;
        uploads::unlink(&st, &img_handle);
        uploads::unlink(&st, &txt_handle);

        // 3. Failed recall (invalid remote device FK) leaves queue intact and cleans staged files.
        let staging_dir = st.dir.join("uploaded-files");
        let before_files = if staging_dir.exists() {
            fs::read_dir(&staging_dir)?.count()
        } else {
            0
        };
        let q_fail_id = st.write_silent(|db| {
            Ok(enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "回滚测试".into(),
                    attachments: vec![QueuedAttachmentInput::Stored(QueuedFileInput {
                        name: "keep.txt".into(),
                        mime: "text/plain".into(),
                        content: "still queued".into(),
                        bytes: 12,
                    })],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )?
            .id)
        })?;
        let fail_res = st.write_silent(|db| {
            recall(db, &st, "s-native", q_fail_id, Some("unknown-device"))
        });
        assert!(fail_res.is_err());
        let after_files = if staging_dir.exists() {
            fs::read_dir(&staging_dir)?.count()
        } else {
            0
        };
        assert_eq!(before_files, after_files, "failed recall must not leak staged files");
        st.read(|db| {
            assert_eq!(list_for_session(db, "s-native")?.len(), 1);
            let files_left: i64 = db.query_row(
                "SELECT count(*) FROM native_queued_files WHERE queue_id = ?1",
                [q_fail_id],
                |r| r.get(0),
            )?;
            assert_eq!(files_left, 1);
            Ok(())
        })
    }

    #[test]
    fn reused_repo_file_is_preserved_on_recall_and_cloned_on_promotion() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_native_sessions(&st)?;
        let png = tiny_png()?;
        let png_b64 = STANDARD.encode(&png);
        let png_bytes = i64::try_from(png.len())?;

        // Seed an existing message with a message_files attachment in s-native.
        let orig_fid = "orig-repo-file-1";
        st.write("root-a", |db| {
            db.execute(
                "INSERT INTO messages(requirement, role, content, attachments, created_at)
                 VALUES('s-native', 'user', '历史消息', ?1, 10)",
                [json!([{
                    "path": format!("{REPO_FILE_PREFIX}{orig_fid}"),
                    "name": "orig.png",
                    "mime": "image/png",
                    "bytes": png_bytes,
                }])
                .to_string()],
            )?;
            let orig_msg_id = db.last_insert_rowid();
            db.execute(
                "INSERT INTO message_files(id, message, name, mime, content)
                 VALUES(?1, ?2, 'orig.png', 'image/png', ?3)",
                params![orig_fid, orig_msg_id, png_b64],
            )?;

            // Cross-session reuse rejected on enqueue.
            let cross_err = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-other".into(),
                    content: "跨会话复用".into(),
                    attachments: vec![QueuedAttachmentInput::ReusedRepoFile {
                        fid: orig_fid.into(),
                        name: "orig.png".into(),
                        mime: "image/png".into(),
                        bytes: png_bytes,
                    }],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )
            .expect_err("cross-session reused repo-file must fail");
            assert!(cross_err.to_string().contains("复用附件不存在或无权访问"));

            // 1. Enqueue mixed reused repo-file + new stored file, then recall on mobile & desktop:
            //    reused repo-file stays repo-file:<orig_fid> while stored file re-stages / materializes.
            let q_mobile = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "移动撤回复用".into(),
                    attachments: vec![
                        QueuedAttachmentInput::ReusedRepoFile {
                            fid: orig_fid.into(),
                            name: "orig.png".into(),
                            mime: "image/png".into(),
                            bytes: png_bytes,
                        },
                        QueuedAttachmentInput::Stored(QueuedFileInput {
                            name: "photo".into(),
                            mime: "image/png".into(),
                            content: png_b64.clone(),
                            bytes: png_bytes,
                        }),
                    ],
                    author_device: Some("dev-phone".into()),
                    author_name: Some("Phone".into()),
                    target_task_id: None,
                },
            )?;
            let recalled_mobile = recall(db, &st, "s-native", q_mobile.id, Some("dev-phone"))?;
            assert_eq!(recalled_mobile.attachments.len(), 2);
            assert_eq!(
                recalled_mobile.attachments[0].path,
                format!("{REPO_FILE_PREFIX}{orig_fid}")
            );
            assert!(
                recalled_mobile.attachments[1]
                    .path
                    .starts_with(uploads::MOBILE_UPLOAD_PREFIX)
            );
            assert!(
                recalled_mobile.attachments[1].path.ends_with("/photo.png"),
                "sanitized image extension must match uploads.name: {}",
                recalled_mobile.attachments[1].path
            );

            let q_desktop = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "桌面撤回复用".into(),
                    attachments: vec![QueuedAttachmentInput::ReusedRepoFile {
                        fid: orig_fid.into(),
                        name: "orig.png".into(),
                        mime: "image/png".into(),
                        bytes: png_bytes,
                    }],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )?;
            let recalled_desktop = recall(db, &st, "s-native", q_desktop.id, None)?;
            assert_eq!(recalled_desktop.attachments.len(), 1);
            assert_eq!(
                recalled_desktop.attachments[0].path,
                format!("{REPO_FILE_PREFIX}{orig_fid}")
            );

            // 2. Promote queued item containing a reused repo-file clones it under the new message_id
            //    while keeping the original message_files row intact.
            let q_promote = enqueue(
                db,
                &EnqueueInput {
                    requirement: "s-native".into(),
                    content: "推进复用".into(),
                    attachments: vec![
                        QueuedAttachmentInput::ReusedRepoFile {
                            fid: orig_fid.into(),
                            name: "orig.png".into(),
                            mime: "image/png".into(),
                            bytes: png_bytes,
                        },
                        QueuedAttachmentInput::Stored(QueuedFileInput {
                            name: "fresh.txt".into(),
                            mime: "text/plain".into(),
                            content: "fresh".into(),
                            bytes: 5,
                        }),
                    ],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )?;
            let promoted = promote_to_message(
                db,
                "s-native",
                q_promote.id,
                PromotedAnalysisState::Running,
            )?
            .context("promoted")?;
            let promoted_atts = parse_queued_attachments(&promoted.attachments);
            assert_eq!(promoted_atts.len(), 2);
            let cloned_fid = promoted_atts[0]
                .path
                .strip_prefix(REPO_FILE_PREFIX)
                .context("cloned fid")?;
            assert_ne!(cloned_fid, orig_fid, "promoted reuse must allocate new message_files id");

            // Cloned row belongs to promoted.message_id; original row still belongs to orig_msg_id.
            let (cloned_msg_id, cloned_content): (i64, String) = db.query_row(
                "SELECT message, content FROM message_files WHERE id = ?1",
                [cloned_fid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(cloned_msg_id, promoted.message_id);
            assert_eq!(cloned_content, png_b64);

            let orig_owner: i64 = db.query_row(
                "SELECT message FROM message_files WHERE id = ?1",
                [orig_fid],
                |r| r.get(0),
            )?;
            assert_eq!(orig_owner, orig_msg_id);
            Ok(())
        })
    }
}
