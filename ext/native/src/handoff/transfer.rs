use super::{
    git_bundle::{
        RepoIdentity, create_incremental_bundle, ensure_repo_identity, find_target_repo,
        list_local_tips, refresh_repo_identity, repo_has_commit, unbundle_into_repo,
    },
    hydration::truncate_exact_chars,
    remap::{
        remap_capsule_inline_refs, remap_inline_refs, remap_observation_source_ref, remap_sources,
        remap_watermark,
    },
};
use crate::{
    project::{self, git},
    repo,
    state::{State, field, id, now, rows},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::future::BoxFuture;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Decoupled transport interface for peer-to-peer JSON RPCs, binary transfers, and gateway queries.
pub trait PeerTransport: Send + Sync {
    /// Invokes a JSON RPC on a paired remote PC (`peer_id`).
    ///
    /// # Errors
    /// Returns an error if the peer is unreachable, unauthorized, or the remote handler fails.
    fn peer_rpc(&self, st: &State, peer_id: &str, route: &str, body: Value) -> Result<Value>;

    /// Awaits a peer RPC. Synchronous test transports can use the default implementation.
    fn peer_rpc_async<'a>(
        &'a self,
        st: &'a State,
        peer_id: &'a str,
        route: &'a str,
        body: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move { self.peer_rpc(st, peer_id, route, body) })
    }

    /// Sends raw binary bytes alongside JSON metadata to a paired remote PC (`peer_id`).
    ///
    /// # Errors
    /// Returns an error if the upload fails or is rejected by the target peer.
    fn peer_upload(
        &self,
        st: &State,
        peer_id: &str,
        route: &str,
        mut meta: Value,
        bytes: Vec<u8>,
    ) -> Result<Value> {
        if let Some(obj) = meta.as_object_mut() {
            obj.insert("binaryBase64".into(), json!(STANDARD.encode(&bytes)));
        }
        self.peer_rpc(st, peer_id, route, meta)
    }

    fn peer_upload_async<'a>(
        &'a self,
        st: &'a State,
        peer_id: &'a str,
        route: &'a str,
        meta: Value,
        bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move { self.peer_upload(st, peer_id, route, meta, bytes) })
    }

    /// Dispatches a local gateway or peer-pool control route (`/remote/*` or `/peers/*`).
    ///
    /// # Errors
    /// Returns an error if the gateway is unavailable or rejects the request.
    fn gateway_route(&self, st: &State, route: &str, body: Value) -> Result<Value> {
        default_gateway_route(self, st, route, body)
    }

    fn gateway_route_async<'a>(
        &'a self,
        st: &'a State,
        route: &'a str,
        body: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move { self.gateway_route(st, route, body) })
    }

    /// Lists currently online paired owner PCs for cross-PC handoff and overview queries.
    fn online_owner_peers(&self, _st: &State) -> Vec<Value> {
        Vec::new()
    }
}

pub(crate) fn default_gateway_route<T: PeerTransport + ?Sized>(
    transport: &T,
    st: &State,
    route: &str,
    body: Value,
) -> Result<Value> {
    match route {
        r if r.starts_with("/remote/") => crate::gateway::request_route(r, body),
        "/peers/rpc" => {
            let peer_id = field(&body, "peerId")?;
            let inner_route = field(&body, "route")?;
            let inner_body = body.get("body").cloned().unwrap_or_else(|| json!({}));
            transport.peer_rpc(st, peer_id, inner_route, inner_body)
        }
        "/peers/list" | "/peers/overview" => {
            let online = transport.online_owner_peers(st);
            let peers = st.read_snapshot(|db| {
                rows(
                    db,
                    "SELECT pc_id AS pcId,name,host_public_key AS hostPublicKey,relay_url AS relayUrl,
                            direct_endpoints AS 'directEndpoints:json',role,
                            created_at AS createdAt,last_seen_at AS lastSeenAt
                     FROM remote_peers ORDER BY created_at,pc_id",
                    [],
                )
            })?;
            let enriched: Vec<Value> = peers
                .into_iter()
                .map(|mut p| {
                    let pid = p["pcId"].as_str().unwrap_or("").to_owned();
                    let live = online.iter().find(|o| o["pcId"].as_str() == Some(&pid));
                    p["online"] = json!(live.is_some());
                    p["linkMode"] = live
                        .and_then(|o| o.get("linkMode").cloned())
                        .unwrap_or_else(|| json!("offline"));
                    p
                })
                .collect();
            Ok(json!({ "peers": enriched }))
        }
        _ => bail!("远端节点连接池未就绪: {route}"),
    }
}

