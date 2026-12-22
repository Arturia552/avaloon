//! Board attachment snapshot persistence, sandboxed path resolution, and validation (`board-file:<id>`).

use super::types::BoardPostAttachment;
use crate::{
    files,
    state::{id, now},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Cursor,
    path::{Component, Path, PathBuf},
};

/// Handle prefix used in `board_posts.attachments` to reference `board_post_files.id`.
pub const BOARD_FILE_PREFIX: &str = "board-file:";
/// Maximum number of attachments allowed on a single board post (16, matching message uploads).
pub const MAX_BOARD_ATTACHMENTS: usize = crate::uploads::MAX_ATTACHMENTS;
/// Maximum byte length allowed for a single board post attachment (8 MiB).
pub const MAX_BOARD_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
/// Maximum cumulative byte length allowed across all attachments on a single post (32 MiB).
pub const MAX_BOARD_ATTACHMENTS_TOTAL_BYTES: i64 = crate::uploads::MAX_TOTAL_BYTES;

const BOARD_POST_FILE_COLUMNS: &str = "f.id, f.post_id, f.name, f.mime, f.bytes, f.content, f.created_at";

/// Validated attachment payload ready to be persisted into `board_post_files`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardAttachmentData {
    pub name: String,
    pub mime: String,
    pub bytes: i64,
    /// Base64-encoded bytes for `image/*`, or LF-normalized UTF-8 text for text attachments.
    pub content: String,
}

impl BoardAttachmentData {
    /// Returns whether this attachment has an `image/*` MIME type.
    #[must_use]
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }

    /// Decodes the attachment payload back to raw bytes.
    ///
    /// # Errors
    /// Returns an error if an image attachment contains invalid Base64 content.
    pub fn decode_bytes(&self) -> Result<Vec<u8>> {
        if self.is_image() {
            STANDARD
                .decode(&self.content)
                .context("公告板图片附件内容无效")
        } else {
            Ok(self.content.as_bytes().to_vec())
        }
    }
}

/// Persisted attachment snapshot row from `board_post_files`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardPostFile {
    pub id: String,
    pub post_id: i64,
    pub name: String,
    pub mime: String,
    pub bytes: i64,
    /// Base64-encoded bytes for `image/*`, or LF-normalized UTF-8 text for text attachments.
    pub content: String,
    pub created_at: i64,
}

impl BoardPostFile {
    /// Returns whether this snapshot file has an `image/*` MIME type.
    #[must_use]
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }

    /// Returns the `board-file:<id>` handle referencing this row.
    #[must_use]
    pub fn handle(&self) -> String {
        format!("{BOARD_FILE_PREFIX}{}", self.id)
    }

    /// Projects this snapshot row into the lightweight [`BoardPostAttachment`] metadata entry.
    #[must_use]
    pub fn to_attachment(&self) -> BoardPostAttachment {
        BoardPostAttachment {
            path: self.handle(),
            name: self.name.clone(),
            mime: self.mime.clone(),
            bytes: self.bytes,
        }
    }

    /// Decodes the snapshot payload back to raw bytes.
    ///
    /// # Errors
    /// Returns an error if an image snapshot contains invalid Base64 content.
    pub fn decode_bytes(&self) -> Result<Vec<u8>> {
        if self.is_image() {
            STANDARD
                .decode(&self.content)
                .context("公告板图片附件内容无效")
        } else {
            Ok(self.content.as_bytes().to_vec())
        }
    }
}

fn row_to_post_file(row: &rusqlite::Row<'_>) -> rusqlite::Result<BoardPostFile> {
    Ok(BoardPostFile {
        id: row.get(0)?,
        post_id: row.get(1)?,
        name: row.get(2)?,
        mime: row.get(3)?,
        bytes: row.get(4)?,
        content: row.get(5)?,
        created_at: row.get(6)?,
    })
}

/// Validates a board attachment display filename against traversal, separators, and control characters.
///
/// # Errors
/// Returns an error if `name` is empty, exceeds 255 bytes, or contains forbidden characters.
pub fn validate_attachment_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 255
            && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !name.chars().any(char::is_control)
            && !matches!(name, "." | ".."),
        "附件名称无效"
    );
    Ok(())
}

