use super::{
    export::PACKAGE_DEFLATE_V2,
    git_bundle::{
        ensure_listed_repo, ensure_listed_repo_in_db, ensure_repo_identity, repo_has_commit,
        unbundle_into_repo,
    },
    hydration::truncate_exact_chars,
    remap::{
        remap_capsule_inline_refs, remap_inline_refs, remap_observation_source_ref, remap_sources,
        remap_watermark,
    },
    transfer::decode_payload_bytes,
};
use crate::{
    project::git,
    repo,
    state::{State, field, id, now},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

struct HandoffMediaBlobGuard<'a> {
    st: &'a State,
    blobs: Vec<String>,
    disarmed: bool,
}

impl<'a> HandoffMediaBlobGuard<'a> {
    fn new(st: &'a State) -> Self {
        Self {
            st,
            blobs: Vec::new(),
            disarmed: false,
        }
    }

    fn track(&mut self, pointer: String) {
        if crate::uploads::parse_disk_blob_name(&pointer).is_some()
            && !self.blobs.contains(&pointer)
        {
            self.blobs.push(pointer);
        }
    }

    fn track_package_refs(&mut self, pkg: &Value) {
        for key in ["messageFiles", "nativeQueuedFiles"] {
            for entry in pkg.get(key).and_then(Value::as_array).into_iter().flatten() {
                if entry["storage"].as_str() == Some("disk-blob-ref")
                    && let Some(pointer) = entry["blob"].as_str()
                {
                    self.track(pointer.to_owned());
                }
            }
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for HandoffMediaBlobGuard<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            for blob in &self.blobs {
                let referenced = self
                    .st
                    .read_snapshot(|db| {
                        Ok(db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM message_files WHERE content = ?1)
                             OR EXISTS(SELECT 1 FROM native_queued_files WHERE content = ?1)",
                            [blob],
                            |r| r.get::<_, bool>(0),
                        )?)
                    })
                    .unwrap_or(true);
                if !referenced {
                    crate::uploads::remove_disk_blob(self.st, blob);
                }
            }
        }
    }
}

struct CandidateWorktreeGuard<'a> {
    root: &'a Path,
    dir: Option<PathBuf>,
}

impl<'a> CandidateWorktreeGuard<'a> {
    fn new(root: &'a Path) -> Self {
        Self { root, dir: None }
    }

    fn track(&mut self, dir: PathBuf) {
        self.dir = Some(dir);
    }

    fn disarm(&mut self) {
        self.dir = None;
    }
}

impl Drop for CandidateWorktreeGuard<'_> {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            if let Some(dir_str) = dir.to_str() {
                let _ = git(self.root, &["worktree", "remove", "--force", dir_str]);
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