/// Default transport active until wired to `gateway::PeerPool` or a test transport.
#[derive(Debug, Default, Clone, Copy)]
pub struct OfflinePeerTransport;

impl PeerTransport for OfflinePeerTransport {
    fn peer_rpc(&self, _st: &State, peer_id: &str, route: &str, _body: Value) -> Result<Value> {
        bail!("远端电脑 {peer_id} 当前离线，无法调用 {route}")
    }
}

fn target_peer_id(b: &Value) -> Result<&str> {
    b.get("targetPcId")
        .and_then(Value::as_str)
        .or_else(|| b.get("peerPcId").and_then(Value::as_str))
        .or_else(|| b.get("peerId").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("缺少目标电脑标识 targetPcId")
}

pub(crate) fn decode_payload_bytes(
    meta: &Value,
    raw_binary: Option<Vec<u8>>,
    alt_key: &str,
) -> Result<Vec<u8>> {
    if let Some(bytes) = raw_binary {
        return Ok(bytes);
    }
    if let Some(b64) = meta
        .get(alt_key)
        .and_then(Value::as_str)
        .or_else(|| meta.get("binaryBase64").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
    {
        return Ok(STANDARD.decode(b64)?);
    }
    Ok(Vec::new())
}

pub(crate) fn negotiate_repo(
    st: &State,
    fingerprint: &str,
    root_commit: &str,
    preferred_root: Option<&str>,
    wants_val: &Value,
    refresh_meta: bool,
) -> Result<Value> {
    let target_dir = find_target_repo(st, fingerprint, root_commit, preferred_root)?;
    let mut haves_set: BTreeSet<String> = list_local_tips(&target_dir).into_iter().collect();
    let mut missing = Vec::new();
    for want in wants_val
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if repo_has_commit(&target_dir, want) {
            haves_set.insert(want.to_owned());
        } else {
            missing.push(want.to_owned());
        }
    }
    let target_root = target_dir.to_string_lossy().into_owned();
    if refresh_meta {
        let _ = repo::refresh_meta(st, &target_root);
    }
    Ok(json!({
        "targetRoot": target_root,
        "haves": haves_set.into_iter().collect::<Vec<_>>(),
        "missing": missing,
    }))
}

fn negotiate(st: &State, b: &Value) -> Result<Value> {
    let fingerprint = b["fingerprint"].as_str().unwrap_or("").trim();
    let root_commit = b["rootCommit"].as_str().unwrap_or("").trim();
    let preferred_root = b.get("preferredRoot").and_then(Value::as_str);
    negotiate_repo(
        st,
        fingerprint,
        root_commit,
        preferred_root,
        &b["wants"],
        true,
    )
}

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

fn read_prepared_media_bytes(item: &PreparedMediaUpload) -> Result<Vec<u8>> {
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

fn parse_receive_media_response(resp: &Value, name: &str) -> Result<String> {
    ensure!(resp["ok"] == true, "目标电脑未确认接收媒体附件: {name}");
    let blob = field(resp, "blob")?;
    ensure!(
        crate::uploads::parse_disk_blob_name(blob).is_some(),
        "目标电脑返回的媒体存储标识无效: {name}"
    );
    Ok(blob.to_owned())
}

fn apply_uploaded_media_refs(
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
        let repo_memories = repo::memory::list(
            db,
            root,
            &repo::memory::RepoMemoryQuery {
                statuses: vec![repo::memory::RepoMemoryStatus::Active],
                limit: Some(repo::memory::MAX_LIST_LIMIT),
                ..Default::default()
            },
        )?;
        let session_capsule = repo::capsule::load_capsule(db, requirement)?;
        let session_observations = repo::capsule::load_active_observations(db, requirement)?;
        let canvases = repo::canvas::export_session_canvases(db, requirement)?;
        let pet_snapshot = repo::pet::export_pet_snapshot(db, root)?;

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
            "repoMemories": repo_memories,
            "sessionCapsule": session_capsule,
            "sessionObservations": session_observations,
            "canvases": canvases,
            "petSnapshot": pet_snapshot,
        });
        Ok(ExportedSessionPackage {
            package: pkg,
            wants,
            prev_state,
            media_uploads: media_uploads.uploads,
        })
    })
}

