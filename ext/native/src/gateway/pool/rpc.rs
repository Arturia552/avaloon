use super::*;

const MAX_PEER_CACHE_BYTES: i64 = 32 * 1024 * 1024;
const HANDOFF_RPC_TIMEOUT: Duration = Duration::from_secs(300);

enum SelectedTransport {
    Outbound {
        tx: mpsc::Sender<WorkerCall>,
        known_offline: bool,
    },
    Inbound(InboundBidirEntry),
    None,
}

pub(super) async fn decode_binary_rpc_reply(
    st: &Arc<State>,
    is_media: bool,
    payload: Vec<u8>,
) -> Result<Value> {
    if is_media {
        let st = Arc::clone(st);
        tokio::task::spawn_blocking(move || -> Result<Value> {
            let (mime, raw_bytes) = crate::files::unpack_binary_media(&payload)?;
            let (_, url) = crate::files::cache_media_preview_bytes(&st, mime, raw_bytes)?;
            Ok(json!({
                "mime": mime,
                "bytes": i64::try_from(raw_bytes.len())?,
                "url": url,
            }))
        })
        .await
        .map_err(|e| anyhow!("写入媒体预览缓存任务异常: {e}"))?
    } else if super::super::chunks::should_offload_bytes(payload.len()) {
        tokio::task::spawn_blocking(move || json!({ "binaryBase64": base64_encode(&payload) }))
            .await
            .map_err(|e| anyhow!("编码二进制响应任务异常: {e}"))
    } else {
        Ok(json!({ "binaryBase64": base64_encode(&payload) }))
    }
}

enum RewrittenPeerRpc {
    Immediate(Value),
    Forward { route: String, body: Value },
}

fn parse_mobile_upload_handle(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(crate::uploads::MOBILE_UPLOAD_PREFIX)?;
    let (handle, after_handle) = rest.split_once('/')?;
    if handle.is_empty() {
        return None;
    }
    let (size_token, name) = after_handle.split_once('/')?;
    if size_token.is_empty()
        || !size_token.bytes().all(|b| b.is_ascii_digit())
        || size_token.parse::<u64>().is_err()
        || name.is_empty()
    {
        return None;
    }
    Some(handle)
}

fn extract_remote_upload_handle(path: &str) -> Result<String> {
    if path.starts_with(crate::uploads::MOBILE_UPLOAD_PREFIX) {
        let handle =
            parse_mobile_upload_handle(path).context("远端附件已失效，请重新选择文件")?;
        Ok(handle.to_owned())
    } else {
        Ok(path.to_owned())
    }
}

fn parse_repo_file_canonical(path: &str) -> Option<(String, bool)> {
    let rest = path.strip_prefix(crate::uploads::REPO_FILE_PREFIX)?;
    if rest.is_empty() {
        return None;
    }
    if rest.starts_with("legacy/") || rest.starts_with("legacy:") {
        return Some((path.to_owned(), true));
    }
    let id = rest.split('/').next()?;
    if id.is_empty() {
        return None;
    }
    Some((format!("{}{id}", crate::uploads::REPO_FILE_PREFIX), false))
}

fn canonical_board_file_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix(crate::repo::board::BOARD_FILE_PREFIX)?;
    if rest.is_empty() {
        return None;
    }
    let id = rest.split('/').next()?;
    if id.is_empty() {
        return None;
    }
    Some(format!("{}{id}", crate::repo::board::BOARD_FILE_PREFIX))
}

fn canonical_attachment_path(path: &str) -> String {
    if path.starts_with(crate::repo::board::BOARD_FILE_PREFIX) {
        canonical_board_file_path(path).unwrap_or_else(|| path.to_owned())
    } else if path.starts_with(crate::uploads::REPO_FILE_PREFIX) {
        parse_repo_file_canonical(path)
            .map(|(canonical, _)| canonical)
            .unwrap_or_else(|| path.to_owned())
    } else {
        path.to_owned()
    }
}

fn looks_like_local_file_path(raw: &str) -> bool {
    let path = std::path::Path::new(raw);
    path.is_absolute() || raw.contains(['/', '\\']) || path.is_file()
}

