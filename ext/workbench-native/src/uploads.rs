use crate::{
    files,
    state::{State, field, id, now},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const FILE_LIMIT: usize = 8 * 1024 * 1024;
const STAGING: &str = "uploaded-files";
const RECALLED_STAGING: &str = "recalled-files";
pub(crate) const MEDIA_DIR: &str = "media-files";
pub(crate) const DISK_BLOB_PREFIX: &str = "disk-blob:";
pub(crate) const MAX_FILE_BYTES: usize = FILE_LIMIT;
pub(crate) const MAX_MEDIA_FILE_BYTES: usize = 50 * 1024 * 1024;
pub(crate) const MAX_ATTACHMENTS: usize = 16;
pub(crate) const MAX_TOTAL_BYTES: i64 = 32 * 1024 * 1024;
pub(crate) const MAX_MEDIA_TOTAL_BYTES: i64 = 128 * 1024 * 1024;
pub(crate) const REPO_FILE_PREFIX: &str = "repo-file:";
pub(crate) const MOBILE_UPLOAD_PREFIX: &str = "mobile-upload/";

pub(crate) fn is_media_mime(mime: &str) -> bool {
    files::is_media_mime(mime)
}

pub(crate) fn max_single_file_bytes_for_mime(mime: &str) -> usize {
    if is_media_mime(mime) {
        MAX_MEDIA_FILE_BYTES
    } else {
        MAX_FILE_BYTES
    }
}

pub(crate) fn max_total_bytes(has_media: bool) -> i64 {
    if has_media {
        MAX_MEDIA_TOTAL_BYTES
    } else {
        MAX_TOTAL_BYTES
    }
}

pub(crate) fn total_limit_error(has_media: bool) -> &'static str {
    if has_media {
        "附件合计超过 128 MiB"
    } else {
        "附件合计超过 32 MiB"
    }
}

pub(crate) fn single_limit_error(mime: &str) -> &'static str {
    if is_media_mime(mime) {
        "媒体附件超过 50 MiB"
    } else {
        "附件超过 8 MiB"
    }
}

pub(crate) fn parse_disk_blob_name(content: &str) -> Option<&str> {
    let name = content.strip_prefix(DISK_BLOB_PREFIX)?;
    if name.is_empty() || name.len() > 140 || name.contains(['/', '\\']) || name.contains("..") {
        return None;
    }
    let (stem, ext) = name.split_once('.')?;
    if stem.is_empty()
        || stem.len() > 128
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    if !(2..=5).contains(&ext.len())
        || !ext
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return None;
    }
    Some(name)
}

pub(crate) fn disk_blob_path(st: &State, content: &str) -> Result<PathBuf> {
    let name = parse_disk_blob_name(content).context("媒体存储标识无效")?;
    let media_dir = st.dir.join(MEDIA_DIR);
    let path = media_dir.join(name);
    let meta = fs::symlink_metadata(&path).context("媒体文件不存在")?;
    ensure!(!meta.file_type().is_symlink() && meta.is_file(), "媒体文件无效");
    let canon_dir = files::canonicalize_local_path(&media_dir)?;
    let canon_path = files::canonicalize_local_path(&path)?;
    ensure!(
        files::canonical_path_within(&canon_dir, &canon_path),
        "媒体路径越界"
    );
    Ok(path)
}

pub(crate) fn persist_media_from_file(
    st: &State,
    src: &Path,
    name: &Path,
) -> Result<(String, String, i64)> {
    let meta = fs::metadata(src).with_context(|| format!("无法读取音视频 {}", src.display()))?;
    ensure!(meta.is_file(), "附件不是普通文件");
    let size = meta.len();
    ensure!(size > 0, "附件内容为空");
    ensure!(size <= MAX_MEDIA_FILE_BYTES as u64, "媒体附件超过 50 MiB");
    let mime = files::validate_media_file(src, name)?;
    let ext = files::canonical_media_ext(name, mime);
    let media_dir = st.dir.join(MEDIA_DIR);
    fs::create_dir_all(&media_dir)?;
    let mut src_file = fs::File::open(src)?;
    let mut temp = tempfile::NamedTempFile::new_in(&media_dir)?;
    let copied = std::io::copy(&mut src_file, &mut temp)?;
    ensure!(
        copied > 0 && copied <= MAX_MEDIA_FILE_BYTES as u64,
        "媒体附件超过 50 MiB"
    );
    let file_name = format!("{}.{ext}", id());
    temp.persist_noclobber(media_dir.join(&file_name))?;
    Ok((
        format!("{DISK_BLOB_PREFIX}{file_name}"),
        mime.to_owned(),
        i64::try_from(copied)?,
    ))
}

