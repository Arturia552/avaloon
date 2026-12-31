use crate::{
    repo,
    state::{State, field, id, rows},
};
use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

pub(super) const PACKAGE_DEFLATE_V2: &str = "package_deflate_v2";

pub(super) struct PreparedMediaUpload {
    pub token: String,
    pub name: String,
    pub mime: String,
    pub source_path: PathBuf,
}

pub(super) struct ExportedSessionPackage {
    pub package: Value,
    pub wants: Vec<String>,
    pub prev_state: String,
    pub media_uploads: Vec<PreparedMediaUpload>,
}

struct RepoExportExtensions {
    repo_memories: Vec<repo::memory::RepoMemory>,
    pet_snapshot: repo::pet::ExportedPetSnapshot,
}

#[derive(Default)]
struct MediaUploadCollector {
    uploads: Vec<PreparedMediaUpload>,
    token_by_source: HashMap<PathBuf, String>,
}

impl MediaUploadCollector {
    fn register(&mut self, source_path: PathBuf, name: String, mime: String) -> String {
        let dedup_key = crate::files::canonicalize_local_path(&source_path)
            .unwrap_or_else(|_| source_path.clone());
        if let Some(existing) = self.token_by_source.get(&dedup_key) {
            return existing.clone();
        }
        let token = format!("media-{}", self.uploads.len() + 1);
        self.token_by_source.insert(dedup_key, token.clone());
        self.uploads.push(PreparedMediaUpload {
            token: token.clone(),
            name,
            mime,
            source_path,
        });
        token
    }
}

fn export_stored_file_entry(
    st: &State,
    file_id: &Value,
    index_key: &str,
    idx: usize,
    name: &str,
    mime: &str,
    content: &str,
    media_uploads: &mut MediaUploadCollector,
) -> Option<Value> {
    if crate::uploads::parse_disk_blob_name(content).is_some() {
        let path = crate::uploads::disk_blob_path(st, content).ok()?;
        let meta = fs::metadata(&path).ok()?;
        if !meta.is_file()
            || meta.len() == 0
            || meta.len() > crate::uploads::MAX_MEDIA_FILE_BYTES as u64
        {
            return None;
        }
        let verified_mime = crate::files::validate_media_file(&path, Path::new(name))
            .or_else(|_| crate::files::validate_media_file(&path, &path))
            .ok()?;
        let upload_name = if crate::files::media_mime(Path::new(name)) == Some(verified_mime) {
            name.to_owned()
        } else {
            let ext = crate::files::canonical_media_ext(&path, verified_mime);
            format!("media.{ext}")
        };
        let token = media_uploads.register(path, upload_name, verified_mime.to_owned());
        let entry_mime = if crate::uploads::is_media_mime(mime) {
            mime
        } else {
            verified_mime
        };
        return Some(json!({
            "id": file_id,
            index_key: idx,
            "name": name,
            "mime": entry_mime,
            "storage": "handoff-media",
            "mediaToken": token,
        }));
    }
    Some(json!({
        "id": file_id,
        index_key: idx,
        "name": name,
        "mime": mime,
        "content": content,
    }))
}

fn prepare_local_media_file(path_obj: &Path) -> Option<(String, i64)> {
    let meta = fs::metadata(path_obj).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > crate::uploads::MAX_MEDIA_FILE_BYTES as u64
    {
        return None;
    }
    let verified_mime = crate::files::validate_media_file(path_obj, path_obj).ok()?;
    let byte_len = i64::try_from(meta.len()).ok()?;
    Some((verified_mime.to_owned(), byte_len))
}

pub(super) fn read_prepared_media_bytes(item: &PreparedMediaUpload) -> Result<Vec<u8>> {
    let meta = fs::metadata(&item.source_path)
        .with_context(|| format!("无法读取待迁移媒体文件 {}", item.name))?;
    ensure!(meta.is_file(), "待迁移媒体不是普通文件: {}", item.name);
    ensure!(
        meta.len() > 0 && meta.len() <= crate::uploads::MAX_MEDIA_FILE_BYTES as u64,
        "待迁移媒体大小超出限制: {}",
        item.name
    );
    let bytes = fs::read(&item.source_path)
        .with_context(|| format!("读取待迁移媒体失败 {}", item.name))?;
    ensure!(
        !bytes.is_empty() && bytes.len() <= crate::uploads::MAX_MEDIA_FILE_BYTES,
        "待迁移媒体大小超出限制: {}",
        item.name
    );
    Ok(bytes)
}