fn sniff_pasted_image_name_and_mime(
    bytes: &[u8],
    fallback_name: &str,
    fallback_mime: &str,
) -> (String, String) {
    let base_name = fallback_name.trim();
    let base_name = if base_name.is_empty() {
        "screenshot.png"
    } else {
        base_name
    };
    let sniffed = match image::guess_format(bytes).ok() {
        Some(image::ImageFormat::Png) => Some(("png", "image/png")),
        Some(image::ImageFormat::Jpeg) => Some(("jpg", "image/jpeg")),
        Some(image::ImageFormat::Gif) => Some(("gif", "image/gif")),
        Some(image::ImageFormat::Bmp) => Some(("bmp", "image/bmp")),
        Some(image::ImageFormat::WebP) => Some(("webp", "image/webp")),
        _ => None,
    };
    let Some((ext, mime)) = sniffed else {
        let mime = if fallback_mime.trim().is_empty() {
            "image/png"
        } else {
            fallback_mime.trim()
        };
        return (base_name.to_owned(), mime.to_owned());
    };
    let leaf = base_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(base_name)
        .trim();
    let leaf = if leaf.is_empty() {
        "screenshot"
    } else {
        leaf
    };
    let final_name = if crate::files::image_mime(std::path::Path::new(leaf)) == Some(mime) {
        leaf.to_owned()
    } else {
        let stem = match leaf.rsplit_once('.') {
            Some((s, _)) if !s.is_empty() => s,
            _ => leaf,
        };
        format!("{stem}.{ext}")
    };
    (final_name, mime.to_owned())
}