pub(crate) fn persist_media_bytes(
    st: &State,
    bytes: &[u8],
    name: &Path,
) -> Result<(String, String, i64)> {
    ensure!(!bytes.is_empty(), "附件内容为空");
    ensure!(bytes.len() <= MAX_MEDIA_FILE_BYTES, "媒体附件超过 50 MiB");
    let mime = files::validate_media_header(bytes, name)?;
    let ext = files::canonical_media_ext(name, mime);
    let media_dir = st.dir.join(MEDIA_DIR);
    fs::create_dir_all(&media_dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(&media_dir)?;
    temp.write_all(bytes)?;
    let file_name = format!("{}.{ext}", id());
    temp.persist_noclobber(media_dir.join(&file_name))?;
    Ok((
        format!("{DISK_BLOB_PREFIX}{file_name}"),
        mime.to_owned(),
        i64::try_from(bytes.len())?,
    ))
}

pub(crate) fn remove_disk_blob(st: &State, content: &str) {
    if let Some(name) = parse_disk_blob_name(content) {
        let _ = fs::remove_file(st.dir.join(MEDIA_DIR).join(name));
    }
}

fn declared_media_mime_matches(declared: &str, expected: &str) -> bool {
    let trimmed = declared.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("application/octet-stream") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == expected {
        return true;
    }
    match expected {
        "audio/mpeg" => matches!(lower.as_str(), "audio/mp3" | "audio/x-mpeg"),
        "audio/wav" => matches!(lower.as_str(), "audio/x-wav" | "audio/wave" | "audio/vnd.wave"),
        "audio/mp4" => matches!(lower.as_str(), "audio/x-m4a" | "audio/m4a"),
        "audio/aac" => matches!(lower.as_str(), "audio/x-aac" | "audio/aacp"),
        "audio/ogg" => matches!(lower.as_str(), "application/ogg"),
        "audio/opus" => matches!(lower.as_str(), "audio/ogg" | "application/ogg"),
        "audio/flac" => matches!(lower.as_str(), "audio/x-flac"),
        "video/mp4" => matches!(lower.as_str(), "video/x-m4v"),
        "video/quicktime" => matches!(lower.as_str(), "video/mp4"),
        "video/x-matroska" => matches!(lower.as_str(), "video/matroska"),
        _ => false,
    }
}

pub(crate) fn upload_bytes(
    st: &State,
    device: &str,
    name: &str,
    declared: &str,
    bytes: Vec<u8>,
) -> Result<Value> {
    ensure!(
        !name.is_empty()
            && name.len() <= 255
            && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
            && !name.chars().any(char::is_control)
            && !matches!(name, "." | ".."),
        "附件名称无效"
    );
    ensure!(
        declared.len() <= 255 && !declared.chars().any(char::is_control),
        "附件类型无效"
    );
    let len = bytes.len();
    let path_name = Path::new(name);
    let expected_media_mime = files::media_mime(path_name);
    if expected_media_mime.is_some() {
        ensure!(len <= MAX_MEDIA_FILE_BYTES, "媒体附件超过 50 MiB");
    } else {
        ensure!(len <= FILE_LIMIT, "附件超过 8 MiB");
    }
    let dir = st.dir.join(STAGING);
    fs::create_dir_all(&dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    temp.write_all(&bytes)?;
    let mime = if let Some(image_mime) = files::image_mime(path_name) {
        ensure!(
            image::guess_format(&bytes).is_ok_and(|format| format.to_mime_type() == image_mime),
            "附件类型与内容不符"
        );
        ensure!(
            declared.is_empty() || declared == "application/octet-stream" || declared == image_mime,
            "附件类型与内容不符"
        );
        files::validate_image(std::io::Cursor::new(&bytes), path_name)?;
        image_mime
    } else if let Some(media_mime) = expected_media_mime {
        ensure!(
            declared_media_mime_matches(declared, media_mime),
            "附件类型与内容不符"
        );
        files::validate_media_header(&bytes, path_name)?
    } else {
        ensure!(
            !declared.starts_with("image/")
                && !declared.starts_with("audio/")
                && !declared.starts_with("video/"),
            "附件类型与内容不符"
        );
        let (content, _, _) = files::decode(path_name, bytes)?;
        ensure!(!content.contains('\0'), "附件类型与内容不符");
        if declared.is_empty() {
            "text/plain"
        } else {
            declared
        }
    };
    let handle = id();
    let path = dir.join(&handle);
    temp.persist_noclobber(&path)?;
    let saved = st.write_silent(|db| {
        db.execute(
            "INSERT INTO uploads(handle,device,name,mime,bytes,created_at) VALUES(?,?,?,?,?,?)",
            params![handle, device, name, mime, len as i64, now()],
        )?;
        Ok(())
    });
    if let Err(e) = saved {
        let _ = fs::remove_file(path);
        return Err(e);
    }
    Ok(json!({"handle":handle}))
}

pub(crate) fn upload(st: &State, device: &str, body: &Value) -> Result<Value> {
    let name = field(body, "name")?;
    let declared = field(body, "mime")?;
    let data = field(body, "data")?;
    let max_bytes = if files::media_mime(Path::new(name)).is_some() {
        MAX_MEDIA_FILE_BYTES
    } else {
        FILE_LIMIT
    };
    ensure!(
        data.len() <= max_bytes.div_ceil(3) * 4,
        if max_bytes == MAX_MEDIA_FILE_BYTES {
            "媒体附件超过 50 MiB"
        } else {
            "附件超过 8 MiB"
        }
    );
    let bytes = STANDARD.decode(data)?;
    upload_bytes(st, device, name, declared, bytes)
}

pub(crate) fn discard(st: &State, device: &str, body: &Value) -> Result<Value> {
    let handle = field(body, "handle")?;
    st.write_silent(|db| {
        ensure!(
            db.execute(
                "DELETE FROM uploads WHERE handle=? AND device=?",
                [handle, device]
            )? == 1,
            "上传句柄无效"
        );
        Ok(())
    })?;
    unlink(st, handle);
    Ok(json!({}))
}

pub(crate) struct Upload {
    pub handle: Option<String>,
    pub name: String,
    pub content: String,
    pub mime: String,
    pub bytes: i64,
}

pub(crate) fn message_file_bytes(mime: &str, content: &str) -> Result<i64> {
    let len = if mime.starts_with("image/") {
        STANDARD
            .decode(content)
            .context("复用图片附件内容无效")?
            .len()
    } else {
        content.len()
    };
    Ok(i64::try_from(len)?)
}

pub(crate) fn message_file_bytes_with_state(st: &State, mime: &str, content: &str) -> Result<i64> {
    if parse_disk_blob_name(content).is_some() || is_media_mime(mime) {
        let path = disk_blob_path(st, content)?;
        let len = fs::metadata(&path)
            .with_context(|| format!("无法读取媒体附件 {}", path.display()))?
            .len();
        return Ok(i64::try_from(len)?);
    }
    message_file_bytes(mime, content)
}

#[allow(dead_code)]
pub(crate) fn decode_stored_file_bytes(mime: &str, content: &str) -> Result<Vec<u8>> {
    if mime.starts_with("image/") {
        STANDARD.decode(content).context("存储图片附件内容无效")
    } else {
        Ok(content.as_bytes().to_vec())
    }
}

#[allow(dead_code)]
pub(crate) fn decode_stored_file_bytes_with_state(
    st: &State,
    mime: &str,
    content: &str,
) -> Result<Vec<u8>> {
    if parse_disk_blob_name(content).is_some() || is_media_mime(mime) {
        let path = disk_blob_path(st, content)?;
        let meta = fs::metadata(&path)?;
        ensure!(
            meta.len() <= MAX_MEDIA_FILE_BYTES as u64,
            "媒体附件超过 50 MiB"
        );
        return fs::read(&path).context("读取存储媒体附件失败");
    }
    decode_stored_file_bytes(mime, content)
}

#[allow(dead_code)]
pub(crate) fn format_mobile_upload_path(handle: &str, bytes: i64, name: &str) -> String {
    let safe_bytes = bytes.max(0);
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let cleaned = if leaf.is_empty() { handle } else { leaf };
    format!("{MOBILE_UPLOAD_PREFIX}{handle}/{safe_bytes}/{cleaned}")
}

fn image_ext_for_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        _ => "png",
    }
}

