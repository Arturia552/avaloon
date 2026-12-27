use super::*;

const MAX_PEER_CACHE_BYTES: i64 = 32 * 1024 * 1024;

impl PeerPool {
    pub(crate) async fn rpc(
        self: &Arc<Self>,
        peer_id: &str,
        route: &str,
        body: Value,
    ) -> Result<Value> {
        ensure!(!self.is_shutdown(), "连接池已关闭");
        ensure!(valid_id(peer_id), "无效的远端节点 ID");
        self.ensure_worker_for(peer_id).await?;
        let cache_key = cache_key_for_read(route, &body);

        let worker_info = self
            .workers
            .lock()
            .expect("peer workers lock poisoned")
            .get(peer_id)
            .map(|w| {
                let st = w.status.lock().expect("worker status lock poisoned");
                (
                    w.tx.clone(),
                    st.attempted && st.link_mode == PeerLinkMode::Offline,
                )
            });
        let Some((tx, known_offline)) = worker_info else {
            ensure!(!self.is_shutdown(), "连接池已关闭");
            if let Some(key) = &cache_key
                && let Some(cached) = read_cached_offline_async(&self.st, peer_id, key).await
            {
                return Ok(cached);
            }
            bail!("未找到已配对的远端 PC: {peer_id}");
        };

        if known_offline
            && let Some(key) = &cache_key
            && let Some(cached) = read_cached_offline_async(&self.st, peer_id, key).await
        {
            let _ = tx.try_send(WorkerCall::RefreshConfig);
            return Ok(cached);
        }

        let priority = if route == "/coordinator"
            && matches!(
                body["action"].as_str(),
                Some("stop" | "stop-analysis" | "stop-candidate" | "stop-task" | "pause")
            ) {
            PriorityClass::P0Control
        } else {
            PriorityClass::P1Interactive
        };

        let call_id = random_hex(16)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        if tx
            .send(WorkerCall::Json {
                id: call_id,
                route: route.to_owned(),
                body,
                priority,
                reply: reply_tx,
            })
            .await
            .is_err()
        {
            ensure!(!self.is_shutdown(), "连接池已关闭");
            if let Some(key) = &cache_key
                && let Some(cached) = read_cached_offline_async(&self.st, peer_id, key).await
            {
                return Ok(cached);
            }
            bail!("远端 PC 当前离线");
        }

        let rpc_timeout = if route == "/attachments/media" {
            MEDIA_RPC_TIMEOUT
        } else {
            RPC_TIMEOUT
        };
        match time::timeout(rpc_timeout, reply_rx).await {
            Ok(Ok(Ok(val))) => {
                if !self.is_shutdown()
                    && let Some(key) = cache_key
                    && should_store_in_cache(route, &val)
                {
                    let st = self.st.clone();
                    let pid = peer_id.to_owned();
                    let val_copy = val.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        write_cache_entry(&st, &pid, &key, &val_copy)
                    })
                    .await;
                }
                Ok(val)
            }
            Ok(Ok(Err(err))) => {
                if !self.is_shutdown()
                    && is_offline_transport_error(&err)
                    && let Some(key) = &cache_key
                    && let Some(cached) = read_cached_offline_async(&self.st, peer_id, key).await
                {
                    return Ok(cached);
                }
                Err(err)
            }
            Ok(Err(_)) => {
                if self.is_shutdown() {
                    bail!("连接池已关闭");
                }
                if let Some(key) = &cache_key
                    && let Some(cached) = read_cached_offline_async(&self.st, peer_id, key).await
                {
                    return Ok(cached);
                }
                bail!("远端 PC 连接已关闭")
            }
            Err(_) => {
                if let Some(key) = &cache_key
                    && let Some(cached) = read_cached_offline_async(&self.st, peer_id, key).await
                {
                    return Ok(cached);
                }
                bail!("远端 PC 响应超时")
            }
        }
    }

    pub(crate) async fn upload_binary(
        self: &Arc<Self>,
        peer_id: &str,
        route: &str,
        meta: Value,
        bytes: Vec<u8>,
    ) -> Result<Value> {
        ensure!(!self.is_shutdown(), "连接池已关闭");
        ensure!(valid_id(peer_id), "无效的远端节点 ID");
        ensure!(meta.is_object(), "上传元数据格式无效");
        self.ensure_worker_for(peer_id).await?;
        let sender = self
            .workers
            .lock()
            .expect("peer workers lock poisoned")
            .get(peer_id)
            .map(|w| w.tx.clone())
            .context("未找到已配对的远端 PC")?;
        let call_id = random_hex(16)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        let upload_timeout = if bytes.len() > crate::uploads::MAX_FILE_BYTES
            || route == "/attachments/upload"
            || route.starts_with("/handoff/")
        {
            MEDIA_RPC_TIMEOUT
        } else {
            RPC_TIMEOUT
        };
        sender
            .send(WorkerCall::BinaryUpload {
                id: call_id,
                route: route.to_owned(),
                meta,
                bytes,
                reply: reply_tx,
            })
            .await
            .map_err(|_| anyhow!("远端 PC 当前离线"))?;
        time::timeout(upload_timeout, reply_rx)
            .await
            .context("远端 PC 上传超时")?
            .context("远端 PC 连接已关闭")?
    }

    pub(crate) async fn upload_local_paths(self: &Arc<Self>, body: &Value) -> Result<Value> {
        let peer_id = body
            .get("peerId")
            .or_else(|| body.get("pcId"))
            .and_then(Value::as_str)
            .context("缺少 peerId")?;
        ensure!(valid_id(peer_id), "无效的远端节点 ID");
        let raw_paths = body
            .get("paths")
            .and_then(Value::as_array)
            .context("缺少本地文件路径列表")?;
        ensure!(raw_paths.len() <= 16, "单次最多上传 16 个文件");
        let path_strings: Vec<String> = raw_paths
            .iter()
            .map(|item| Ok(item.as_str().context("文件路径无效")?.trim().to_owned()))
            .collect::<Result<Vec<_>>>()?;

        struct PreparedUpload {
            name: String,
            mime: String,
            bytes: Vec<u8>,
            data_url: Option<String>,
        }

        let prepared = tokio::task::spawn_blocking(move || -> Result<Vec<PreparedUpload>> {
            use base64::Engine as _;
            let mut out = Vec::with_capacity(path_strings.len());
            let mut total_bytes: i64 = 0;
            let mut has_media = false;
            for p_str in path_strings {
                if p_str.is_empty() {
                    continue;
                }
                let path = std::path::PathBuf::from(&p_str);
                let meta = std::fs::metadata(&path)
                    .with_context(|| format!("无法读取本地文件 {}", path.display()))?;
                ensure!(meta.is_file(), "不是普通文件: {}", path.display());
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.is_empty())
                    .context("文件名无效")?
                    .to_owned();
                let name_path = std::path::Path::new(&name);
                let is_media = crate::files::media_mime(name_path).is_some();
                let max_single = if is_media {
                    crate::uploads::MAX_MEDIA_FILE_BYTES
                } else {
                    crate::uploads::MAX_FILE_BYTES
                };
                ensure!(
                    meta.len() <= max_single as u64,
                    "{}: {}",
                    if is_media {
                        "单个媒体附件超过 50 MiB"
                    } else {
                        "单个附件超过 8 MiB"
                    },
                    path.display()
                );
                let mime = if is_media {
                    has_media = true;
                    crate::files::validate_media_file(&path, name_path)?.to_owned()
                } else {
                    crate::files::image_mime(name_path)
                        .unwrap_or("text/plain")
                        .to_owned()
                };
                let bytes = std::fs::read(&path)
                    .with_context(|| format!("读取文件失败 {}", path.display()))?;
                ensure!(
                    bytes.len() <= max_single,
                    "{}: {}",
                    if is_media {
                        "单个媒体附件超过 50 MiB"
                    } else {
                        "单个附件超过 8 MiB"
                    },
                    path.display()
                );
                total_bytes = total_bytes.saturating_add(i64::try_from(bytes.len())?);
                ensure!(
                    total_bytes <= crate::uploads::MAX_MEDIA_TOTAL_BYTES,
                    "单次附件总大小超过 128 MiB"
                );
                let data_url = mime.starts_with("image/").then(|| {
                    format!(
                        "data:{mime};base64,{}",
                        base64::engine::general_purpose::STANDARD.encode(&bytes)
                    )
                });
                out.push(PreparedUpload {
                    name,
                    mime,
                    bytes,
                    data_url,
                });
            }
            ensure!(
                total_bytes <= crate::uploads::max_total_bytes(has_media),
                if has_media {
                    "单次附件总大小超过 128 MiB"
                } else {
                    "单次附件总大小超过 32 MiB"
                }
            );
            Ok(out)
        })
        .await??;

        let mut uploaded_files = Vec::with_capacity(prepared.len());
        for PreparedUpload {
            name,
            mime,
            bytes,
            data_url,
        } in prepared
        {
            let len = bytes.len();
            let res = self
                .upload_binary(
                    peer_id,
                    "/attachments/upload",
                    json!({"name": &name, "mime": &mime}),
                    bytes,
                )
                .await?;
            let handle = field(&res, "handle")?.to_owned();
            let mut entry = json!({
                "handle": handle,
                "path": format!("mobile-upload/{handle}/{len}/{name}"),
                "name": name,
                "mime": mime,
                "bytes": len,
            });
            if let Some(url) = data_url {
                entry["dataUrl"] = json!(url);
            }
            uploaded_files.push(entry);
        }
        Ok(json!({ "files": uploaded_files }))
    }

    async fn ensure_worker_for(self: &Arc<Self>, peer_id: &str) -> Result<()> {
        ensure!(!self.is_shutdown(), "连接池已关闭");
        let has_worker = self
            .workers
            .lock()
            .expect("peer workers lock poisoned")
            .get(peer_id)
            .is_some_and(|w| !w.task.is_finished());
        if !has_worker {
            self.sync_workers_async().await;
        }
        Ok(())
    }
}