/// Validates an attachment MIME string.
///
/// # Errors
/// Returns an error if `mime` is empty, exceeds 255 bytes, or contains control characters.
pub fn validate_attachment_mime(mime: &str) -> Result<()> {
    ensure!(
        !mime.is_empty() && mime.len() <= 255 && !mime.chars().any(char::is_control),
        "附件类型无效"
    );
    Ok(())
}

/// Validates raw bytes for an attachment (8 MiB cap, image format sniffing + [`files::validate_image`],
/// or UTF-8/UTF-16 text decoding without NUL bytes) and produces a [`BoardAttachmentData`] snapshot.
///
/// # Errors
/// Returns an error if name/MIME/size checks fail, image sniffing or decoding fails, or non-image
/// content is not valid NUL-free text.
pub fn validate_attachment_bytes(
    name: &str,
    declared_mime: &str,
    bytes: Vec<u8>,
) -> Result<BoardAttachmentData> {
    validate_attachment_name(name)?;
    ensure!(
        declared_mime.len() <= 255 && !declared_mime.chars().any(char::is_control),
        "附件类型无效"
    );
    let raw_len = bytes.len();
    ensure!(raw_len <= MAX_BOARD_ATTACHMENT_BYTES, "附件超过 8 MiB");

    let path_name = Path::new(name);
    if let Some(image_mime) = files::image_mime(path_name) {
        ensure!(
            image::guess_format(&bytes).is_ok_and(|format| format.to_mime_type() == image_mime),
            "附件类型与内容不符"
        );
        ensure!(
            declared_mime.is_empty()
                || declared_mime == "application/octet-stream"
                || declared_mime == image_mime,
            "附件类型与内容不符"
        );
        files::validate_image(Cursor::new(&bytes), path_name)?;
        let content = STANDARD.encode(&bytes);
        return Ok(BoardAttachmentData {
            name: name.to_owned(),
            mime: image_mime.to_owned(),
            bytes: i64::try_from(raw_len)?,
            content,
        });
    }

    ensure!(!declared_mime.starts_with("image/"), "附件类型与内容不符");
    let (content, _, _) = files::decode(path_name, bytes)?;
    ensure!(!content.contains('\0'), "附件类型与内容不符");
    ensure!(content.len() <= MAX_BOARD_ATTACHMENT_BYTES, "附件超过 8 MiB");
    let mime = if declared_mime.is_empty() {
        "text/plain"
    } else {
        declared_mime
    };
    validate_attachment_mime(mime)?;
    Ok(BoardAttachmentData {
        name: name.to_owned(),
        mime: mime.to_owned(),
        bytes: i64::try_from(content.len())?,
        content,
    })
}

/// Validates a pre-decoded [`BoardAttachmentData`] item before DB insertion.
///
/// # Errors
/// Returns an error if name, MIME, byte length, or payload encoding/image validity fails.
pub fn validate_attachment_data(item: &BoardAttachmentData) -> Result<()> {
    validate_attachment_name(&item.name)?;
    validate_attachment_mime(&item.mime)?;
    ensure!(item.bytes >= 0, "附件大小无效");
    ensure!(
        item.bytes <= i64::try_from(MAX_BOARD_ATTACHMENT_BYTES)?,
        "附件超过 8 MiB"
    );
    let path_name = Path::new(&item.name);
    if item.is_image() {
        let expected_mime = files::image_mime(path_name).context("附件类型与内容不符")?;
        ensure!(item.mime == expected_mime, "附件类型与内容不符");
        let decoded = STANDARD
            .decode(&item.content)
            .context("公告板图片附件内容无效")?;
        ensure!(decoded.len() <= MAX_BOARD_ATTACHMENT_BYTES, "附件超过 8 MiB");
        ensure!(
            i64::try_from(decoded.len())? == item.bytes,
            "附件大小与内容不符"
        );
        ensure!(
            image::guess_format(&decoded).is_ok_and(|format| format.to_mime_type() == expected_mime),
            "附件类型与内容不符"
        );
        files::validate_image(Cursor::new(&decoded), path_name)?;
    } else {
        ensure!(files::image_mime(path_name).is_none(), "附件类型与内容不符");
        ensure!(!item.content.contains('\0'), "附件类型与内容不符");
        ensure!(
            item.content.len() <= MAX_BOARD_ATTACHMENT_BYTES,
            "附件超过 8 MiB"
        );
        ensure!(
            i64::try_from(item.content.len())? == item.bytes,
            "附件大小与内容不符"
        );
    }
    Ok(())
}