struct TransferRequest {
    requirement: String,
    target_pc_id: String,
    run_verify: bool,
    explicit_target_root: Option<String>,
    explicit_root: Option<String>,
}

impl TransferRequest {
    fn parse(b: &Value) -> Result<Self> {
        Ok(Self {
            requirement: field(b, "requirement")?.to_owned(),
            target_pc_id: target_peer_id(b)?.to_owned(),
            run_verify: b.get("runVerify").and_then(Value::as_bool).unwrap_or(false),
            explicit_target_root: b
                .get("targetRoot")
                .or_else(|| b.get("remoteRoot"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
            explicit_root: b
                .get("root")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
        })
    }
}

struct PreparedTransfer {
    requirement: String,
    target_pc_id: String,
    run_verify: bool,
    root: String,
    local_pc_id: String,
    local_pc_name: String,
    package: Value,
    wants: Vec<String>,
    prev_state: String,
    media_uploads: Vec<PreparedMediaUpload>,
    repo_ident: RepoIdentity,
    preferred_root: Option<String>,
}

fn prepare_transfer_session(st: &Arc<State>, req: TransferRequest) -> Result<PreparedTransfer> {
    let root = match req.explicit_root {
        Some(r) => r,
        None => st.read(|db| {
            Ok(db.query_row(
                "SELECT root FROM sessions WHERE id=?",
                [&req.requirement],
                |row| row.get::<_, String>(0),
            )?)
        })?,
    };

    let (local_pc_id, local_pc_name, _) = st.ensure_local_identity()?;
    ensure!(req.target_pc_id != local_pc_id, "目标电脑不能是当前本机");

    // Stop any running local jobs for this session before freezing single-writer ownership.
    st.cancel(&req.requirement, None);
    st.drain(&req.requirement);

    let gate = st.gate("session", &req.requirement);
    let _guard = gate.lock().expect("session lock poisoned");

    let ExportedSessionPackage {
        package,
        wants,
        prev_state,
        media_uploads,
    } = export_session_package(st, &root, &req.requirement)?;
    let repo_ident = refresh_repo_identity(st, Path::new(&root))?;
    let override_root: Option<String> = st.read(|db| {
        Ok(db
            .query_row(
                "SELECT remote_root FROM peer_repo_overrides WHERE peer_pc_id=? AND local_root=?",
                params![req.target_pc_id, root],
                |r| r.get(0),
            )
            .optional()?)
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='handing_off',analyzing=0,analysis=NULL,analysis_started_at=NULL WHERE id=?",
            [&req.requirement],
        )?;
        Ok(())
    })?;

    // Drop session gate immediately; DB state `handing_off` enforces single-writer exclusion across network I/O.
    Ok(PreparedTransfer {
        requirement: req.requirement,
        target_pc_id: req.target_pc_id,
        run_verify: req.run_verify,
        root,
        local_pc_id,
        local_pc_name,
        package,
        wants,
        prev_state,
        media_uploads,
        repo_ident,
        preferred_root: req.explicit_target_root.or(override_root),
    })
}

fn negotiate_body(prepared: &PreparedTransfer) -> Value {
    let branch = prepared.package["session"]["branch"]
        .as_str()
        .unwrap_or("main");
    json!({
        "fingerprint": prepared.repo_ident.fingerprint,
        "originUrl": prepared.repo_ident.origin_url,
        "rootCommit": prepared.repo_ident.root_commit,
        "preferredRoot": prepared.preferred_root,
        "branch": branch,
        "wants": prepared.wants,
    })
}

fn parse_negotiate_response(neg: &Value) -> Result<(String, Vec<String>)> {
    let target_root = field(neg, "targetRoot")?.to_owned();
    let peer_haves = neg["haves"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    Ok((target_root, peer_haves))
}

fn receive_session_meta(prepared: &mut PreparedTransfer, target_root: &str) -> Value {
    let package = std::mem::take(&mut prepared.package);
    json!({
        "sourcePcId": prepared.local_pc_id,
        "sourcePcName": prepared.local_pc_name,
        "targetRoot": target_root,
        "runVerify": prepared.run_verify,
        "package": package,
    })
}

fn finalize_transfer_session(
    st: &Arc<State>,
    prepared: &PreparedTransfer,
    receipt: Value,
) -> Result<Value> {
    let gate = st.gate("session", &prepared.requirement);
    let _guard = gate.lock().expect("session lock poisoned");
    let current_state = st.read(|db| {
        Ok(db
            .query_row(
                "SELECT state FROM sessions WHERE id=?",
                [&prepared.requirement],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    })?;
    ensure!(
        current_state.as_deref() == Some("handing_off"),
        "会话迁移终态提交失败：当前状态已变为 {}",
        current_state.as_deref().unwrap_or("已删除")
    );
    let target_root = receipt["targetRoot"].as_str().unwrap_or("").to_owned();
    let removed = st.write(&prepared.root, |db| {
        let changed = db.execute(
            "UPDATE sessions SET state='handed_off',handoff_to_pc=?,analyzing=0,analysis=NULL,analysis_started_at=NULL,candidate_run=NULL,dir=NULL WHERE id=? AND state='handing_off'",
            params![prepared.target_pc_id, prepared.requirement],
        )?;
        ensure!(
            changed == 1,
            "会话迁移终态提交失败：会话状态不再为 handing_off"
        );
        repo::log(
            db,
            &prepared.requirement,
            None,
            None,
            &json!({
                "kind": "handoff",
                "direction": "outbound",
                "targetPcId": prepared.target_pc_id,
                "targetRoot": target_root,
            }),
        )?;
        db.execute(
            "DELETE FROM board_cursors WHERE requirement=?",
            [&prepared.requirement],
        )?;
        db.execute(
            "DELETE FROM native_queued_messages WHERE requirement=?",
            [&prepared.requirement],
        )?;
        repo::coordinator::storage::reset_for_handoff(db, &prepared.requirement)
    })?;
    let _ = repo::cleanup_delivery(st, &prepared.root, &prepared.requirement, None);
    drop(_guard);
    repo::coordinator::cleanup(st, removed);
    st.notify("attention");
    Ok(json!({
        "ok": true,
        "requirement": prepared.requirement,
        "targetPcId": prepared.target_pc_id,
        "targetRoot": target_root,
        "state": "handed_off",
        "receipt": receipt,
    }))
}

fn rollback_transfer_session(st: &State, prepared: &PreparedTransfer) {
    let gate = st.gate("session", &prepared.requirement);
    let _guard = gate.lock().expect("session lock poisoned");
    let _ = st.write(&prepared.root, |db| {
        db.execute(
            "UPDATE sessions SET state=? WHERE id=? AND state='handing_off'",
            params![prepared.prev_state, prepared.requirement],
        )?;
        Ok(())
    });
}

pub(crate) async fn transfer_session_async(st: &Arc<State>, b: &Value) -> Result<Value> {
    let req = TransferRequest::parse(b)?;
    let st_prepare = Arc::clone(st);
    let mut prepared =
        tokio::task::spawn_blocking(move || prepare_transfer_session(&st_prepare, req))
            .await
            .context("准备会话迁移线程异常退出")??;

    let transport = st.peer_transport();
    let result: Result<Value> = async {
        let neg = transport
            .peer_rpc_async(
                st,
                &prepared.target_pc_id,
                "/handoff/negotiate",
                negotiate_body(&prepared),
            )
            .await?;
        let (target_root, peer_haves) = parse_negotiate_response(&neg)?;

        let media_uploads = std::mem::take(&mut prepared.media_uploads);
        if !media_uploads.is_empty() {
            let mut uploaded_blobs = HashMap::with_capacity(media_uploads.len());
            for item in media_uploads {
                let media_meta = json!({
                    "name": item.name,
                    "mime": item.mime,
                });
                let media_name = item.name.clone();
                let token = item.token.clone();
                let raw_bytes =
                    tokio::task::spawn_blocking(move || read_prepared_media_bytes(&item))
                        .await
                        .context("读取待迁移媒体线程异常退出")??;
                let resp = transport
                    .peer_upload_async(
                        st,
                        &prepared.target_pc_id,
                        "/handoff/receive-media",
                        media_meta,
                        raw_bytes,
                    )
                    .await?;
                let blob = parse_receive_media_response(&resp, &media_name)?;
                uploaded_blobs.insert(token, blob);
            }
            apply_uploaded_media_refs(&mut prepared.package, &uploaded_blobs)?;
        }

        let bundle_root = PathBuf::from(&prepared.root);
        let bundle_wants = prepared.wants.clone();
        let bundle_bytes = tokio::task::spawn_blocking(move || {
            create_incremental_bundle(&bundle_root, &bundle_wants, &peer_haves)
        })
        .await
        .context("生成会话迁移增量包线程异常退出")??;

        let meta = receive_session_meta(&mut prepared, &target_root);
        let receipt = transport
            .peer_upload_async(
                st,
                &prepared.target_pc_id,
                "/handoff/receive-session",
                meta,
                bundle_bytes,
            )
            .await?;
        ensure!(receipt["ok"] == true, "目标电脑未确认接收会话");
        Ok(receipt)
    }
    .await;

    match result {
        Ok(receipt) => {
            let st_done = Arc::clone(st);
            tokio::task::spawn_blocking(move || {
                finalize_transfer_session(&st_done, &prepared, receipt)
            })
            .await
            .context("提交会话迁移终态线程异常退出")?
        }
        Err(err) => {
            let st_rollback = Arc::clone(st);
            let _ = tokio::task::spawn_blocking(move || {
                rollback_transfer_session(&st_rollback, &prepared);
            })
            .await;
            Err(err)
        }
    }
}

fn transfer_session(st: &Arc<State>, b: &Value) -> Result<Value> {
    let req = TransferRequest::parse(b)?;
    let mut prepared = prepare_transfer_session(st, req)?;

    let transport = st.peer_transport();
    let result = (|| -> Result<Value> {
        let neg = transport.peer_rpc(
            st,
            &prepared.target_pc_id,
            "/handoff/negotiate",
            negotiate_body(&prepared),
        )?;
        let (target_root, peer_haves) = parse_negotiate_response(&neg)?;
        let media_uploads = std::mem::take(&mut prepared.media_uploads);
        if !media_uploads.is_empty() {
            let mut uploaded_blobs = HashMap::with_capacity(media_uploads.len());
            for item in media_uploads {
                let media_meta = json!({
                    "name": item.name,
                    "mime": item.mime,
                });
                let raw_bytes = read_prepared_media_bytes(&item)?;
                let resp = transport.peer_upload(
                    st,
                    &prepared.target_pc_id,
                    "/handoff/receive-media",
                    media_meta,
                    raw_bytes,
                )?;
                let blob = parse_receive_media_response(&resp, &item.name)?;
                uploaded_blobs.insert(item.token, blob);
            }
            apply_uploaded_media_refs(&mut prepared.package, &uploaded_blobs)?;
        }
        let bundle_bytes =
            create_incremental_bundle(Path::new(&prepared.root), &prepared.wants, &peer_haves)?;
        let meta = receive_session_meta(&mut prepared, &target_root);
        let receipt = transport.peer_upload(
            st,
            &prepared.target_pc_id,
            "/handoff/receive-session",
            meta,
            bundle_bytes,
        )?;
        ensure!(receipt["ok"] == true, "目标电脑未确认接收会话");
        Ok(receipt)
    })();

    match result {
        Ok(receipt) => finalize_transfer_session(st, &prepared, receipt),
        Err(err) => {
            rollback_transfer_session(st, &prepared);
            Err(err)
        }
    }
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
    raw_bundle: Option<Vec<u8>>,
) -> Result<Value> {
    let source_pc_id = field(meta, "sourcePcId")?;
    let target_root = field(meta, "targetRoot")?;
    let run_verify = meta
        .get("runVerify")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let pkg = meta.get("package").context("缺少迁移会话数据包")?;
    let mut media_blob_guard = HandoffMediaBlobGuard::new(st);
    media_blob_guard.track_package_refs(pkg);
    let sess = pkg.get("session").context("缺少迁移会话记录")?;
    let requirement = field(sess, "id")?;
    let branch = sess["branch"].as_str().unwrap_or("main");
    let base = sess["base"].as_str().unwrap_or("");
    let candidate = sess["candidate"].as_str().filter(|s| !s.is_empty());

    let bundle_bytes = decode_payload_bytes(meta, raw_bundle, "bundleBase64")?;
    let root_path = Path::new(target_root);
    ensure!(root_path.is_dir(), "目标仓库路径不存在: {target_root}");

    let gate = st.gate("session", requirement);
    let _guard = gate.lock().expect("session lock poisoned");

    unbundle_into_repo(root_path, &bundle_bytes, Some(branch), Some(base))?;
    if !base.is_empty() {
        ensure!(
            repo_has_commit(root_path, base),
            "导入增量 bundle 后仍缺少基线提交 {base}"
        );
    }
    let _ = repo::cleanup_delivery(st, target_root, requirement, None);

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

    let _ = ensure_repo_identity(st, root_path);
    let removed = st.write(target_root, |db| {
        db.execute(
            "INSERT OR IGNORE INTO projects(root) VALUES(?)",
            [target_root],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO listed_projects(root) VALUES(?)",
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
                    Some("agentReceived") if correction.as_ref().is_some_and(|c| c["result"].is_null()) => {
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
            db.execute("UPDATE sessions SET question=? WHERE id=?", params![question, requirement])?;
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
        repo::coordinator::storage::reset_for_handoff(db, requirement)
    })?;
    media_blob_guard.disarm();
    repo::coordinator::cleanup(st, removed);
    st.auth_cache.invalidate_listed_projects();

    let _ = repo::refresh_meta(st, target_root);
    st.notify("*");
    st.notify("attention");
    drop(_guard);

    if run_verify && candidate.is_some() {
        repo::trigger_verify(st, target_root, requirement)?;
    }

    let checksum = crate::state::json_hash(&json!({
        "requirement": requirement,
        "rev": rev,
        "candidate": candidate,
        "targetRoot": target_root,
    }))?;
    Ok(json!({
        "ok": true,
        "targetRoot": target_root,
        "requirement": requirement,
        "rev": rev,
        "candidate": candidate,
        "checksum": checksum,
    }))
}

fn reclaim_session(st: &Arc<State>, b: &Value, remote: bool) -> Result<Value> {
    let requirement = field(b, "requirement")?;
    let run_verify = b.get("runVerify").and_then(Value::as_bool).unwrap_or(false);
    let (local_root, remote_pc_id) = st.read(|db| {
        let r = repo::session(db, requirement)?;
        if let Some(given_root) = b
            .get("root")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            ensure!(r["root"] == given_root, "会话不属于此仓库");
        }
        ensure!(
            r["state"] == "handed_off",
            "该会话当前未被迁移到其他电脑，无需迁回"
        );
        let remote_pc = r["handoff_to_pc"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("缺少会话当前所在的目标电脑记录")?
            .to_owned();
        Ok((field(&r, "root")?.to_owned(), remote_pc))
    })?;

    let (local_pc_id, _, _) = st.ensure_local_identity()?;
    let transport = st.peer_transport();
    let trigger = transport.peer_rpc(
        st,
        &remote_pc_id,
        "/handoff/remote-trigger",
        json!({
            "requirement": requirement,
            "targetPcId": local_pc_id,
            "targetRoot": local_root,
            "runVerify": run_verify,
        }),
    )?;
    ensure!(trigger["ok"] == true, "从远端电脑迁回会话失败");
    let snap = repo::snapshot_response(st, &local_root, &json!({}), remote)?;
    Ok(json!({
        "ok": true,
        "requirement": requirement,
        "reclaimedFromPcId": remote_pc_id,
        "root": local_root,
        "snapshot": snap,
    }))
}

fn send_patch(st: &Arc<State>, b: &Value) -> Result<Value> {
    let root = field(b, "root")?;
    let target_pc_id = target_peer_id(b)?;
    let preview_only = b
        .get("previewOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let explicit_target_root = b
        .get("targetRoot")
        .or_else(|| b.get("remoteRoot"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);

    let (base, sha) = match (
        b.get("base")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty()),
        b.get("candidate")
            .and_then(Value::as_str)
            .or_else(|| b.get("sha").and_then(Value::as_str))
            .filter(|s| !s.is_empty()),
    ) {
        (Some(base), Some(sha)) => (base.to_owned(), sha.to_owned()),
        _ => {
            let requirement = field(b, "requirement")?;
            st.read(|db| {
                let r = repo::session(db, requirement)?;
                ensure!(r["root"] == root, "会话不属于此仓库");
                Ok((
                    field(&r, "base")?.to_owned(),
                    r["candidate"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .context("当前会话没有可投递的候选补丁")?
                        .to_owned(),
                ))
            })?
        }
    };

    let (patch_bytes, files) = project::export_binary_patch(Path::new(root), &base, &sha)?;
    ensure!(!patch_bytes.is_empty(), "所选提交范围没有可投递的代码改动");

    let transport = st.peer_transport();
    let target_root = match explicit_target_root {
        Some(tr) => tr,
        None => {
            let override_root: Option<String> = st.read(|db| {
                Ok(db
                    .query_row(
                        "SELECT remote_root FROM peer_repo_overrides WHERE peer_pc_id=? AND local_root=?",
                        params![target_pc_id, root],
                        |r| r.get(0),
                    )
                    .optional()?)
            })?;
            if let Some(oroot) = override_root {
                oroot
            } else {
                let ident = refresh_repo_identity(st, Path::new(root))?;
                let neg = transport.peer_rpc(
                    st,
                    target_pc_id,
                    "/handoff/negotiate",
                    json!({
                        "fingerprint": ident.fingerprint,
                        "originUrl": ident.origin_url,
                        "rootCommit": ident.root_commit,
                        "wants": [],
                        "allowManagedInit": false,
                    }),
                )?;
                field(&neg, "targetRoot")?.to_owned()
            }
        }
    };

    let (local_pc_id, local_pc_name, _) = st.ensure_local_identity()?;
    let meta = json!({
        "sourcePcId": local_pc_id,
        "sourcePcName": local_pc_name,
        "targetRoot": target_root,
        "base": base,
        "candidate": sha,
        "files": files,
        "previewOnly": preview_only,
    });
    transport.peer_upload(
        st,
        target_pc_id,
        "/handoff/receive-patch",
        meta,
        patch_bytes,
    )
}

pub(crate) fn receive_patch(
    st: &Arc<State>,
    meta: &Value,
    raw_patch: Option<Vec<u8>>,
) -> Result<Value> {
    let target_root = field(meta, "targetRoot")?;
    let preview_only = meta
        .get("previewOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let patch_bytes = decode_payload_bytes(meta, raw_patch, "patchBase64")?;
    let files: Vec<String> = meta["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let root_path = Path::new(target_root);
    ensure!(root_path.is_dir(), "目标仓库路径不存在: {target_root}");
    if preview_only {
        return Ok(json!({
            "ok": true,
            "preview": true,
            "targetRoot": target_root,
            "files": files,
        }));
    }
    let applied = project::apply_patch(root_path, &patch_bytes, Some(&files))?;
    let _ = repo::refresh_meta(st, target_root);
    st.notify(target_root);
    Ok(json!({
        "ok": true,
        "targetRoot": target_root,
        "appliedFiles": applied,
    }))
}

fn map_repo(st: &State, b: &Value) -> Result<Value> {
    let peer_pc_id = target_peer_id(b)?;
    let local_root = field(b, "localRoot")?;
    let remote_root = b
        .get("remoteRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    st.write("*", |db| {
        if remote_root.is_empty() {
            db.execute(
                "DELETE FROM peer_repo_overrides WHERE peer_pc_id=? AND local_root=?",
                params![peer_pc_id, local_root],
            )?;
        } else {
            db.execute(
                "INSERT OR IGNORE INTO projects(root) VALUES(?)",
                [local_root],
            )?;
            db.execute(
                "INSERT INTO peer_repo_overrides(peer_pc_id,local_root,remote_root) VALUES(?,?,?)
                 ON CONFLICT(peer_pc_id,local_root) DO UPDATE SET remote_root=excluded.remote_root",
                params![peer_pc_id, local_root, remote_root],
            )?;
        }
        Ok(())
    })?;
    Ok(json!({
        "ok": true,
        "peerPcId": peer_pc_id,
        "localRoot": local_root,
        "remoteRoot": if remote_root.is_empty() { Value::Null } else { json!(remote_root) },
    }))
}

pub(crate) fn handle_route(
    st: &Arc<State>,
    route: &str,
    b: &Value,
    device: Option<&str>,
) -> Result<Value> {
    match route {
        "/handoff/map-repo" => map_repo(st, b),
        "/handoff/negotiate" => negotiate(st, b),
        "/handoff/transfer" | "/handoff/remote-trigger" => transfer_session(st, b),
        "/handoff/receive-media" => receive_media(st, b, None),
        "/handoff/receive-session" => receive_session(st, b, None),
        "/handoff/reclaim" => reclaim_session(st, b, device.is_some()),
        "/handoff/send-patch" => send_patch(st, b),
        "/handoff/receive-patch" => receive_patch(st, b, None),
        _ => bail!("未知跨机接力操作 {route}"),
    }
}

pub(crate) fn handle_binary_upload(
    st: &Arc<State>,
    route: &str,
    meta: &Value,
    bytes: Vec<u8>,
) -> Result<Value> {
    match route {
        "/handoff/receive-media" => receive_media(st, meta, Some(bytes)),
        "/handoff/receive-session" => receive_session(st, meta, Some(bytes)),
        "/handoff/receive-patch" => receive_patch(st, meta, Some(bytes)),
        _ => bail!("不支持的跨机二进制路由 {route}"),
    }
}