fn is_offline_transport_error(err: &anyhow::Error) -> bool {
    let text = err.to_string();
    text.contains("远端 PC 当前离线")
        || text.contains("远端 PC 响应超时")
        || text.contains("连接池已关闭")
}

pub(crate) fn cache_key_for_read(route: &str, body: &Value) -> Option<String> {
    match route {
        "/projects" => Some("projects".to_owned()),
        "/open" => Some(format!("open:{}", body["path"].as_str().unwrap_or(""))),
        "/snapshot" => Some(format!("snapshot:{}", body["root"].as_str().unwrap_or(""))),
        "/coordinator" if body["action"].as_str() == Some("diff") => Some(format!(
            "diff:{}:{}:{}:{}",
            body["root"].as_str().unwrap_or(""),
            body["requirement"].as_str().unwrap_or(""),
            body["task"].as_str().unwrap_or(""),
            body["file"].as_str().unwrap_or("")
        )),
        "/files/list" => Some(format!(
            "files_list:{}:{}",
            body["root"].as_str().unwrap_or(""),
            body["path"].as_str().unwrap_or("")
        )),
        "/files/read" => Some(format!(
            "files_read:{}:{}",
            body["root"].as_str().unwrap_or(""),
            body["path"].as_str().unwrap_or("")
        )),
        _ => None,
    }
}