fn sanitize_recalled_leaf(name: &str, mime: &str) -> String {
    let raw = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let mut cleaned: String = raw
        .chars()
        .map(|ch| {
            if matches!(
                ch,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '%'
            ) || ch.is_control()
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_owned();
    if cleaned.is_empty() || matches!(cleaned.as_str(), "." | "..") {
        cleaned = "attachment".to_owned();
    }
    if mime.starts_with("image/") && files::image_mime(Path::new(&cleaned)).is_none() {
        cleaned.push('.');
        cleaned.push_str(image_ext_for_mime(mime));
    } else if is_media_mime(mime)
        && files::media_mime(Path::new(&cleaned)).is_none()
        && let Some(ext) = files::media_ext_for_mime(mime)
    {
        cleaned.push('.');
        cleaned.push_str(ext);
    }
    const MAX_LEAF_BYTES: usize = 128;
    if cleaned.len() > MAX_LEAF_BYTES {
        let ext = Path::new(&cleaned)
            .extension()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && s.len() <= 16)
            .map(str::to_owned);
        if let Some(ext) = ext {
            let budget = MAX_LEAF_BYTES.saturating_sub(ext.len() + 1);
            let stem_end = cleaned.floor_char_boundary(budget);
            let stem = cleaned[..stem_end].trim_end_matches(['.', ' ']);
            let stem = if stem.is_empty() { "attachment" } else { stem };
            cleaned = format!("{stem}.{ext}");
        } else {
            let end = cleaned.floor_char_boundary(MAX_LEAF_BYTES);
            cleaned.truncate(end);
            cleaned = cleaned.trim_end_matches(['.', ' ']).to_owned();
            if cleaned.is_empty() {
                cleaned = "attachment".to_owned();
            }
        }
    }
    cleaned
}

#[allow(dead_code)]
pub(crate) struct StagedRecalledUpload {
    pub handle: String,
    pub name: String,
    pub disk_path: PathBuf,
}

#[allow(dead_code)]
pub(crate) fn stage_recalled_upload(
    db: &Connection,
    st: &State,
    device: &str,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<StagedRecalledUpload> {
    let max_bytes = max_single_file_bytes_for_mime(mime);
    ensure!(bytes.len() <= max_bytes, single_limit_error(mime));
    let effective_mime = if mime.trim().is_empty() {
        "text/plain"
    } else {
        mime.trim()
    };
    ensure!(
        effective_mime.len() <= 255 && !effective_mime.chars().any(char::is_control),
        "附件类型无效"
    );
    let safe_name = sanitize_recalled_leaf(name, effective_mime);
    let dir = st.dir.join(STAGING);
    fs::create_dir_all(&dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    temp.write_all(bytes)?;
    let handle = id();
    let disk_path = dir.join(&handle);
    temp.persist_noclobber(&disk_path)?;
    if let Err(err) = db.execute(
        "INSERT INTO uploads(handle,device,name,mime,bytes,created_at) VALUES(?,?,?,?,?,?)",
        params![
            handle,
            device,
            safe_name,
            effective_mime,
            i64::try_from(bytes.len())?,
            now()
        ],
    ) {
        let _ = fs::remove_file(&disk_path);
        return Err(err.into());
    }
    Ok(StagedRecalledUpload {
        handle,
        name: safe_name,
        disk_path,
    })
}

#[allow(dead_code)]
pub(crate) fn stage_recalled_media_from_blob(
    db: &Connection,
    st: &State,
    device: &str,
    name: &str,
    mime: &str,
    blob_path: &Path,
) -> Result<(StagedRecalledUpload, i64)> {
    ensure!(is_media_mime(mime), "文件不是音视频");
    let meta = fs::metadata(blob_path)?;
    ensure!(meta.is_file(), "媒体文件无效");
    let size = meta.len();
    ensure!(size <= MAX_MEDIA_FILE_BYTES as u64, "媒体附件超过 50 MiB");
    let effective_mime = mime.trim();
    ensure!(
        effective_mime.len() <= 255 && !effective_mime.chars().any(char::is_control),
        "附件类型无效"
    );
    let safe_name = sanitize_recalled_leaf(name, effective_mime);
    let dir = st.dir.join(STAGING);
    fs::create_dir_all(&dir)?;
    let mut src_file = fs::File::open(blob_path)?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    let copied = std::io::copy(&mut src_file, &mut temp)?;
    ensure!(copied <= MAX_MEDIA_FILE_BYTES as u64, "媒体附件超过 50 MiB");
    let handle = id();
    let disk_path = dir.join(&handle);
    temp.persist_noclobber(&disk_path)?;
    let byte_len = i64::try_from(copied)?;
    if let Err(err) = db.execute(
        "INSERT INTO uploads(handle,device,name,mime,bytes,created_at) VALUES(?,?,?,?,?,?)",
        params![handle, device, safe_name, effective_mime, byte_len, now()],
    ) {
        let _ = fs::remove_file(&disk_path);
        return Err(err.into());
    }
    Ok((
        StagedRecalledUpload {
            handle,
            name: safe_name,
            disk_path,
        },
        byte_len,
    ))
}

#[allow(dead_code)]
pub(crate) struct MaterializedRecalledFile {
    pub file_path: PathBuf,
    pub parent_dir: PathBuf,
}

#[allow(dead_code)]
pub(crate) fn materialize_recalled_file(
    st: &State,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<MaterializedRecalledFile> {
    let max_bytes = max_single_file_bytes_for_mime(mime);
    ensure!(bytes.len() <= max_bytes, single_limit_error(mime));
    let safe_name = sanitize_recalled_leaf(name, mime);
    let parent_dir = st.dir.join(RECALLED_STAGING).join(id());
    fs::create_dir_all(&parent_dir)?;
    let file_path = parent_dir.join(&safe_name);
    if let Err(err) = fs::write(&file_path, bytes) {
        let _ = fs::remove_dir_all(&parent_dir);
        return Err(err.into());
    }
    Ok(MaterializedRecalledFile {
        file_path,
        parent_dir,
    })
}

#[allow(dead_code)]
pub(crate) fn materialize_recalled_media_from_blob(
    st: &State,
    name: &str,
    mime: &str,
    blob_path: &Path,
) -> Result<(MaterializedRecalledFile, i64)> {
    ensure!(is_media_mime(mime), "文件不是音视频");
    let meta = fs::metadata(blob_path)?;
    ensure!(meta.is_file(), "媒体文件无效");
    let size = meta.len();
    ensure!(size <= MAX_MEDIA_FILE_BYTES as u64, "媒体附件超过 50 MiB");
    let safe_name = sanitize_recalled_leaf(name, mime);
    let parent_dir = st.dir.join(RECALLED_STAGING).join(id());
    fs::create_dir_all(&parent_dir)?;
    let file_path = parent_dir.join(&safe_name);
    let copied = match fs::copy(blob_path, &file_path) {
        Ok(n) => n,
        Err(err) => {
            let _ = fs::remove_dir_all(&parent_dir);
            return Err(err.into());
        }
    };
    Ok((
        MaterializedRecalledFile {
            file_path,
            parent_dir,
        },
        i64::try_from(copied)?,
    ))
}

#[allow(dead_code)]
pub(crate) fn load_reused_file(
    db: &Connection,
    root: &str,
    requirement: &str,
    fid: &str,
) -> Result<Upload> {
    ensure!(!fid.is_empty(), "复用附件标识无效");
    let (name, mime, content): (String, String, String) = db
        .query_row(
            "SELECT f.name, f.mime, f.content
             FROM message_files f
             JOIN messages m ON m.id = f.message
             JOIN sessions s ON s.id = m.requirement
             WHERE f.id = ? AND m.requirement = ? AND s.root = ?",
            params![fid, requirement, root],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .context("复用附件不存在或无权访问")?;
    let bytes = message_file_bytes(&mime, &content)?;
    Ok(Upload {
        handle: None,
        name,
        content,
        mime,
        bytes,
    })
}

pub(crate) fn load_reused_file_with_state(
    db: &Connection,
    st: &State,
    root: &str,
    requirement: &str,
    fid: &str,
) -> Result<Upload> {
    ensure!(!fid.is_empty(), "复用附件标识无效");
    let (name, mime, content): (String, String, String) = db
        .query_row(
            "SELECT f.name, f.mime, f.content
             FROM message_files f
             JOIN messages m ON m.id = f.message
             JOIN sessions s ON s.id = m.requirement
             WHERE f.id = ? AND m.requirement = ? AND s.root = ?",
            params![fid, requirement, root],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .context("复用附件不存在或无权访问")?;
    let bytes = message_file_bytes_with_state(st, &mime, &content)?;
    Ok(Upload {
        handle: None,
        name,
        content,
        mime,
        bytes,
    })
}

pub(crate) fn read_image(
    db: &Connection,
    st: &State,
    device: &str,
    handle: &str,
) -> Result<(String, Vec<u8>)> {
    let (mime, size): (String, i64) = db
        .query_row(
            "SELECT mime,bytes FROM uploads WHERE handle=? AND device=?",
            [handle, device],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .context("上传句柄无效")?;
    ensure!(mime.starts_with("image/"), "文件不是图片");
    let bytes = fs::read(st.dir.join(STAGING).join(handle))?;
    ensure!(bytes.len() as i64 == size, "暂存附件不完整");
    Ok((mime, bytes))
}

pub(crate) fn read_media(
    db: &Connection,
    st: &State,
    device: &str,
    handle: &str,
) -> Result<(String, String, i64, PathBuf)> {
    let (name, mime, size): (String, String, i64) = db
        .query_row(
            "SELECT name,mime,bytes FROM uploads WHERE handle=? AND device=?",
            [handle, device],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .context("上传句柄无效")?;
    ensure!(is_media_mime(&mime), "文件不是音视频");
    let path = st.dir.join(STAGING).join(handle);
    let meta = fs::metadata(&path).context("暂存媒体不存在")?;
    ensure!(meta.is_file() && meta.len() as i64 == size, "暂存附件不完整");
    Ok((name, mime, size, path))
}

// The caller owns the message transaction. A rollback restores every claimed handle.
pub(crate) fn claim(
    db: &Connection,
    st: &State,
    device: &str,
    root: &str,
    requirement: &str,
    body: &Value,
) -> Result<Vec<Upload>> {
    let Some(handles) = body.get("attachments").filter(|v| !v.is_null()) else {
        return Ok(vec![]);
    };
    let handles = handles.as_array().context("附件句柄列表无效")?;
    ensure!(handles.len() <= MAX_ATTACHMENTS, "最多 16 个附件");
    let mut total: i64 = 0;
    let mut has_media = false;
    let mut result = Vec::with_capacity(handles.len());
    let mut created_blobs: Vec<String> = Vec::new();
    let claim_result: Result<()> = (|| {
        for handle in handles {
            let handle = handle.as_str().context("上传句柄无效")?;
            if let Some(fid) = handle.strip_prefix(REPO_FILE_PREFIX) {
                let reused = load_reused_file_with_state(db, st, root, requirement, fid)?;
                if is_media_mime(&reused.mime) {
                    has_media = true;
                }
                total = total.saturating_add(reused.bytes);
                ensure!(total <= MAX_MEDIA_TOTAL_BYTES, "附件合计超过 128 MiB");
                result.push(reused);
                continue;
            }
            let (name, mime, size): (String, String, i64) = db
                .query_row(
                    "DELETE FROM uploads WHERE handle=? AND device=? RETURNING name,mime,bytes",
                    [handle, device],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .context("上传句柄无效")?;
            if is_media_mime(&mime) {
                has_media = true;
                total = total.saturating_add(size);
                ensure!(total <= MAX_MEDIA_TOTAL_BYTES, "附件合计超过 128 MiB");
                let staged_path = st.dir.join(STAGING).join(handle);
                let (content, verified_mime, copied) =
                    persist_media_from_file(st, &staged_path, Path::new(&name))?;
                if copied != size {
                    remove_disk_blob(st, &content);
                    anyhow::bail!("暂存附件不完整");
                }
                created_blobs.push(content.clone());
                result.push(Upload {
                    handle: Some(handle.to_owned()),
                    name,
                    content,
                    mime: verified_mime,
                    bytes: size,
                });
            } else {
                total = total.saturating_add(size);
                ensure!(total <= MAX_MEDIA_TOTAL_BYTES, "附件合计超过 128 MiB");
                let data = fs::read(st.dir.join(STAGING).join(handle))?;
                ensure!(data.len() as i64 == size, "暂存附件不完整");
                let (content, _, _) = files::decode(Path::new(&name), data)?;
                result.push(Upload {
                    handle: Some(handle.to_owned()),
                    name,
                    content,
                    mime,
                    bytes: size,
                });
            }
        }
        ensure!(total <= max_total_bytes(has_media), total_limit_error(has_media));
        Ok(())
    })();
    if let Err(err) = claim_result {
        for blob in &created_blobs {
            remove_disk_blob(st, blob);
        }
        return Err(err);
    }
    Ok(result)
}

pub(crate) fn unlink(st: &State, handle: &str) {
    let _ = fs::remove_file(st.dir.join(STAGING).join(handle));
}

fn is_expired(modified: SystemTime, ttl: Duration) -> bool {
    modified.elapsed().is_ok_and(|age| age >= ttl)
}

fn remove_file_ignoring_not_found(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn remove_dir_all_ignoring_not_found(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn sweep_staging_dir(db: &Connection, dir: &Path, ttl: Duration) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let file_type = match entry.file_type() {
            Ok(ty) => ty,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if !file_type.is_file() {
            continue;
        }
        let modified = match entry.metadata().and_then(|meta| meta.modified()) {
            Ok(modified) => modified,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if is_expired(modified, ttl)
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM uploads WHERE handle=?)",
                [entry.file_name().to_string_lossy().as_ref()],
                |r| r.get::<_, bool>(0),
            )?
        {
            remove_file_ignoring_not_found(&entry.path())?;
        }
    }
    Ok(())
}

fn latest_recalled_subdir_mtime(dir: &Path) -> Result<Option<SystemTime>> {
    let root_mtime = match fs::metadata(dir).and_then(|meta| meta.modified()) {
        Ok(modified) => modified,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut latest_file: Option<SystemTime> = None;
    let mut latest_dir = root_mtime;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = match fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if current == dir {
                    return Ok(None);
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let file_type = match entry.file_type() {
                Ok(ty) => ty,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if file_type.is_symlink() {
                continue;
            }
            let modified = match entry.metadata().and_then(|meta| meta.modified()) {
                Ok(modified) => modified,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if file_type.is_dir() {
                if modified > latest_dir {
                    latest_dir = modified;
                }
                stack.push(entry.path());
            } else if file_type.is_file() {
                latest_file = Some(match latest_file {
                    Some(prev) => prev.max(modified),
                    None => modified,
                });
            }
        }
    }
    Ok(Some(latest_file.unwrap_or(latest_dir)))
}

fn sweep_recalled_dir(dir: &Path, ttl: Duration) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let file_type = match entry.file_type() {
            Ok(ty) => ty,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            if let Some(latest) = latest_recalled_subdir_mtime(&path)?
                && is_expired(latest, ttl)
            {
                remove_dir_all_ignoring_not_found(&path)?;
            }
        } else if file_type.is_file() {
            let modified = match entry.metadata().and_then(|meta| meta.modified()) {
                Ok(modified) => modified,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if is_expired(modified, ttl) {
                remove_file_ignoring_not_found(&path)?;
            }
        }
    }
    Ok(())
}

fn sweep_media_dir(db: &Connection, dir: &Path, ttl: Duration) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let file_type = match entry.file_type() {
            Ok(ty) => ty,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if !file_type.is_file() || file_type.is_symlink() {
            continue;
        }
        let modified = match entry.metadata().and_then(|meta| meta.modified()) {
            Ok(modified) => modified,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if !is_expired(modified, ttl) {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name_str) = file_name.to_str() else {
            continue;
        };
        let pointer = format!("{DISK_BLOB_PREFIX}{name_str}");
        if parse_disk_blob_name(&pointer).is_none() {
            continue;
        }
        let referenced: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM message_files WHERE content = ?1)
                 OR EXISTS(SELECT 1 FROM native_queued_files WHERE content = ?1)",
            [&pointer],
            |r| r.get(0),
        )?;
        if !referenced {
            remove_file_ignoring_not_found(&entry.path())?;
        }
    }
    Ok(())
}

pub(crate) fn sweep(db: &Connection, dir: &Path) -> Result<()> {
    let ttl = Duration::from_secs(24 * 3600);
    let cutoff = now() - ttl.as_millis() as i64;
    let expired = db
        .prepare("DELETE FROM uploads WHERE created_at <= ? RETURNING handle")?
        .query_map([cutoff], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for handle in expired {
        let _ = fs::remove_file(dir.join(STAGING).join(handle));
    }
    sweep_staging_dir(db, &dir.join(STAGING), ttl)?;
    sweep_recalled_dir(&dir.join(RECALLED_STAGING), ttl)?;
    sweep_media_dir(db, &dir.join(MEDIA_DIR), ttl)?;
    Ok(())
}