/// Validates a batch of attachments against the 16-file and 32 MiB per-post limits.
///
/// # Errors
/// Returns an error if the batch exceeds count/size caps or any item fails validation.
pub fn validate_attachment_batch(items: &[BoardAttachmentData]) -> Result<i64> {
    ensure!(items.len() <= MAX_BOARD_ATTACHMENTS, "最多 16 个附件");
    let mut total: i64 = 0;
    for item in items {
        validate_attachment_data(item)?;
        total = total.saturating_add(item.bytes);
        ensure!(
            total <= MAX_BOARD_ATTACHMENTS_TOTAL_BYTES,
            "附件合计超过 32 MiB"
        );
    }
    Ok(total)
}

fn is_git_internal_relative(canon_root: &Path, canon_target: &Path) -> bool {
    let Ok(rel) = canon_target.strip_prefix(canon_root) else {
        return false;
    };
    rel.components()
        .any(|part| matches!(part, Component::Normal(name) if name.eq_ignore_ascii_case(".git")))
}

/// Resolves and canonicalizes `raw_path` inside one of `allowed_roots`, rejecting parent-dir
/// traversal, symlink escapes, `.git` internals, and non-regular files.
///
/// # Errors
/// Returns an error if `raw_path` is empty, traverses outside `allowed_roots`, escapes via
/// symlink, targets `.git`, or does not refer to a regular file.
pub fn resolve_sandboxed_path(allowed_roots: &[&Path], raw_path: &str) -> Result<PathBuf> {
    let trimmed = raw_path.trim();
    ensure!(
        !trimmed.is_empty() && !trimmed.chars().any(char::is_control),
        "公告板附件路径无效"
    );
    ensure!(
        !trimmed.starts_with(BOARD_FILE_PREFIX)
            && !trimmed.starts_with(crate::uploads::REPO_FILE_PREFIX),
        "公告板附件路径不能直接使用内部句柄"
    );

    let input = Path::new(trimmed);
    ensure!(
        !input
            .components()
            .any(|part| matches!(part, Component::ParentDir)),
        "附件路径不允许包含上级目录跳转: {trimmed}"
    );

    let mut canonical_roots = Vec::with_capacity(allowed_roots.len());
    for root in allowed_roots {
        if let Ok(canon) = fs::canonicalize(root)
            && canon.is_dir()
            && !canonical_roots.contains(&canon)
        {
            canonical_roots.push(canon);
        }
    }
    ensure!(!canonical_roots.is_empty(), "缺少有效的附件沙箱根目录");

    let canonical_target = if input.is_absolute() {
        let target = fs::canonicalize(input)
            .with_context(|| format!("无法访问附件路径 {trimmed}"))?;
        let matched = canonical_roots
            .iter()
            .find(|root| target.starts_with(root))
            .with_context(|| format!("附件路径位于允许目录之外: {trimmed}"))?;
        ensure!(
            !is_git_internal_relative(matched, &target),
            "禁止附加 Git 内部文件: {trimmed}"
        );
        target
    } else {
        ensure!(
            input
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
            "附件需要有效的相对路径: {trimmed}"
        );
        let mut found = None;
        for root in &canonical_roots {
            let candidate = root.join(input);
            match fs::canonicalize(&candidate) {
                Ok(target) => {
                    ensure!(
                        target.starts_with(root),
                        "附件路径位于允许目录之外: {trimmed}"
                    );
                    ensure!(
                        !is_git_internal_relative(root, &target),
                        "禁止附加 Git 内部文件: {trimmed}"
                    );
                    found = Some(target);
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(err).with_context(|| format!("无法访问附件路径 {trimmed}"));
                }
            }
        }
        found.with_context(|| format!("附件文件不存在: {trimmed}"))?
    };

    let meta = fs::metadata(&canonical_target)
        .with_context(|| format!("无法读取附件信息 {trimmed}"))?;
    ensure!(meta.is_file(), "附件不存在或不是文件: {trimmed}");
    Ok(canonical_target)
}