impl PeerPool {
    async fn rewrite_peer_rpc(
        self: &Arc<Self>,
        peer_id: &str,
        route: &str,
        mut body: Value,
    ) -> Result<RewrittenPeerRpc> {
        match route {
            "/attachments/cancel" => {
                if let Some(path_val) = body
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if path_val.starts_with(crate::uploads::REPO_FILE_PREFIX)
                        || path_val.starts_with(crate::repo::board::BOARD_FILE_PREFIX)
                    {
                        return Ok(RewrittenPeerRpc::Immediate(json!({})));
                    }
                    let handle = extract_remote_upload_handle(path_val)?;
                    return Ok(RewrittenPeerRpc::Forward {
                        route: route.to_owned(),
                        body: json!({ "handle": handle }),
                    });
                }
                if let Some(handle_val) = body
                    .get("handle")
                    .and_then(Value::as_str)
                    .filter(|s| s.starts_with(crate::uploads::MOBILE_UPLOAD_PREFIX))
                {
                    let handle = extract_remote_upload_handle(handle_val)?;
                    body["handle"] = json!(handle);
                }
                Ok(RewrittenPeerRpc::Forward {
                    route: route.to_owned(),
                    body,
                })
            }
            "/attachments/preview" => {
                let Some(obj) = body.as_object() else {
                    return Ok(RewrittenPeerRpc::Forward {
                        route: route.to_owned(),
                        body,
                    });
                };
                let mut next = serde_json::Map::new();
                if let Some(v) = obj.get("maxDimension").filter(|v| !v.is_null()) {
                    next.insert("maxDimension".to_owned(), v.clone());
                }
                if let Some(v) = obj.get("binary").filter(|v| !v.is_null()) {
                    next.insert("binary".to_owned(), v.clone());
                }
                if let Some(v) = obj
                    .get("root")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    next.insert("root".to_owned(), json!(v));
                }
                if let Some(v) = obj
                    .get("requirement")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    next.insert("requirement".to_owned(), json!(v));
                }
                if let Some(handle_val) = obj
                    .get("handle")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let handle = extract_remote_upload_handle(handle_val)?;
                    next.insert("handle".to_owned(), json!(handle));
                } else if let Some(path_val) = obj
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if path_val.starts_with(crate::uploads::MOBILE_UPLOAD_PREFIX) {
                        let handle = extract_remote_upload_handle(path_val)?;
                        next.insert("handle".to_owned(), json!(handle));
                    } else {
                        next.insert("path".to_owned(), json!(canonical_attachment_path(path_val)));
                    }
                } else {
                    return Ok(RewrittenPeerRpc::Forward {
                        route: route.to_owned(),
                        body,
                    });
                }
                Ok(RewrittenPeerRpc::Forward {
                    route: route.to_owned(),
                    body: Value::Object(next),
                })
            }
            "/attachments/media" => {
                let Some(obj) = body.as_object() else {
                    return Ok(RewrittenPeerRpc::Forward {
                        route: route.to_owned(),
                        body,
                    });
                };
                let mut next = serde_json::Map::new();
                let binary = obj
                    .get("binary")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                next.insert("binary".to_owned(), json!(binary));
                if let Some(v) = obj
                    .get("root")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    next.insert("root".to_owned(), json!(v));
                }
                if let Some(v) = obj
                    .get("requirement")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    next.insert("requirement".to_owned(), json!(v));
                }
                if let Some(handle_val) = obj
                    .get("handle")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let handle = extract_remote_upload_handle(handle_val)?;
                    next.insert("handle".to_owned(), json!(handle));
                } else if let Some(path_val) = obj
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    if path_val.starts_with(crate::uploads::MOBILE_UPLOAD_PREFIX) {
                        let handle = extract_remote_upload_handle(path_val)?;
                        next.insert("handle".to_owned(), json!(handle));
                    } else {
                        next.insert("path".to_owned(), json!(canonical_attachment_path(path_val)));
                    }
                } else {
                    return Ok(RewrittenPeerRpc::Forward {
                        route: route.to_owned(),
                        body,
                    });
                }
                Ok(RewrittenPeerRpc::Forward {
                    route: route.to_owned(),
                    body: Value::Object(next),
                })
            }
            "/attachments/paste" => {
                let raw_name = body
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("screenshot.png")
                    .to_owned();
                let raw_mime = body
                    .get("mime")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png")
                    .to_owned();
                let raw_data = body
                    .get("data")
                    .and_then(Value::as_str)
                    .context("缺少粘贴图片数据")?
                    .to_owned();
                let max_dim = body
                    .get("maxDimension")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);

                let (bytes, name, mime, data_url) = tokio::task::spawn_blocking(
                    move || -> Result<(Vec<u8>, String, String, Option<String>)> {
                        use base64::Engine as _;
                        let trimmed = raw_data.trim();
                        let b64 = trimmed
                            .split_once(";base64,")
                            .map_or(trimmed, |(_, rest)| rest);
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(b64)
                            .context("粘贴图片 Base64 解码失败")?;
                        ensure!(!bytes.is_empty(), "粘贴图片内容为空");
                        ensure!(
                            bytes.len() <= crate::uploads::MAX_FILE_BYTES,
                            "粘贴图片超过 8 MB 上限，请压缩后重试"
                        );
                        let (name, mime) =
                            sniff_pasted_image_name_and_mime(&bytes, &raw_name, &raw_mime);
                        let data_url = (max_dim > 0)
                            .then(|| {
                                crate::files::image_thumbnail(&bytes, max_dim)
                                    .map(|thumb| thumb.data_url)
                            })
                            .flatten();
                        Ok((bytes, name, mime, data_url))
                    },
                )
                .await
                .context("解码粘贴图片任务异常退出")??;

                let len = bytes.len();
                let uploaded = self
                    .upload_binary(
                        peer_id,
                        "/attachments/upload",
                        json!({ "name": &name, "mime": &mime }),
                        bytes,
                    )
                    .await?;
                let handle = field(&uploaded, "handle")?.to_owned();
                let path = crate::uploads::format_mobile_upload_path(
                    &handle,
                    i64::try_from(len).unwrap_or(0),
                    &name,
                );
                let mut result = json!({
                    "handle": handle,
                    "path": path,
                    "name": name,
                    "mime": mime,
                    "bytes": len,
                });
                if let Some(url) = data_url {
                    result["dataUrl"] = json!(url);
                }
                Ok(RewrittenPeerRpc::Immediate(result))
            }
            "/coordinator" => {
                let raw_items: Option<Vec<String>> = match body.get("attachments") {
                    Some(Value::Array(arr)) if !arr.is_empty() => {
                        let mut items = Vec::with_capacity(arr.len());
                        for item in arr {
                            items.push(item.as_str().context("附件路径须为字符串")?.to_owned());
                        }
                        Some(items)
                    }
                    _ => None,
                };
                if let Some(items) = raw_items {
                    let mut slots: Vec<Option<String>> = vec![None; items.len()];
                    let mut local_indices = Vec::new();
                    let mut local_paths = Vec::new();
                    for (idx, item) in items.iter().enumerate() {
                        if item.starts_with(crate::uploads::MOBILE_UPLOAD_PREFIX) {
                            slots[idx] = Some(extract_remote_upload_handle(item)?);
                        } else if item.starts_with(crate::uploads::REPO_FILE_PREFIX) {
                            let Some((canonical, is_legacy)) = parse_repo_file_canonical(item)
                            else {
                                bail!("仓库附件标识无效");
                            };
                            ensure!(!is_legacy, "仓库附件标识无效");
                            slots[idx] = Some(canonical);
                        } else if looks_like_local_file_path(item) {
                            local_indices.push(idx);
                            local_paths.push(json!(item));
                        } else {
                            slots[idx] = Some(item.clone());
                        }
                    }
                    if !local_paths.is_empty() {
                        let uploaded = self
                            .upload_local_paths(&json!({
                                "peerId": peer_id,
                                "paths": local_paths,
                            }))
                            .await?;
                        let files = uploaded
                            .get("files")
                            .and_then(Value::as_array)
                            .context("远端上传返回格式无效")?;
                        ensure!(
                            files.len() == local_indices.len(),
                            "远端上传附件数量与输入不一致"
                        );
                        for (slot_idx, file_entry) in local_indices.into_iter().zip(files.iter()) {
                            let handle = if let Some(h) =
                                file_entry.get("handle").and_then(Value::as_str)
                            {
                                h.to_owned()
                            } else {
                                let p = field(file_entry, "path")?;
                                extract_remote_upload_handle(p)?
                            };
                            slots[slot_idx] = Some(handle);
                        }
                    }
                    let resolved: Vec<String> = slots.into_iter().flatten().collect();
                    body["attachments"] = json!(resolved);
                }
                Ok(RewrittenPeerRpc::Forward {
                    route: route.to_owned(),
                    body,
                })
            }
            _ => Ok(RewrittenPeerRpc::Forward {
                route: route.to_owned(),
                body,
            }),
        }
    }

    fn select_peer_transport(&self, peer_id: &str) -> SelectedTransport {
        let local_pc_id = self
            .local
            .lock()
            .expect("local identity lock poisoned")
            .pc_id
            .clone();
        let inbound = self
            .inbound_bidir
            .lock()
            .expect("inbound bidir lock poisoned")
            .get(peer_id)
            .cloned();
        let outbound = self
            .workers
            .lock()
            .expect("peer workers lock poisoned")
            .get(peer_id)
            .map(|w| {
                let st = w.status.lock().expect("worker status lock poisoned");
                (w.tx.clone(), st.link_mode, st.attempted)
            });

        let in_mode = inbound
            .as_ref()
            .map_or(PeerLinkMode::Offline, |e| e.link_mode);
        let out_mode = outbound
            .as_ref()
            .map_or(PeerLinkMode::Offline, |(_, mode, _)| *mode);

        let prefer_inbound = in_mode != PeerLinkMode::Offline
            && (in_mode.rank() > out_mode.rank()
                || (in_mode.rank() == out_mode.rank() && local_pc_id.as_str() > peer_id));
        if prefer_inbound {
            return SelectedTransport::Inbound(inbound.expect("inbound exists"));
        }
        if out_mode != PeerLinkMode::Offline {
            let (tx, _, _) = outbound.expect("outbound exists");
            return SelectedTransport::Outbound {
                tx,
                known_offline: false,
            };
        }
        if let Some(entry) = inbound {
            return SelectedTransport::Inbound(entry);
        }
        if let Some((tx, _, attempted)) = outbound {
            return SelectedTransport::Outbound {
                tx,
                known_offline: attempted,
            };
        }
        SelectedTransport::None
    }

    pub(crate) async fn rpc(
        self: &Arc<Self>,
        peer_id: &str,
        route: &str,
        body: Value,
    ) -> Result<Value> {
        ensure!(!self.is_shutdown(), "连接池已关闭");
        ensure!(valid_id(peer_id), "无效的远端节点 ID");
        let (route, body) = match self.rewrite_peer_rpc(peer_id, route, body).await? {
            RewrittenPeerRpc::Immediate(val) => return Ok(val),
            RewrittenPeerRpc::Forward { route, body } => (route, body),
        };
        let route = route.as_str();
        let has_inbound = self
            .inbound_bidir
            .lock()
            .expect("inbound bidir lock poisoned")
            .contains_key(peer_id);
        if !has_inbound {
            self.ensure_worker_for(peer_id).await?;
        }
        let cache_key = cache_key_for_read(route, &body);

        let priority = if route == "/coordinator"
            && matches!(
                body["action"].as_str(),
                Some("stop" | "stop-analysis" | "stop-candidate" | "stop-task" | "pause")
            ) {
            PriorityClass::P0Control
        } else {
            PriorityClass::P1Interactive
        };

        let rpc_timeout = if route.starts_with("/handoff/") {
            HANDOFF_RPC_TIMEOUT
        } else if route == "/attachments/media" {
            MEDIA_RPC_TIMEOUT
        } else {
            RPC_TIMEOUT
        };

        let call_outcome = match self.select_peer_transport(peer_id) {
            SelectedTransport::None => {
                ensure!(!self.is_shutdown(), "连接池已关闭");
                if let Some(key) = &cache_key
                    && let Some(cached) = read_cached_offline_async(&self.st, peer_id, key).await
                {
                    return Ok(cached);
                }
                bail!("未找到已配对的远端 PC: {peer_id}");
            }
            SelectedTransport::Inbound(entry) => {
                let call_id = random_hex(16)?;
                let (reply_tx, reply_rx) = oneshot::channel();
                if entry
                    .tx
                    .send(ReverseCall::Json {
                        conn: entry.conn,
                        transcript: entry.transcript,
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
                        && let Some(cached) =
                            read_cached_offline_async(&self.st, peer_id, key).await
                    {
                        return Ok(cached);
                    }
                    bail!("远端 PC 当前离线");
                }
                match time::timeout(rpc_timeout, reply_rx).await {
                    Ok(Ok(Ok(ReverseReply::Json(val)))) => Ok(val),
                    Ok(Ok(Ok(ReverseReply::Binary(payload)))) => {
                        decode_binary_rpc_reply(&self.st, route == "/attachments/media", payload)
                            .await
                    }
                    Ok(Ok(Err(err))) => Err(err),
                    Ok(Err(_)) => {
                        if self.is_shutdown() {
                            Err(anyhow!("连接池已关闭"))
                        } else {
                            Err(anyhow!("远端 PC 连接已关闭"))
                        }
                    }
                    Err(_) => Err(anyhow!("远端 PC 响应超时")),
                }
            }
            SelectedTransport::Outbound { tx, known_offline } => {
                if known_offline
                    && let Some(key) = &cache_key
                    && let Some(cached) = read_cached_offline_async(&self.st, peer_id, key).await
                {
                    let _ = tx.try_send(WorkerCall::RefreshConfig);
                    return Ok(cached);
                }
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
                        && let Some(cached) =
                            read_cached_offline_async(&self.st, peer_id, key).await
                    {
                        return Ok(cached);
                    }
                    bail!("远端 PC 当前离线");
                }
                match time::timeout(rpc_timeout, reply_rx).await {
                    Ok(Ok(Ok(val))) => Ok(val),
                    Ok(Ok(Err(err))) => Err(err),
                    Ok(Err(_)) => {
                        if self.is_shutdown() {
                            Err(anyhow!("连接池已关闭"))
                        } else {
                            Err(anyhow!("远端 PC 连接已关闭"))
                        }
                    }
                    Err(_) => Err(anyhow!("远端 PC 响应超时")),
                }
            }
        };

        match call_outcome {
            Ok(val) => {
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
            Err(err) => {
                if !self.is_shutdown()
                    && is_offline_transport_error(&err)
                    && let Some(key) = &cache_key
                    && let Some(cached) = read_cached_offline_async(&self.st, peer_id, key).await
                {
                    return Ok(cached);
                }
                Err(err)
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
        let has_inbound = self
            .inbound_bidir
            .lock()
            .expect("inbound bidir lock poisoned")
            .contains_key(peer_id);
        if !has_inbound {
            self.ensure_worker_for(peer_id).await?;
        }
        let call_id = random_hex(16)?;
        let upload_timeout = if route.starts_with("/handoff/") {
            HANDOFF_RPC_TIMEOUT
        } else if bytes.len() > crate::uploads::MAX_FILE_BYTES || route == "/attachments/upload" {
            MEDIA_RPC_TIMEOUT
        } else {
            RPC_TIMEOUT
        };
        match self.select_peer_transport(peer_id) {
            SelectedTransport::Inbound(entry) => {
                let (reply_tx, reply_rx) = oneshot::channel();
                entry
                    .tx
                    .send(ReverseCall::BinaryUpload {
                        conn: entry.conn,
                        transcript: entry.transcript,
                        id: call_id,
                        route: route.to_owned(),
                        meta,
                        bytes,
                        reply: reply_tx,
                    })
                    .await
                    .map_err(|_| anyhow!("远端 PC 当前离线"))?;
                let reply = time::timeout(upload_timeout, reply_rx)
                    .await
                    .context("远端 PC 上传超时")?
                    .context("远端 PC 连接已关闭")??;
                match reply {
                    ReverseReply::Json(val) => Ok(val),
                    ReverseReply::Binary(payload) => {
                        decode_binary_rpc_reply(&self.st, false, payload).await
                    }
                }
            }
            SelectedTransport::Outbound { tx, .. } => {
                let (reply_tx, reply_rx) = oneshot::channel();
                tx.send(WorkerCall::BinaryUpload {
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
            SelectedTransport::None => bail!("未找到已配对的远端 PC"),
        }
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
        || text.contains("远端 PC 连接已关闭")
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