fn should_store_in_cache(route: &str, response: &Value) -> bool {
    if route == "/snapshot" {
        return response.get("unchanged").and_then(Value::as_bool) != Some(true)
            && response.get("delta").and_then(Value::as_bool) != Some(true);
    }
    true
}

pub(crate) fn write_cache_entry(
    st: &State,
    peer_id: &str,
    cache_key: &str,
    value: &Value,
) -> Result<()> {
    let payload = serde_json::to_vec(value)?;
    if payload.len() as i64 > MAX_PEER_CACHE_BYTES {
        return Ok(());
    }
    st.write_silent(|db| {
        let peer_exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM remote_peers WHERE pc_id=?)",
            [peer_id],
            |r| r.get(0),
        )?;
        if !peer_exists {
            return Ok(());
        }
        db.execute(
            "INSERT INTO remote_peer_cache(peer_pc_id, cache_key, payload, updated_at)
             VALUES(?,?,?,?)
             ON CONFLICT(peer_pc_id, cache_key) DO UPDATE SET
                payload=excluded.payload,
                updated_at=excluded.updated_at",
            params![peer_id, cache_key, payload, now()],
        )?;
        let total: i64 = db.query_row(
            "SELECT coalesce(sum(length(payload)), 0) FROM remote_peer_cache WHERE peer_pc_id=?",
            [peer_id],
            |r| r.get(0),
        )?;
        if total > MAX_PEER_CACHE_BYTES {
            db.execute(
                "DELETE FROM remote_peer_cache
                 WHERE peer_pc_id=? AND cache_key IN (
                    SELECT cache_key FROM remote_peer_cache
                    WHERE peer_pc_id=? ORDER BY updated_at ASC LIMIT 8
                 )",
                params![peer_id, peer_id],
            )?;
        }
        Ok(())
    })
}

async fn read_cached_offline_async(
    st: &Arc<State>,
    peer_id: &str,
    cache_key: &str,
) -> Option<Value> {
    let st = st.clone();
    let peer_id = peer_id.to_owned();
    let cache_key = cache_key.to_owned();
    tokio::task::spawn_blocking(move || read_cached_offline(&st, &peer_id, &cache_key))
        .await
        .ok()
        .flatten()
}

pub(crate) fn read_cached_offline(st: &State, peer_id: &str, cache_key: &str) -> Option<Value> {
    let bytes: Vec<u8> = st
        .read_snapshot(|db| {
            Ok(db
                .query_row(
                    "SELECT payload FROM remote_peer_cache WHERE peer_pc_id=? AND cache_key=?",
                    params![peer_id, cache_key],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .ok()
        .flatten()?;
    let mut val: Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("cached".to_owned(), json!(true));
    }
    Some(val)
}