/// Validates a single file path against `allowed_roots`, reads its bytes within the 8 MiB cap,
/// and validates its image or text payload.
///
/// # Errors
/// Returns an error if sandbox resolution, size bounds, reading, or content validation fails.
pub fn prepare_sandboxed_file(
    allowed_roots: &[&Path],
    raw_path: &str,
) -> Result<BoardAttachmentData> {
    let resolved = resolve_sandboxed_path(allowed_roots, raw_path)?;
    let meta = fs::metadata(&resolved)?;
    ensure!(
        meta.len() <= MAX_BOARD_ATTACHMENT_BYTES as u64,
        "附件超过 8 MiB"
    );
    let name = resolved
        .file_name()
        .and_then(|s| s.to_str())
        .context("附件文件名不是有效的 UTF-8")?;
    let bytes = fs::read(&resolved).with_context(|| format!("无法读取附件 {}", resolved.display()))?;
    validate_attachment_bytes(name, "", bytes)
}

/// Validates and loads a list of sandboxed paths against the 16-file, 8 MiB/file, and 32 MiB total limits.
///
/// # Errors
/// Returns an error if any path escapes the sandbox or count/size/content checks fail.
pub fn prepare_sandboxed_attachments(
    allowed_roots: &[&Path],
    raw_paths: &[String],
) -> Result<Vec<BoardAttachmentData>> {
    ensure!(raw_paths.len() <= MAX_BOARD_ATTACHMENTS, "最多 16 个附件");
    let mut total: i64 = 0;
    let mut prepared = Vec::with_capacity(raw_paths.len());
    for raw_path in raw_paths {
        let item = prepare_sandboxed_file(allowed_roots, raw_path)?;
        total = total.saturating_add(item.bytes);
        ensure!(
            total <= MAX_BOARD_ATTACHMENTS_TOTAL_BYTES,
            "附件合计超过 32 MiB"
        );
        prepared.push(item);
    }
    Ok(prepared)
}

/// Reads and validates a desktop user-selected absolute file path for board attachment snapshots.
///
/// # Errors
/// Returns an error if the file is not an absolute regular file within 8 MiB or fails validation.
pub fn prepare_local_file(path: &Path) -> Result<BoardAttachmentData> {
    let bytes = files::read_attachment(path)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .context("附件文件名不是有效的 UTF-8")?;
    validate_attachment_bytes(name, "", bytes)
}

/// Reads and validates desktop user-selected absolute paths against the 16-file / 32 MiB limits.
///
/// # Errors
/// Returns an error if count, per-file size, cumulative size, or content validation fails.
pub fn prepare_local_attachments(paths: &[String]) -> Result<Vec<BoardAttachmentData>> {
    ensure!(paths.len() <= MAX_BOARD_ATTACHMENTS, "最多 16 个附件");
    let mut total: i64 = 0;
    let mut prepared = Vec::with_capacity(paths.len());
    for raw in paths {
        let item = prepare_local_file(Path::new(raw))?;
        total = total.saturating_add(item.bytes);
        ensure!(
            total <= MAX_BOARD_ATTACHMENTS_TOTAL_BYTES,
            "附件合计超过 32 MiB"
        );
        prepared.push(item);
    }
    Ok(prepared)
}

/// Converts a claimed remote upload into validated [`BoardAttachmentData`].
///
/// # Errors
/// Returns an error if the uploaded metadata or decoded content fails board attachment checks.
pub(crate) fn from_upload(upload: crate::uploads::Upload) -> Result<BoardAttachmentData> {
    let bytes = if upload.mime.starts_with("image/") {
        upload.bytes
    } else {
        i64::try_from(upload.content.len())?
    };
    let item = BoardAttachmentData {
        name: upload.name,
        mime: upload.mime,
        bytes,
        content: upload.content,
    };
    validate_attachment_data(&item)?;
    Ok(item)
}