pub(super) fn parse_receive_media_response(resp: &Value, name: &str) -> Result<String> {
    ensure!(resp["ok"] == true, "目标电脑未确认接收媒体附件: {name}");
    let blob = field(resp, "blob")?;
    ensure!(
        crate::uploads::parse_disk_blob_name(blob).is_some(),
        "目标电脑返回的媒体存储标识无效: {name}"
    );
    Ok(blob.to_owned())
}

pub(super) fn apply_uploaded_media_refs(
    package: &mut Value,
    uploaded: &HashMap<String, String>,
) -> Result<()> {
    for key in ["messageFiles", "nativeQueuedFiles"] {
        let Some(entries) = package.get_mut(key).and_then(Value::as_array_mut) else {
            continue;
        };
        for entry in entries {
            if entry["storage"].as_str() != Some("handoff-media") {
                continue;
            }
            let token = entry["mediaToken"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("迁移媒体条目缺少 mediaToken")?;
            let blob = uploaded
                .get(token)
                .with_context(|| format!("缺少已上传媒体映射: {token}"))?;
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("storage".into(), json!("disk-blob-ref"));
                obj.insert("blob".into(), json!(blob));
                obj.remove("mediaToken");
                obj.remove("content");
            }
        }
    }
    Ok(())
}

pub(super) fn encode_session_package_payload(package: &Value) -> Result<(Vec<u8>, bool)> {
    let raw = serde_json::to_vec(package).context("序列化迁移会话数据包失败")?;
    ensure!(
        raw.len() <= avaloon_protocol::STREAM_BYTES,
        "迁移会话数据包超过 56 MiB 上限"
    );
    match avaloon_protocol::compress_raw_deflate(&raw)? {
        Some(compressed) => Ok((compressed, true)),
        None => Ok((raw, false)),
    }
}

fn backfill_worker_metering_event(
    parsed: &mut Value,
    run_provider: Option<&str>,
    run_model: Option<&str>,
) -> bool {
    let mut changed = false;
    let has_provider = parsed
        .get("provider")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.trim().is_empty());
    if !has_provider && let Some(provider) = run_provider {
        parsed["provider"] = json!(provider);
        changed = true;
    }
    let provider = parsed
        .get("provider")
        .and_then(Value::as_str)
        .filter(|p| !p.trim().is_empty())
        .or(run_provider);
    let default_field = match (parsed["kind"].as_str(), provider) {
        (Some("usage"), Some("codex")) if parsed["tokenSource"].is_null() => Some((
            "tokenSource",
            if parsed["usageSnapshot"] == true {
                "thread_delta_snapshot"
            } else {
                "thread_delta"
            },
        )),
        (Some("usage"), Some("antigravity")) if parsed["tokenSource"].is_null() => {
            Some(("tokenSource", "response"))
        }
        (Some("context_usage"), Some("codex"))
            if parsed
                .get("source")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty()) =>
        {
            Some(("source", "estimated"))
        }
        (Some("context_usage"), Some("antigravity"))
            if parsed
                .get("source")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty()) =>
        {
            Some(("source", "reported"))
        }
        _ => None,
    };
    if let Some((key, value)) = default_field {
        parsed[key] = json!(value);
        changed = true;
    }
    if let Some(model) = crate::process::trim_explicit_model(run_model)
        && crate::process::trim_explicit_model(parsed.get("model").and_then(Value::as_str))
            .is_none()
    {
        parsed["model"] = json!(model);
        changed = true;
    }
    changed
}

fn export_repo_extensions(db: &Connection, root: &str) -> Result<RepoExportExtensions> {
    let repo_memories = repo::memory::list(
        db,
        root,
        &repo::memory::RepoMemoryQuery {
            statuses: vec![repo::memory::RepoMemoryStatus::Active],
            limit: Some(repo::memory::MAX_LIST_LIMIT),
            ..Default::default()
        },
    )?;
    let pet_snapshot = repo::pet::export_pet_snapshot(db, root)?;
    Ok(RepoExportExtensions {
        repo_memories,
        pet_snapshot,
    })
}