fn materialize_imported_file_content(
    st: &State,
    entry: &Value,
    name: &str,
    mime: &str,
    blob_guard: &mut HandoffMediaBlobGuard<'_>,
) -> Result<Option<String>> {
    match entry["storage"].as_str() {
        Some("disk-blob-ref") => {
            let pointer = entry["blob"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("迁移媒体附件缺少 blob 引用")?;
            ensure!(
                crate::uploads::parse_disk_blob_name(pointer).is_some(),
                "迁移媒体附件存储标识无效"
            );
            let _ = crate::uploads::disk_blob_path(st, pointer)
                .with_context(|| format!("迁移媒体附件不存在: {name}"))?;
            blob_guard.track(pointer.to_owned());
            return Ok(Some(pointer.to_owned()));
        }
        Some("handoff-media") => {
            bail!("迁移媒体附件尚未完成上传: {name}");
        }
        Some("disk-blob") => {
            let raw_content = entry["content"].as_str().unwrap_or("");
            let bytes = STANDARD
                .decode(raw_content)
                .context("迁移媒体附件解码失败")?;
            let (pointer, _, _) =
                crate::uploads::persist_media_bytes(st, &bytes, Path::new(name))?;
            blob_guard.track(pointer.clone());
            return Ok(Some(pointer));
        }
        _ => {}
    }
    let raw_content = entry["content"].as_str().unwrap_or("");
    if crate::uploads::parse_disk_blob_name(raw_content).is_some() {
        return Ok(crate::uploads::disk_blob_path(st, raw_content)
            .ok()
            .map(|_| raw_content.to_owned()));
    }
    if crate::uploads::is_media_mime(mime) && !raw_content.is_empty() {
        let bytes = STANDARD
            .decode(raw_content)
            .context("迁移媒体附件解码失败")?;
        let (pointer, _, _) = crate::uploads::persist_media_bytes(st, &bytes, Path::new(name))?;
        blob_guard.track(pointer.clone());
        return Ok(Some(pointer));
    }
    Ok(Some(raw_content.to_owned()))
}

fn decode_receive_session_payload(
    meta: &Value,
    raw_payload: Option<Vec<u8>>,
) -> Result<(Value, Vec<u8>)> {
    match meta.get("payloadFormat").and_then(Value::as_str) {
        Some(PACKAGE_DEFLATE_V2) => {
            let payload = decode_payload_bytes(meta, raw_payload, "packageBase64")?;
            ensure!(!payload.is_empty(), "迁移会话数据包为空");
            ensure!(
                payload.len() <= avaloon_protocol::STREAM_BYTES,
                "迁移会话数据包超过 56 MiB 上限"
            );
            let compressed = meta
                .get("packageCompressed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let json_bytes = if compressed {
                avaloon_protocol::decompress_raw_deflate(&payload)
                    .context("解压迁移会话数据包失败")?
            } else {
                payload
            };
            let pkg: Value =
                serde_json::from_slice(&json_bytes).context("解析迁移会话数据包失败")?;
            ensure!(pkg.is_object(), "迁移会话数据包格式无效");
            Ok((pkg, Vec::new()))
        }
        Some(other) => bail!("不支持的迁移会话数据格式: {other}"),
        None => {
            let pkg = meta.get("package").context("缺少迁移会话数据包")?.clone();
            let bundle_preloaded = meta
                .get("bundlePreloaded")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let bundle_bytes = if bundle_preloaded {
                Vec::new()
            } else {
                decode_payload_bytes(meta, raw_payload, "bundleBase64")?
            };
            Ok((pkg, bundle_bytes))
        }
    }
}

fn lookup_committed_inbound_receipt(
    st: &State,
    transfer_id: &str,
    canonical_root: &str,
) -> Result<Option<Value>> {
    let row = st.read_snapshot(|db| {
        Ok(db
            .query_row(
                "SELECT root, status, receipt FROM handoff_transfers
                 WHERE transfer_id = ?1 AND direction = 'inbound'",
                [transfer_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?)
    })?;
    let Some((stored_root, status, receipt_raw)) = row else {
        return Ok(None);
    };
    if status != "committed" {
        return Ok(None);
    }
    ensure!(stored_root == canonical_root, "迁移记录与目标仓库不匹配");
    let receipt = match receipt_raw.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str(raw).context("解析已提交迁移回执失败")?
        }
        _ => json!({
            "ok": true,
            "transferId": transfer_id,
            "targetRoot": canonical_root,
        }),
    };
    Ok(Some(receipt))
}

fn import_repo_extensions(
    db: &Connection,
    target_root: &str,
    requirement: &str,
    pkg: &Value,
    board_post_ids: &HashMap<i64, i64>,
) -> Result<()> {
    if let Some(raw_pet) = pkg.get("petSnapshot").filter(|v| !v.is_null()) {
        let pet_snapshot: repo::pet::ExportedPetSnapshot =
            serde_json::from_value(raw_pet.clone())
                .context("迁移会话中的 petSnapshot 格式无效")?;
        repo::pet::merge_pet_snapshot(db, target_root, &pet_snapshot)?;
    }

    if let Some(raw_memories) = pkg.get("repoMemories").filter(|v| !v.is_null()) {
        let mut memories: Vec<repo::memory::RepoMemory> =
            serde_json::from_value(raw_memories.clone())
                .context("迁移会话中的 repoMemories 格式无效")?;
        memories.retain(|mem| mem.status == repo::memory::RepoMemoryStatus::Active);
        for mem in &mut memories {
            if mem.source_session_id.as_deref() == Some(requirement) {
                mem.source_post_id = mem
                    .source_post_id
                    .and_then(|old_pid| board_post_ids.get(&old_pid).copied());
            } else {
                mem.source_post_id = None;
            }
        }
        let _ = repo::memory::merge_handoff_memories(db, target_root, &memories)?;
    }
    Ok(())
}

pub(crate) fn receive_bundle(
    st: &Arc<State>,
    meta: &Value,
    raw_bundle: Option<Vec<u8>>,
) -> Result<Value> {
    if let Some(tid) = meta.get("transferId").filter(|v| !v.is_null()) {
        let tid_str = tid.as_str().context("transferId 无效")?.trim();
        ensure!(!tid_str.is_empty(), "transferId 不能为空");
    }
    let target_root = field(meta, "targetRoot")?;
    let canonical_root = ensure_listed_repo(st, target_root)?;
    let branch = meta
        .get("branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let base = meta
        .get("base")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let bundle_bytes = decode_payload_bytes(meta, raw_bundle, "bundleBase64")?;
    ensure!(
        bundle_bytes.len() <= avaloon_protocol::STREAM_BYTES,
        "增量 git bundle 超过 56 MiB 上限"
    );
    let root_path = Path::new(&canonical_root);
    ensure!(root_path.is_dir(), "目标仓库路径不存在: {canonical_root}");

    let gate = st.gate("handoff-bundle", &canonical_root);
    let _guard = gate.lock().expect("handoff bundle lock poisoned");
    unbundle_into_repo(root_path, &bundle_bytes, branch, base)?;

    Ok(json!({
        "ok": true,
        "targetRoot": canonical_root,
        "bundleApplied": true,
    }))
}

pub(crate) fn receive_media(
    st: &Arc<State>,
    meta: &Value,
    raw_media: Option<Vec<u8>>,
) -> Result<Value> {
    let name = field(meta, "name")?.trim();
    ensure!(
        !name.is_empty() && name.len() <= 255 && !name.chars().any(char::is_control),
        "媒体文件名无效"
    );
    let declared_mime = match meta.get("mime") {
        None | Some(Value::Null) => "",
        Some(v) => v.as_str().context("媒体类型无效")?.trim(),
    };
    ensure!(
        declared_mime.len() <= 255 && !declared_mime.chars().any(char::is_control),
        "媒体类型无效"
    );
    if !declared_mime.is_empty() {
        ensure!(
            crate::uploads::is_media_mime(declared_mime),
            "不支持的媒体类型: {declared_mime}"
        );
    }
    let media_bytes = decode_payload_bytes(meta, raw_media, "mediaBase64")?;
    ensure!(!media_bytes.is_empty(), "媒体附件内容为空");
    ensure!(
        media_bytes.len() <= crate::uploads::MAX_MEDIA_FILE_BYTES,
        "媒体附件超过 50 MiB"
    );
    let validation_name = if crate::files::media_mime(Path::new(name)).is_some() {
        PathBuf::from(name)
    } else if let Some(ext) = crate::files::media_ext_for_mime(declared_mime) {
        PathBuf::from(format!("media.{ext}"))
    } else {
        bail!("不支持的媒体文件扩展名: {name}");
    };
    let verified_mime = crate::files::validate_media_header(&media_bytes, &validation_name)?;
    ensure!(
        declared_mime.is_empty() || declared_mime == verified_mime,
        "媒体类型与内容不符"
    );
    let (pointer, stored_mime, bytes) =
        crate::uploads::persist_media_bytes(st, &media_bytes, &validation_name)?;
    Ok(json!({
        "ok": true,
        "blob": pointer,
        "mime": stored_mime,
        "bytes": bytes,
    }))
}

pub(crate) fn receive_session(
    st: &Arc<State>,
    meta: &Value,
    raw_payload: Option<Vec<u8>>,
) -> Result<Value> {
    let source_pc_id = field(meta, "sourcePcId")?;
    let raw_target_root = field(meta, "targetRoot")?;
    let canonical_root = ensure_listed_repo(st, raw_target_root)?;
    let target_root = canonical_root.as_str();
    let transfer_id = match meta.get("transferId") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v.as_str().context("transferId 无效")?.trim();
            (!s.is_empty()).then_some(s)
        }
    };
    let run_verify = meta
        .get("runVerify")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(tid) = transfer_id
        && let Some(receipt) = lookup_committed_inbound_receipt(st, tid, target_root)?
    {
        return Ok(receipt);
    }

    let root_path = Path::new(target_root);
    ensure!(root_path.is_dir(), "目标仓库路径不存在: {target_root}");

    let (pkg, bundle_bytes) = decode_receive_session_payload(meta, raw_payload)?;
    let mut media_blob_guard = HandoffMediaBlobGuard::new(st);
    media_blob_guard.track_package_refs(&pkg);
    let sess = pkg.get("session").context("缺少迁移会话记录")?;
    let requirement = field(sess, "id")?;
    let branch = sess["branch"].as_str().unwrap_or("main");
    let base = sess["base"].as_str().unwrap_or("");
    let candidate = sess["candidate"].as_str().filter(|s| !s.is_empty());

    let gate = st.gate("session", requirement);
    let _guard = gate.lock().expect("session lock poisoned");

    if let Some(tid) = transfer_id
        && let Some(receipt) = lookup_committed_inbound_receipt(st, tid, target_root)?
    {
        return Ok(receipt);
    }

    unbundle_into_repo(root_path, &bundle_bytes, Some(branch), Some(base))?;
    if !base.is_empty() {
        ensure!(
            repo_has_commit(root_path, base),
            "导入增量 bundle 后仍缺少基线提交 {base}"
        );
    }
    let _ = repo::cleanup_delivery(st, target_root, requirement, None);

    let mut worktree_guard = CandidateWorktreeGuard::new(root_path);
    let mut cand_worktree: Option<(String, PathBuf)> = None;
    if let Some(cand_sha) = candidate {
        ensure!(
            repo_has_commit(root_path, cand_sha),
            "导入增量 bundle 后仍缺少候选提交 {cand_sha}"
        );
        let wid = id();
        let dir = repo::worktree_dir(st, root_path, "handoff", "candidate", &wid);
        fs::create_dir_all(dir.parent().context("缺少工作区父目录")?)?;
        let dir_str = dir.to_str().context("候选工作区路径无效")?;
        git(
            root_path,
            &["worktree", "add", "--detach", dir_str, cand_sha],
        )?;
        worktree_guard.track(dir.clone());
        cand_worktree = Some((wid, dir));
    }

    let rev = sess["rev"].as_i64().unwrap_or(0);
    let goal = sess["goal"].as_str().unwrap_or("新仓库会话");
    let state = sess["state"].as_str().unwrap_or("draft");
    let plan = sess.get("plan").and_then(Value::as_str);
    let question_str = match sess.get("question") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(serde_json::to_string(other)?),
    };
    let error = sess.get("error").and_then(Value::as_str);
    let read_flag = |key: &str| {
        sess.get(key).and_then(|v| {
            v.as_i64()
                .map(|n| i64::from(n != 0))
                .or_else(|| v.as_bool().map(i64::from))
        })
    };
    let legacy_skip = read_flag("skip_verification").unwrap_or(0);
    let skip_module_verification = read_flag("skip_module_verification").unwrap_or(legacy_skip);
    let skip_full_verification = read_flag("skip_full_verification").unwrap_or(legacy_skip);
    let reviewer_enabled = sess["reviewer_enabled"].as_i64().unwrap_or(0);
    let lead_config = sess["lead_config"]
        .as_str()
        .unwrap_or(r#"{"provider":"codex","model":null,"effort":null}"#);
    let worker_config = sess["worker_config"]
        .as_str()
        .unwrap_or(r#"{"provider":"codex","model":null,"effort":null}"#);
    let reviewer_config = match sess.get("reviewer_config") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => {
            let parsed: crate::AgentConfig =
                serde_json::from_str(s).context("迁移会话中的 reviewer_config 格式无效")?;
            Some(serde_json::to_string(&parsed)?)
        }
        Some(other) => {
            let parsed: crate::AgentConfig = serde_json::from_value(other.clone())
                .context("迁移会话中的 reviewer_config 格式无效")?;
            Some(serde_json::to_string(&parsed)?)
        }
    };
    let dir_str = cand_worktree
        .as_ref()
        .and_then(|(_, d)| d.to_str().map(str::to_owned));

    let checksum = crate::state::json_hash(&json!({
        "requirement": requirement,
        "rev": rev,
        "candidate": candidate,
        "targetRoot": target_root,
    }))?;
    let mut receipt = json!({
        "ok": true,
        "targetRoot": target_root,
        "requirement": requirement,
        "rev": rev,
        "candidate": candidate,
        "checksum": checksum,
    });
    if let Some(tid) = transfer_id {
        receipt["transferId"] = json!(tid);
    }
    let receipt_json = serde_json::to_string(&receipt)?;

    let _ = ensure_repo_identity(st, root_path);
    let removed = st.write(target_root, |db| {
        ensure_listed_repo_in_db(db, target_root)?;
        db.execute(
            "INSERT OR IGNORE INTO projects(root) VALUES(?)",
            [target_root],
        )?;
        db.execute(
            "INSERT INTO sessions(
               id,root,goal,state,rev,analyzing,analysis,plan,question,error,branch,base,candidate,dir,
               skip_module_verification,skip_full_verification,reviewer_enabled,lead_config,worker_config,reviewer_config,
               handoff_to_pc,handoff_from_pc
             ) VALUES(?,?,?,?,?,0,NULL,?,?,?,?,?,?,?,?,?,?,?,?,?,NULL,?)
             ON CONFLICT(id) DO UPDATE SET
               root=excluded.root,
               goal=excluded.goal,
               state=excluded.state,
               rev=excluded.rev,
               analyzing=0,
               analysis=NULL,
               analysis_started_at=NULL,
               plan=excluded.plan,
               question=excluded.question,
               error=excluded.error,
               branch=excluded.branch,
               base=excluded.base,
               candidate=excluded.candidate,
               dir=excluded.dir,
               skip_module_verification=excluded.skip_module_verification,
               skip_full_verification=excluded.skip_full_verification,
               reviewer_enabled=excluded.reviewer_enabled,
               lead_config=excluded.lead_config,
               worker_config=excluded.worker_config,
               reviewer_config=excluded.reviewer_config,
               handoff_to_pc=NULL,
               handoff_from_pc=excluded.handoff_from_pc",
            params![
                requirement,
                target_root,
                goal,
                state,
                rev,
                plan,
                question_str,
                error,
                branch,
                base,
                candidate,
                dir_str,
                skip_module_verification,
                skip_full_verification,
                reviewer_enabled,
                lead_config,
                worker_config,
                reviewer_config,
                source_pc_id,
            ],
        )?;

        db.execute(
            "DELETE FROM session_canvases WHERE requirement=?",
            [requirement],
        )?;
        db.execute(
            "DELETE FROM session_capsules WHERE requirement=?",
            [requirement],
        )?;
        db.execute(
            "DELETE FROM session_observations WHERE requirement=?",
            [requirement],
        )?;
        db.execute("DELETE FROM board_cursors WHERE requirement=?", [requirement])?;
        db.execute("DELETE FROM board_posts WHERE requirement=?", [requirement])?;
        db.execute("DELETE FROM worktrees WHERE requirement=?", [requirement])?;
        db.execute("DELETE FROM tasks WHERE requirement=?", [requirement])?;
        db.execute(
            "DELETE FROM native_queued_messages WHERE requirement=?",
            [requirement],
        )?;
        db.execute("DELETE FROM messages WHERE requirement=?", [requirement])?;
        db.execute("DELETE FROM timeline WHERE requirement=?", [requirement])?;
        db.execute(
            "DELETE FROM candidate_reviews WHERE requirement=?",
            [requirement],
        )?;

        let mut inserted_msg_ids = Vec::new();
        let mut message_ids = HashMap::new();
        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO messages(requirement,role,content,attachments,discussion,author_device,author_name,target_task_id,delivery_status,task_instruction,created_at,analysis_duration_ms,analysis_steps,delivery_attempt,correction,interrupted)
                 VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?;
            for m in pkg["messages"].as_array().into_iter().flatten() {
                let disc_str = match m.get("discussion") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(other) => Some(serde_json::to_string(other)?),
                };
                let mut correction = m.get("correction").filter(|c| c.is_object()).cloned();
                if let Some(record) = &mut correction {
                    remap_sources(record, &message_ids)?;
                }
                let status = match m["delivery_status"].as_str() {
                    Some("agentReceived")
                        if correction.as_ref().is_some_and(|c| c["result"].is_null()) =>
                    {
                        Some("queuedForNextRun")
                    }
                    status => status,
                };
                let interrupted = m
                    .get("interrupted")
                    .and_then(|v| {
                        v.as_i64()
                            .map(|n| i64::from(n != 0))
                            .or_else(|| v.as_bool().map(i64::from))
                    })
                    .unwrap_or(0);
                stmt.execute(params![
                    requirement,
                    m["role"].as_str().unwrap_or("user"),
                    m["content"].as_str().unwrap_or(""),
                    m["attachments"].as_str().unwrap_or("[]"),
                    disc_str,
                    m.get("author_device").and_then(Value::as_str),
                    m.get("author_name").and_then(Value::as_str),
                    m["target_task_id"].as_str(),
                    status,
                    m["task_instruction"].as_str(),
                    m.get("created_at").and_then(Value::as_i64),
                    m.get("analysis_duration_ms").and_then(Value::as_i64),
                    m.get("analysis_steps").filter(|steps| steps.is_array()),
                    m["delivery_attempt"].as_str(),
                    correction,
                    interrupted,
                ])?;
                let new_id = db.last_insert_rowid();
                inserted_msg_ids.push(new_id);
                if let Some(old) = m["id"].as_i64() {
                    message_ids.insert(old, new_id);
                }
            }
        }
        if let Some(raw) = question_str.as_deref()
            && let Ok(mut question) = serde_json::from_str::<Value>(raw)
            && question["sourceMessages"].is_array()
        {
            remap_sources(&mut question, &message_ids)?;
            db.execute(
                "UPDATE sessions SET question=? WHERE id=?",
                params![question, requirement],
            )?;
        }

        {
            let mut stmt = db.prepare_cached(
                "INSERT OR REPLACE INTO message_files(id,message,name,mime,content) VALUES(?,?,?,?,?)",
            )?;
            for mf in pkg["messageFiles"].as_array().into_iter().flatten() {
                if let Some(idx) = mf["messageIndex"].as_u64().map(|n| n as usize)
                    && let Some(&new_mid) = inserted_msg_ids.get(idx)
                {
                    let name = mf["name"].as_str().unwrap_or("file");
                    let mime = mf["mime"].as_str().unwrap_or("");
                    if let Some(stored_content) = materialize_imported_file_content(
                        st,
                        mf,
                        name,
                        mime,
                        &mut media_blob_guard,
                    )? {
                        stmt.execute(params![
                            field(mf, "id")?,
                            new_mid,
                            name,
                            mime,
                            stored_content,
                        ])?;
                    }
                }
            }
        }

        let mut inserted_queue_ids = Vec::new();
        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO native_queued_messages(requirement,content,attachments,author_device,author_name,target_task_id,created_at)
                 VALUES(?,?,?,?,?,?,?)",
            )?;
            for q in pkg
                .get("nativeQueuedMessages")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                stmt.execute(params![
                    requirement,
                    q["content"].as_str().unwrap_or(""),
                    q["attachments"].as_str().unwrap_or("[]"),
                    q.get("author_device")
                        .or_else(|| q.get("authorDevice"))
                        .and_then(Value::as_str),
                    q.get("author_name")
                        .or_else(|| q.get("authorName"))
                        .and_then(Value::as_str),
                    q.get("target_task_id")
                        .or_else(|| q.get("targetTaskId"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty()),
                    q.get("created_at")
                        .or_else(|| q.get("createdAt"))
                        .and_then(Value::as_i64)
                        .unwrap_or_else(now),
                ])?;
                inserted_queue_ids.push(db.last_insert_rowid());
            }
        }
        {
            let mut stmt = db.prepare_cached(
                "INSERT OR REPLACE INTO native_queued_files(id,queue_id,requirement,name,mime,content)
                 VALUES(?,?,?,?,?,?)",
            )?;
            for qf in pkg
                .get("nativeQueuedFiles")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(idx) = qf["queueIndex"].as_u64().map(|n| n as usize)
                    && let Some(&new_qid) = inserted_queue_ids.get(idx)
                {
                    let name = qf["name"].as_str().unwrap_or("file");
                    let mime = qf["mime"].as_str().unwrap_or("");
                    if let Some(stored_content) = materialize_imported_file_content(
                        st,
                        qf,
                        name,
                        mime,
                        &mut media_blob_guard,
                    )? {
                        stmt.execute(params![
                            field(qf, "id")?,
                            new_qid,
                            requirement,
                            name,
                            mime,
                            stored_content,
                        ])?;
                    }
                }
            }
        }

        let mut imported_task_ids = HashSet::new();
        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO tasks(
                   id,requirement,source,plan_key,definition,ordinal,state,enabled,stage,
                   current_attempt,artifact,dir,error,created_at,fresh_session
                 ) VALUES(?,?,?,?,?,?,?,?,?,NULL,?,NULL,?,?,1)",
            )?;
            for t in pkg["tasks"].as_array().into_iter().flatten() {
                let task_id = field(t, "id")?;
                let mapped_source = t["sourceIndex"]
                    .as_u64()
                    .and_then(|idx| inserted_msg_ids.get(idx as usize).copied());
                let task_state = match t["state"].as_str().unwrap_or("stopped") {
                    "running" | "waiting" | "sleeping" => "stopped",
                    other => other,
                };
                stmt.execute(params![
                    task_id,
                    requirement,
                    mapped_source,
                    field(t, "plan_key")?,
                    field(t, "definition")?,
                    t["ordinal"].as_i64().unwrap_or(0),
                    task_state,
                    t["enabled"].as_i64().unwrap_or(1),
                    t["stage"].as_str().unwrap_or("已迁入"),
                    t.get("artifact").and_then(Value::as_str),
                    t.get("error").and_then(Value::as_str),
                    t["created_at"].as_i64().unwrap_or_else(now),
                ])?;
                imported_task_ids.insert(task_id.to_owned());
            }
        }

        let mut board_post_ids: HashMap<i64, i64> = HashMap::new();
        if let Some(raw_posts) = pkg.get("boardPosts").filter(|v| !v.is_null()) {
            let mut posts: Vec<repo::board::BoardPost> =
                serde_json::from_value(raw_posts.clone())
                    .context("迁移会话中的 boardPosts 格式无效")?;
            posts.sort_by_key(|post| post.id);
            board_post_ids.reserve(posts.len());
            let mut pending_links: Vec<(i64, Option<i64>, Option<i64>)> = Vec::new();
            {
                let mut stmt = db.prepare_cached(
                    "INSERT INTO board_posts(
                        requirement, rev, author_kind, author_task_id, author_key, author_attempt,
                        kind, body, mentions, reply_to, supersedes, pinned, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                     RETURNING id",
                )?;
                for post in posts {
                    let author_key = post.author_key.trim();
                    ensure!(!author_key.is_empty(), "迁移公告板帖子缺少 authorKey");
                    let body = post.body.trim();
                    ensure!(!body.is_empty(), "迁移公告板帖子内容不能为空");
                    let author_task_id = post
                        .author_task_id
                        .as_deref()
                        .filter(|tid| imported_task_ids.contains(*tid));
                    let mapped_reply = post
                        .reply_to
                        .and_then(|old| board_post_ids.get(&old).copied());
                    let mapped_supersedes = post
                        .supersedes
                        .and_then(|old| board_post_ids.get(&old).copied());
                    let mentions_json = serde_json::to_string(&post.mentions)?;
                    let new_id: i64 = stmt.query_row(
                        params![
                            requirement,
                            post.rev.max(0),
                            post.author_kind.as_str(),
                            author_task_id,
                            author_key,
                            post.author_attempt.as_deref(),
                            post.kind.as_str(),
                            body,
                            mentions_json,
                            mapped_reply,
                            mapped_supersedes,
                            i64::from(post.pinned),
                            post.created_at,
                        ],
                        |r| r.get(0),
                    )?;
                    board_post_ids.insert(post.id, new_id);
                    let needs_reply_fixup = post.reply_to.is_some() && mapped_reply.is_none();
                    let needs_sup_fixup =
                        post.supersedes.is_some() && mapped_supersedes.is_none();
                    if needs_reply_fixup || needs_sup_fixup {
                        pending_links.push((new_id, post.reply_to, post.supersedes));
                    }
                }
            }
            if !pending_links.is_empty() {
                let mut update_stmt = db.prepare_cached(
                    "UPDATE board_posts SET reply_to = ?1, supersedes = ?2 WHERE id = ?3",
                )?;
                for (new_id, old_reply, old_sup) in pending_links {
                    let mapped_reply = old_reply
                        .and_then(|old| board_post_ids.get(&old).copied())
                        .filter(|&mapped| mapped != new_id);
                    let mapped_sup = old_sup
                        .and_then(|old| board_post_ids.get(&old).copied())
                        .filter(|&mapped| mapped != new_id);
                    update_stmt.execute(params![mapped_reply, mapped_sup, new_id])?;
                }
            }
        }

        if let Some(raw_files) = pkg.get("boardPostFiles").filter(|v| !v.is_null()) {
            let files: Vec<repo::board::BoardPostFile> =
                serde_json::from_value(raw_files.clone())
                    .context("迁移会话中的 boardPostFiles 格式无效")?;
            let mut files_by_post: HashMap<i64, Vec<repo::board::BoardPostFile>> = HashMap::new();
            for file in files {
                if let Some(&new_post_id) = board_post_ids.get(&file.post_id) {
                    files_by_post.entry(new_post_id).or_default().push(file);
                }
            }
            let mut post_ids: Vec<i64> = files_by_post.keys().copied().collect();
            post_ids.sort_unstable();
            for new_post_id in post_ids {
                if let Some(post_files) = files_by_post.remove(&new_post_id) {
                    repo::board::attachments::import_post_files(db, new_post_id, &post_files)?;
                }
            }
        }

        if let Some(raw_canvases) = pkg.get("canvases").filter(|v| !v.is_null()) {
            let canvases: Vec<repo::canvas::ExportedCanvas> =
                serde_json::from_value(raw_canvases.clone())
                    .context("迁移会话中的 canvases 格式无效")?;
            repo::canvas::import_session_canvases(
                db,
                target_root,
                requirement,
                &canvases,
                &message_ids,
            )?;
        }

        if let Some((ref wid, ref dir)) = cand_worktree {
            db.execute(
                "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES(?,?,?,?,?)",
                params![wid, requirement, dir.to_str(), base, candidate],
            )?;
        }

        let mut timeline_ids: HashMap<i64, i64> = HashMap::new();
        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO timeline(requirement,task,attempt,at,event) VALUES(?,?,?,?,?)",
            )?;
            for ev in pkg["timeline"].as_array().into_iter().flatten() {
                let event_raw = match ev.get("event") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => serde_json::to_string(other)?,
                    None => continue,
                };
                stmt.execute(params![
                    requirement,
                    ev.get("task").and_then(Value::as_str),
                    ev.get("attempt").and_then(Value::as_str),
                    ev["at"].as_i64().unwrap_or_else(now),
                    event_raw,
                ])?;
                let new_id = db.last_insert_rowid();
                if let Some(old_id) = ev.get("id").and_then(Value::as_i64) {
                    timeline_ids.insert(old_id, new_id);
                }
            }
        }

        if let Some(raw_capsule) = pkg.get("sessionCapsule").filter(|v| !v.is_null()) {
            let mut record: repo::capsule::SessionCapsuleRecord =
                serde_json::from_value(raw_capsule.clone())
                    .context("迁移会话中的 sessionCapsule 格式无效")?;
            let source_wm = record.watermarks.max_with(record.capsule.watermarks);
            let remapped_wm = repo::capsule::CapsuleWatermarks {
                message_id: remap_watermark(source_wm.message_id, &message_ids),
                post_id: remap_watermark(source_wm.post_id, &board_post_ids),
                timeline_id: remap_watermark(source_wm.timeline_id, &timeline_ids),
            };
            record.watermarks = remapped_wm;
            record.capsule.watermarks = remapped_wm;
            remap_capsule_inline_refs(
                &mut record.capsule,
                &message_ids,
                &board_post_ids,
                &timeline_ids,
            );
            let capsule_json = serde_json::to_string(&record.capsule)?;
            db.execute(
                "INSERT INTO session_capsules(
                    requirement, version, watermark_message_id, watermark_post_id,
                    watermark_timeline_id, source, capsule, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    requirement,
                    record.version.max(1),
                    remapped_wm.message_id,
                    remapped_wm.post_id,
                    remapped_wm.timeline_id,
                    record.source.as_str(),
                    capsule_json,
                    record.updated_at.max(0),
                ],
            )?;
        }

        if let Some(raw_observations) = pkg.get("sessionObservations").filter(|v| !v.is_null()) {
            let mut observations: Vec<repo::capsule::SessionObservation> =
                serde_json::from_value(raw_observations.clone())
                    .context("迁移会话中的 sessionObservations 格式无效")?;
            observations.retain(|obs| obs.superseded_by_capsule_version.is_none());
            observations.sort_by_key(|obs| obs.id);
            let mut stmt = db.prepare_cached(
                "INSERT INTO session_observations(
                    requirement, kind, priority, source_type, source_ref, content,
                    superseded_by_capsule_version, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7)",
            )?;
            let mut seen_refs: HashSet<(repo::capsule::ObservationSourceType, String)> =
                HashSet::new();
            let mut seen_unkeyed: HashSet<(
                repo::capsule::ObservationKind,
                repo::capsule::ObservationSourceType,
                String,
            )> = HashSet::new();
            for obs in observations {
                let remapped_ref = remap_observation_source_ref(
                    obs.source_type,
                    obs.source_ref.as_deref(),
                    &message_ids,
                    &board_post_ids,
                    &timeline_ids,
                );
                let remapped_content = remap_inline_refs(
                    &obs.content,
                    &message_ids,
                    &board_post_ids,
                    &timeline_ids,
                );
                let normalized = remapped_content.replace("\r\n", "\n").replace('\r', "\n");
                let trimmed = normalized.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let content = truncate_exact_chars(trimmed, repo::capsule::MAX_OBSERVATION_CHARS);
                if let Some(ref sref) = remapped_ref {
                    if !seen_refs.insert((obs.source_type, sref.clone())) {
                        continue;
                    }
                } else if !seen_unkeyed.insert((obs.kind, obs.source_type, content.clone())) {
                    continue;
                }
                stmt.execute(params![
                    requirement,
                    obs.kind.as_str(),
                    obs.priority.as_str(),
                    obs.source_type.as_str(),
                    remapped_ref.as_deref(),
                    content,
                    obs.created_at.max(0),
                ])?;
            }
        }

        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO candidate_reviews(
                   version,requirement,rev,base,candidate,status,summary,findings,error,step,started_at,finished_at,submission
                 ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?;
            for cr in pkg["candidateReviews"].as_array().into_iter().flatten() {
                stmt.execute(params![
                    field(cr, "version")?,
                    requirement,
                    cr["rev"].as_i64().unwrap_or(rev),
                    cr["base"].as_str().unwrap_or(base),
                    cr["candidate"].as_str().unwrap_or(""),
                    cr["status"].as_str().unwrap_or("succeeded"),
                    cr.get("summary").and_then(Value::as_str),
                    cr["findings"].as_str().unwrap_or("[]"),
                    cr.get("error").and_then(Value::as_str),
                    cr.get("step").and_then(Value::as_str),
                    cr.get("started_at").and_then(Value::as_i64),
                    cr.get("finished_at").and_then(Value::as_i64),
                    cr.get("submission").and_then(Value::as_str),
                ])?;
            }
        }

        import_repo_extensions(db, target_root, requirement, &pkg, &board_post_ids)?;

        repo::log(
            db,
            requirement,
            None,
            None,
            &json!({
                "kind": "handoff",
                "direction": "inbound",
                "sourcePcId": source_pc_id,
            }),
        )?;

        if let Some(tid) = transfer_id {
            db.execute(
                "INSERT INTO handoff_transfers(
                    transfer_id, direction, requirement, root, peer_pc_id, prev_state, status, receipt, updated_at
                 ) VALUES (?1, 'inbound', ?2, ?3, ?4, NULL, 'committed', ?5, ?6)
                 ON CONFLICT(transfer_id) DO UPDATE SET
                    status = 'committed',
                    receipt = excluded.receipt,
                    updated_at = excluded.updated_at",
                params![tid, requirement, target_root, source_pc_id, receipt_json, now()],
            )?;
        }

        repo::coordinator::storage::reset_for_handoff(db, requirement)
    })?;
    worktree_guard.disarm();
    media_blob_guard.disarm();
    repo::coordinator::cleanup(st, removed);

    let _ = repo::refresh_meta(st, target_root);
    st.notify("*");
    st.notify("attention");
    drop(_guard);

    if run_verify && candidate.is_some() {
        repo::trigger_verify(st, target_root, requirement)?;
    }

    Ok(receipt)
}