/// Parses a `board_posts.attachments` JSON array into typed [`BoardPostAttachment`] entries.
///
/// # Errors
/// Returns an error if `raw` is not valid JSON matching `Vec<BoardPostAttachment>`.
pub fn parse_attachments_json(raw: &str) -> Result<Vec<BoardPostAttachment>> {
    if raw.trim().is_empty() || raw.trim() == "[]" {
        return Ok(Vec::new());
    }
    serde_json::from_str(raw).context("公告板附件元数据格式无效")
}

/// Persists validated attachment snapshots into `board_post_files` and updates `board_posts.attachments`.
///
/// # Errors
/// Returns an error if the post does not exist, combined attachments exceed 16 files / 32 MiB,
/// any item fails validation, or SQLite writes fail.
pub fn save_post_attachments(
    db: &Connection,
    post_id: i64,
    files: &[BoardAttachmentData],
) -> Result<Vec<BoardPostAttachment>> {
    ensure!(post_id > 0, "无效的公告板帖子编号");
    let existing_raw: String = db
        .query_row(
            "SELECT attachments FROM board_posts WHERE id = ?1",
            [post_id],
            |r| r.get(0),
        )
        .optional()?
        .context("公告板帖子不存在")?;
    let mut attachments = parse_attachments_json(&existing_raw)?;
    if files.is_empty() {
        return Ok(attachments);
    }

    ensure!(
        attachments.len() + files.len() <= MAX_BOARD_ATTACHMENTS,
        "最多 16 个附件"
    );
    let existing_bytes: i64 = attachments
        .iter()
        .fold(0i64, |acc, item| acc.saturating_add(item.bytes.max(0)));
    let added_bytes = validate_attachment_batch(files)?;
    ensure!(
        existing_bytes.saturating_add(added_bytes) <= MAX_BOARD_ATTACHMENTS_TOTAL_BYTES,
        "附件合计超过 32 MiB"
    );

    let created_at = now();
    let mut insert_stmt = db.prepare_cached(
        "INSERT INTO board_post_files(id, post_id, name, mime, bytes, content, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for file in files {
        let fid = id();
        insert_stmt.execute(params![
            &fid,
            post_id,
            &file.name,
            &file.mime,
            file.bytes,
            &file.content,
            created_at,
        ])?;
        attachments.push(BoardPostAttachment {
            path: format!("{BOARD_FILE_PREFIX}{fid}"),
            name: file.name.clone(),
            mime: file.mime.clone(),
            bytes: file.bytes,
        });
    }

    let attachments_json = serde_json::to_string(&attachments)?;
    db.execute(
        "UPDATE board_posts SET attachments = ?1 WHERE id = ?2",
        params![attachments_json, post_id],
    )?;
    Ok(attachments)
}

/// Fetches a single `board_post_files` snapshot row by ID.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn load_file(db: &Connection, file_id: &str) -> Result<Option<BoardPostFile>> {
    if file_id.trim().is_empty() {
        return Ok(None);
    }
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_FILE_COLUMNS} FROM board_post_files f WHERE f.id = ?1"
    ))?;
    Ok(stmt.query_row([file_id], row_to_post_file).optional()?)
}

/// Fetches a `board_post_files` snapshot row only when its parent post belongs to `requirement`.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn load_file_in_session(
    db: &Connection,
    requirement: &str,
    file_id: &str,
) -> Result<Option<BoardPostFile>> {
    if file_id.trim().is_empty() {
        return Ok(None);
    }
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_FILE_COLUMNS}
         FROM board_post_files f
         JOIN board_posts p ON p.id = f.post_id
         WHERE f.id = ?1 AND p.requirement = ?2"
    ))?;
    Ok(stmt
        .query_row(params![file_id, requirement], row_to_post_file)
        .optional()?)
}