pub(super) fn export_session_package(
    st: &State,
    root: &str,
    requirement: &str,
) -> Result<ExportedSessionPackage> {
    st.read(|db| {
        let r = repo::session(db, requirement)?;
        ensure!(r["root"] == root, "会话不属于此仓库");
        let prev_state = field(&r, "state")?.to_owned();
        ensure!(
            !matches!(
                prev_state.as_str(),
                "deleting" | "delivering" | "handing_off" | "handed_off"
            ),
            "当前会话状态 ({prev_state}) 不可迁移"
        );
        let mut wants = Vec::new();
        if let Some(base) = r["base"].as_str().filter(|s| !s.is_empty()) {
            wants.push(base.to_owned());
        }
        if let Some(cand) = r["candidate"].as_str().filter(|s| !s.is_empty()) {
            wants.push(cand.to_owned());
        }
        let mut messages = rows(
            db,
            "SELECT id,role,content,attachments,discussion,author_device,author_name,target_task_id,delivery_status,task_instruction,created_at,analysis_duration_ms,
                    analysis_steps AS 'analysis_steps:json',delivery_attempt,correction AS 'correction:json',interrupted
             FROM messages WHERE requirement=? ORDER BY id ASC",
            [requirement],
        )?;
        let mut msg_id_to_idx: HashMap<i64, usize> = HashMap::with_capacity(messages.len());
        for (msg_idx, msg) in messages.iter().enumerate() {
            let msg_id = msg["id"].as_i64().context("缺少消息 ID")?;
            msg_id_to_idx.insert(msg_id, msg_idx);
        }
        let all_files = rows(
            db,
            "SELECT mf.id,mf.message,mf.name,mf.mime,mf.content
             FROM message_files mf JOIN messages m ON m.id=mf.message
             WHERE m.requirement=? ORDER BY m.id ASC, mf.rowid ASC",
            [requirement],
        )?;
        let mut media_uploads = MediaUploadCollector::default();
        let mut message_files = Vec::with_capacity(all_files.len());
        for f in all_files {
            if let Some(mid) = f["message"].as_i64()
                && let Some(&msg_idx) = msg_id_to_idx.get(&mid)
                && let Some(entry) = export_stored_file_entry(
                    st,
                    &f["id"],
                    "messageIndex",
                    msg_idx,
                    f["name"].as_str().unwrap_or("attachment"),
                    f["mime"].as_str().unwrap_or(""),
                    f["content"].as_str().unwrap_or(""),
                    &mut media_uploads,
                )
            {
                message_files.push(entry);
            }
        }
        for (msg_idx, msg) in messages.iter_mut().enumerate() {
            // Convert any local-path attachments into portable message_files entries.
            if let Some(raw_att) = msg["attachments"].as_str()
                && let Ok(mut parsed) = serde_json::from_str::<Vec<Value>>(raw_att)
            {
                let mut rewritten = false;
                for item in &mut parsed {
                    let Some(p) = item["path"].as_str().map(str::to_owned) else {
                        continue;
                    };
                    if p.starts_with("repo-file:") {
                        continue;
                    }
                    let path_obj = Path::new(&p);
                    if !path_obj.is_absolute() || !path_obj.is_file() {
                        continue;
                    }
                    if crate::files::media_mime(path_obj).is_some() {
                        if let Some((mime, byte_len)) = prepare_local_media_file(path_obj) {
                            let fid = id();
                            let name = item["name"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .or_else(|| {
                                    path_obj
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .map(str::to_owned)
                                })
                                .unwrap_or_else(|| "attachment".into());
                            let upload_name = if crate::files::media_mime(Path::new(&name))
                                == Some(mime.as_str())
                            {
                                name.clone()
                            } else {
                                let ext = crate::files::canonical_media_ext(path_obj, &mime);
                                format!("media.{ext}")
                            };
                            let token = media_uploads.register(
                                path_obj.to_path_buf(),
                                upload_name,
                                mime.clone(),
                            );
                            message_files.push(json!({
                                "id": fid,
                                "messageIndex": msg_idx,
                                "name": name,
                                "mime": mime,
                                "storage": "handoff-media",
                                "mediaToken": token,
                            }));
                            item["path"] = json!(format!("repo-file:{fid}"));
                            item["mime"] = json!(mime);
                            item["bytes"] = json!(byte_len);
                            rewritten = true;
                        }
                    } else if let Ok((encoded, mime, _)) = crate::files::content(path_obj) {
                        let fid = id();
                        let name = item["name"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| "attachment".into());
                        message_files.push(json!({
                            "id": fid,
                            "messageIndex": msg_idx,
                            "name": name,
                            "mime": mime,
                            "content": encoded,
                        }));
                        item["path"] = json!(format!("repo-file:{fid}"));
                        rewritten = true;
                    }
                }
                if rewritten {
                    msg["attachments"] = json!(serde_json::to_string(&parsed)?);
                }
            }
        }
        let mut native_queued_messages = rows(
            db,
            "SELECT id,content,attachments,author_device,author_name,target_task_id,created_at
             FROM native_queued_messages WHERE requirement=? ORDER BY id ASC",
            [requirement],
        )?;
        let mut queue_id_to_idx: HashMap<i64, usize> =
            HashMap::with_capacity(native_queued_messages.len());
        for (queue_idx, queued) in native_queued_messages.iter().enumerate() {
            let queue_id = queued["id"].as_i64().context("缺少排队消息 ID")?;
            queue_id_to_idx.insert(queue_id, queue_idx);
        }
        let all_queued_files = rows(
            db,
            "SELECT qf.id,qf.queue_id,qf.name,qf.mime,qf.content
             FROM native_queued_files qf JOIN native_queued_messages q ON q.id=qf.queue_id
             WHERE q.requirement=? ORDER BY q.id ASC, qf.rowid ASC",
            [requirement],
        )?;
        let mut native_queued_files = Vec::with_capacity(all_queued_files.len());
        for f in all_queued_files {
            if let Some(qid) = f["queue_id"].as_i64()
                && let Some(&queue_idx) = queue_id_to_idx.get(&qid)
                && let Some(entry) = export_stored_file_entry(
                    st,
                    &f["id"],
                    "queueIndex",
                    queue_idx,
                    f["name"].as_str().unwrap_or("attachment"),
                    f["mime"].as_str().unwrap_or(""),
                    f["content"].as_str().unwrap_or(""),
                    &mut media_uploads,
                )
            {
                native_queued_files.push(entry);
            }
        }
        for (queue_idx, queued) in native_queued_messages.iter_mut().enumerate() {
            // Convert any local-path attachments into portable native_queued_files entries.
            if let Some(raw_att) = queued["attachments"].as_str()
                && let Ok(mut parsed) = serde_json::from_str::<Vec<Value>>(raw_att)
            {
                let mut rewritten = false;
                for item in &mut parsed {
                    let Some(p) = item["path"].as_str().map(str::to_owned) else {
                        continue;
                    };
                    if p.starts_with("repo-file:") {
                        continue;
                    }
                    let path_obj = Path::new(&p);
                    if !path_obj.is_absolute() || !path_obj.is_file() {
                        continue;
                    }
                    if crate::files::media_mime(path_obj).is_some() {
                        if let Some((stored_mime, byte_len)) = prepare_local_media_file(path_obj) {
                            let fid = id();
                            let name = item["name"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .or_else(|| {
                                    path_obj
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .map(str::to_owned)
                                })
                                .unwrap_or_else(|| "attachment".into());
                            let upload_name = if crate::files::media_mime(Path::new(&name))
                                == Some(stored_mime.as_str())
                            {
                                name.clone()
                            } else {
                                let ext =
                                    crate::files::canonical_media_ext(path_obj, &stored_mime);
                                format!("media.{ext}")
                            };
                            let token = media_uploads.register(
                                path_obj.to_path_buf(),
                                upload_name,
                                stored_mime.clone(),
                            );
                            native_queued_files.push(json!({
                                "id": fid,
                                "queueIndex": queue_idx,
                                "name": name,
                                "mime": stored_mime,
                                "storage": "handoff-media",
                                "mediaToken": token,
                            }));
                            item["path"] = json!(format!("repo-file:{fid}"));
                            item["mime"] = json!(stored_mime);
                            item["bytes"] = json!(byte_len);
                            rewritten = true;
                        }
                    } else if let Ok((encoded, mime, _)) = crate::files::content(path_obj) {
                        let fid = id();
                        let name = item["name"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .or_else(|| {
                                path_obj
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .map(str::to_owned)
                            })
                            .unwrap_or_else(|| "attachment".into());
                        let stored_mime = if !mime.is_empty() {
                            mime
                        } else {
                            item["mime"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("text/plain")
                                .to_owned()
                        };
                        native_queued_files.push(json!({
                            "id": fid,
                            "queueIndex": queue_idx,
                            "name": name,
                            "mime": stored_mime,
                            "content": encoded,
                        }));
                        item["path"] = json!(format!("repo-file:{fid}"));
                        item["mime"] = json!(stored_mime);
                        if item.get("bytes").is_none_or(Value::is_null)
                            && let Ok(bytes) =
                                crate::uploads::message_file_bytes(&stored_mime, &encoded)
                        {
                            item["bytes"] = json!(bytes);
                        }
                        rewritten = true;
                    }
                }
                if rewritten {
                    queued["attachments"] = json!(serde_json::to_string(&parsed)?);
                }
            }
        }
        let tasks = rows(
            db,
            "SELECT id,source,plan_key,definition,ordinal,state,enabled,stage,artifact,error,created_at,fresh_session
             FROM tasks WHERE requirement=? ORDER BY rowid ASC",
            [requirement],
        )?;
        for t in &tasks {
            if t["enabled"] == 1
                && let Some(art) = t["artifact"].as_str().filter(|s| !s.is_empty())
            {
                wants.push(art.to_owned());
            }
        }
        let timeline: Vec<Value> = {
            let mut stmt = db.prepare_cached(
                "SELECT e.id,e.task,e.attempt,e.at,
                        CASE WHEN e.task IS NULL AND e.event->>'$.kind' IN ('coordinator_call','turn_status')
                             THEN json_remove(e.event,'$.thread','$.turnId')
                             ELSE e.event END AS event,
                        (e.task IS NOT NULL AND e.event->>'$.kind' IN ('usage','context_usage')) AS is_metering,
                        r.provider AS run_provider,
                        r.session_model AS run_model
                 FROM timeline e
                 LEFT JOIN task_runs r
                        ON e.task IS NOT NULL
                       AND e.event->>'$.kind' IN ('usage','context_usage')
                       AND r.attempt=e.attempt
                       AND r.task=e.task
                 WHERE e.requirement=? AND coalesce(json_extract(e.event,'$.kind'),'') NOT IN ('acp','thread')
                 ORDER BY e.id ASC",
            )?;
            let mut query = stmt.query([requirement])?;
            let mut out = Vec::new();
            while let Some(row) = query.next()? {
                let id: i64 = row.get(0)?;
                let task: Option<String> = row.get(1)?;
                let attempt: Option<String> = row.get(2)?;
                let at: i64 = row.get(3)?;
                let mut event: Option<String> = row.get(4)?;
                let is_metering: bool = row.get(5)?;
                if is_metering
                    && let Some(raw_event) = event.as_deref()
                    && let Ok(mut parsed) = serde_json::from_str::<Value>(raw_event)
                {
                    let run_provider: Option<String> = row.get(6)?;
                    let run_model: Option<String> = row.get(7)?;
                    if backfill_worker_metering_event(
                        &mut parsed,
                        run_provider.as_deref(),
                        run_model.as_deref(),
                    ) && let Ok(encoded) = serde_json::to_string(&parsed)
                    {
                        event = Some(encoded);
                    }
                }
                out.push(json!({
                    "id": id,
                    "task": task,
                    "attempt": attempt,
                    "at": at,
                    "event": event,
                }));
            }
            out
        };
        let candidate_reviews = rows(
            db,
            "SELECT version,rev,base,candidate,status,summary,findings,error,step,started_at,finished_at,submission
             FROM candidate_reviews WHERE requirement=?",
            [requirement],
        )?;
        let board_posts = repo::board::list_all_posts(db, requirement)?;
        let board_post_files = repo::board::attachments::load_session_files(db, requirement)?;
        let session_capsule = repo::capsule::load_capsule(db, requirement)?;
        let session_observations = repo::capsule::load_active_observations(db, requirement)?;
        let canvases = repo::canvas::export_session_canvases(db, requirement)?;
        let extensions = export_repo_extensions(db, root)?;

        // Map task.source old message ID to messageIndex so foreign keys remap cleanly.
        let mapped_tasks: Vec<Value> = tasks
            .into_iter()
            .map(|mut t| {
                let source_idx = t["source"]
                    .as_i64()
                    .and_then(|sid| msg_id_to_idx.get(&sid).copied());
                t["sourceIndex"] = json!(source_idx);
                t
            })
            .collect();

        let normalized_state = match prev_state.as_str() {
            "running" | "building" | "handing_off" => {
                if r["candidate"].is_string() {
                    "artifact_ready"
                } else {
                    "stopped"
                }
            }
            other => other,
        };
        let mut exported_session = r.clone();
        exported_session["state"] = json!(normalized_state);

        let pkg = json!({
            "session": exported_session,
            "messages": messages,
            "messageFiles": message_files,
            "nativeQueuedMessages": native_queued_messages,
            "nativeQueuedFiles": native_queued_files,
            "tasks": mapped_tasks,
            "timeline": timeline,
            "candidateReviews": candidate_reviews,
            "boardPosts": board_posts,
            "boardPostFiles": board_post_files,
            "repoMemories": extensions.repo_memories,
            "sessionCapsule": session_capsule,
            "sessionObservations": session_observations,
            "canvases": canvases,
            "petSnapshot": extensions.pet_snapshot,
        });
        Ok(ExportedSessionPackage {
            package: pkg,
            wants,
            prev_state,
            media_uploads: media_uploads.uploads,
        })
    })
}
