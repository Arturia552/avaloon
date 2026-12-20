use crate::{
    files,
    state::{State, field, id, now},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{fs, io::Write, path::Path, time::Duration};

const FILE_LIMIT: usize = 8 * 1024 * 1024;
const STAGING: &str = "uploaded-files";
pub(crate) const MAX_ATTACHMENTS: usize = 16;
pub(crate) const MAX_TOTAL_BYTES: i64 = 32 * 1024 * 1024;
pub(crate) const REPO_FILE_PREFIX: &str = "repo-file:";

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
    ensure!(len <= FILE_LIMIT, "附件超过 8 MiB");
    let path_name = Path::new(name);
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
    } else {
        ensure!(!declared.starts_with("image/"), "附件类型与内容不符");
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
    ensure!(data.len() <= FILE_LIMIT.div_ceil(3) * 4, "附件超过 8 MiB");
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
    let mut result = Vec::with_capacity(handles.len());
    for handle in handles {
        let handle = handle.as_str().context("上传句柄无效")?;
        if let Some(fid) = handle.strip_prefix(REPO_FILE_PREFIX) {
            let reused = load_reused_file(db, root, requirement, fid)?;
            total = total.saturating_add(reused.bytes);
            ensure!(total <= MAX_TOTAL_BYTES, "附件合计超过 32 MiB");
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
        total = total.saturating_add(size);
        ensure!(total <= MAX_TOTAL_BYTES, "附件合计超过 32 MiB");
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
    Ok(result)
}

pub(crate) fn unlink(st: &State, handle: &str) {
    let _ = fs::remove_file(st.dir.join(STAGING).join(handle));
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
    let entries = match fs::read_dir(dir.join(STAGING)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry
                .metadata()?
                .modified()?
                .elapsed()
                .is_ok_and(|age| age >= ttl)
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM uploads WHERE handle=?)",
                [entry.file_name().to_string_lossy().as_ref()],
                |r| r.get::<_, bool>(0),
            )?
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