/// Fetches a `board_post_files` snapshot row only when its owning session's repo is in `listed_projects`.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn load_file_for_listed_project(
    db: &Connection,
    file_id: &str,
) -> Result<Option<BoardPostFile>> {
    if file_id.trim().is_empty() {
        return Ok(None);
    }
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_FILE_COLUMNS}
         FROM board_post_files f
         JOIN board_posts p ON p.id = f.post_id
         JOIN sessions s ON s.id = p.requirement
         JOIN listed_projects lp ON lp.root = s.root
         WHERE f.id = ?1"
    ))?;
    Ok(stmt.query_row([file_id], row_to_post_file).optional()?)
}

/// Loads an existing `board-file:<id>` snapshot scoped to `(root, requirement)` for reuse on a new post.
///
/// # Errors
/// Returns an error if the file does not exist in `(root, requirement)` or fails integrity checks.
pub fn load_reused_file(
    db: &Connection,
    root: &str,
    requirement: &str,
    file_id: &str,
) -> Result<BoardAttachmentData> {
    let fid = file_id
        .strip_prefix(BOARD_FILE_PREFIX)
        .unwrap_or(file_id)
        .trim();
    ensure!(!fid.is_empty(), "复用公告板附件标识无效");
    let row: Option<BoardPostFile> = db
        .prepare_cached(&format!(
            "SELECT {BOARD_POST_FILE_COLUMNS}
             FROM board_post_files f
             JOIN board_posts p ON p.id = f.post_id
             JOIN sessions s ON s.id = p.requirement
             WHERE f.id = ?1 AND p.requirement = ?2 AND s.root = ?3"
        ))?
        .query_row(params![fid, requirement, root], row_to_post_file)
        .optional()?;
    let Some(file) = row else {
        bail!("复用公告板附件不存在或无权访问");
    };
    let data = BoardAttachmentData {
        name: file.name,
        mime: file.mime,
        bytes: file.bytes,
        content: file.content,
    };
    validate_attachment_data(&data)?;
    Ok(data)
}

/// Lists all attachment snapshot rows belonging to a single board post in insertion order.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn load_post_files(db: &Connection, post_id: i64) -> Result<Vec<BoardPostFile>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_FILE_COLUMNS}
         FROM board_post_files f
         WHERE f.post_id = ?1
         ORDER BY f.rowid ASC"
    ))?;
    let rows = stmt
        .query_map([post_id], row_to_post_file)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Lists all board attachment snapshot rows across a session (ordered by post ID and insertion order).
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn load_session_files(db: &Connection, requirement: &str) -> Result<Vec<BoardPostFile>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_FILE_COLUMNS}
         FROM board_post_files f
         JOIN board_posts p ON p.id = f.post_id
         WHERE p.requirement = ?1
         ORDER BY p.id ASC, f.rowid ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_post_file)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Imports handoff `board_post_files` snapshots onto a newly inserted `post_id` with fresh IDs,
/// validating every file and rewriting `board_posts.attachments`.
///
/// # Errors
/// Returns an error if any imported file violates attachment limits/content checks or SQLite fails.
pub fn import_post_files(
    db: &Connection,
    post_id: i64,
    files: &[BoardPostFile],
) -> Result<Vec<BoardPostAttachment>> {
    let prepared: Vec<BoardAttachmentData> = files
        .iter()
        .map(|f| BoardAttachmentData {
            name: f.name.clone(),
            mime: f.mime.clone(),
            bytes: f.bytes,
            content: f.content.clone(),
        })
        .collect();
    save_post_attachments(db, post_id, &prepared)
}

/// Checks whether `file_id` exists in `board_post_files`, optionally constrained to `root` and/or `requirement`.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn file_exists_in_scope(
    db: &Connection,
    file_id: &str,
    root: Option<&str>,
    requirement: Option<&str>,
) -> Result<bool> {
    if file_id.trim().is_empty() {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM board_post_files f
            JOIN board_posts p ON p.id = f.post_id
            JOIN sessions s ON s.id = p.requirement
            WHERE f.id = ?1
              AND (?2 IS NULL OR s.root = ?2)
              AND (?3 IS NULL OR p.requirement = ?3)
        )",
        params![file_id, root, requirement],
        |r| r.get(0),
    )?)
}
