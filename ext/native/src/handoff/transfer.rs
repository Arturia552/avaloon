use super::{
    export::{
        ExportedSessionPackage, PACKAGE_DEFLATE_V2, PreparedMediaUpload, apply_uploaded_media_refs,
        encode_session_package_payload, export_session_package, parse_receive_media_response,
        read_prepared_media_bytes,
    },
    git_bundle::{
        RepoIdentity, create_incremental_bundle, ensure_listed_repo, ensure_listed_repo_in_db,
        find_target_repo, list_local_tips, refresh_repo_identity, repo_has_commit,
    },
    import::{receive_bundle, receive_media, receive_session},
    patch::{receive_patch, send_patch, send_patch_async},
    reconcile::{
        InFlightTransferGuard, extract_committed_receipt, finalize_outbound_transfer,
        handoff_status, reconcile_transfers_async, reconcile_transfers_sync,
        record_prepared_outbound_in_tx, rollback_outbound_transfer,
    },
};
use crate::{
    repo,
    state::{State, field, id, rows},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::future::BoxFuture;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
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

pub(super) fn target_peer_id(b: &Value) -> Result<&str> {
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
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            explicit_root: b
                .get("root")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        })
    }
}

struct PreparedTransfer {
    transfer_id: String,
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

fn prepare_transfer_session(
    st: &Arc<State>,
    req: TransferRequest,
    transfer_id: String,
) -> Result<PreparedTransfer> {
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
        record_prepared_outbound_in_tx(
            db,
            &transfer_id,
            &req.requirement,
            &root,
            &req.target_pc_id,
            &prev_state,
        )?;
        Ok(())
    })?;

    // Drop session gate immediately; DB state `handing_off` enforces single-writer exclusion across network I/O.
    Ok(PreparedTransfer {
        transfer_id,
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

fn receive_bundle_meta(prepared: &PreparedTransfer, target_root: &str) -> Value {
    let branch = prepared.package["session"]["branch"]
        .as_str()
        .filter(|s| !s.is_empty());
    let base = prepared.package["session"]["base"]
        .as_str()
        .filter(|s| !s.is_empty());
    let mut meta = json!({
        "transferId": prepared.transfer_id,
        "targetRoot": target_root,
    });
    if let Some(b) = branch {
        meta["branch"] = json!(b);
    }
    if let Some(b) = base {
        meta["base"] = json!(b);
    }
    meta
}

fn receive_session_v2_meta(
    prepared: &PreparedTransfer,
    target_root: &str,
    package_compressed: bool,
) -> Value {
    json!({
        "transferId": prepared.transfer_id,
        "sourcePcId": prepared.local_pc_id,
        "sourcePcName": prepared.local_pc_name,
        "targetRoot": target_root,
        "runVerify": prepared.run_verify,
        "payloadFormat": PACKAGE_DEFLATE_V2,
        "packageCompressed": package_compressed,
        "bundlePreloaded": true,
    })
}

enum TransferStageOutcome {
    Committed(Value),
    FailedBeforeSubmit(anyhow::Error),
    UncertainAfterSubmit {
        target_root: String,
        send_err: anyhow::Error,
    },
}

pub(crate) async fn transfer_session_async(st: &Arc<State>, b: &Value) -> Result<Value> {
    let req = TransferRequest::parse(b)?;
    let transfer_id = id();
    let _in_flight = InFlightTransferGuard::acquire(&transfer_id);

    let st_prepare = Arc::clone(st);
    let tid_prepare = transfer_id.clone();
    let mut prepared =
        tokio::task::spawn_blocking(move || prepare_transfer_session(&st_prepare, req, tid_prepare))
            .await
            .context("准备会话迁移线程异常退出")??;

    let transport = st.peer_transport();
    let stage = async {
        let neg = match transport
            .peer_rpc_async(
                st,
                &prepared.target_pc_id,
                "/handoff/negotiate",
                negotiate_body(&prepared),
            )
            .await
        {
            Ok(v) => v,
            Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
        };
        let (target_root, peer_haves) = match parse_negotiate_response(&neg) {
            Ok(v) => v,
            Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
        };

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
                let raw_bytes = match tokio::task::spawn_blocking(move || {
                    read_prepared_media_bytes(&item)
                })
                .await
                .context("读取待迁移媒体线程异常退出")
                .and_then(|res| res)
                {
                    Ok(bytes) => bytes,
                    Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
                };
                let resp = match transport
                    .peer_upload_async(
                        st,
                        &prepared.target_pc_id,
                        "/handoff/receive-media",
                        media_meta,
                        raw_bytes,
                    )
                    .await
                {
                    Ok(v) => v,
                    Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
                };
                let blob = match parse_receive_media_response(&resp, &media_name) {
                    Ok(b) => b,
                    Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
                };
                uploaded_blobs.insert(token, blob);
            }
            if let Err(err) = apply_uploaded_media_refs(&mut prepared.package, &uploaded_blobs) {
                return TransferStageOutcome::FailedBeforeSubmit(err);
            }
        }

        let bundle_root = PathBuf::from(&prepared.root);
        let bundle_wants = prepared.wants.clone();
        let bundle_bytes = match tokio::task::spawn_blocking(move || {
            create_incremental_bundle(&bundle_root, &bundle_wants, &peer_haves)
        })
        .await
        .context("生成会话迁移增量包线程异常退出")
        .and_then(|res| res)
        {
            Ok(bytes) => bytes,
            Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
        };

        if !bundle_bytes.is_empty() {
            let bundle_meta = receive_bundle_meta(&prepared, &target_root);
            match transport
                .peer_upload_async(
                    st,
                    &prepared.target_pc_id,
                    "/handoff/receive-bundle",
                    bundle_meta,
                    bundle_bytes,
                )
                .await
            {
                Ok(resp) if resp["ok"] == true => {}
                Ok(_) => {
                    return TransferStageOutcome::FailedBeforeSubmit(anyhow!(
                        "目标电脑未确认接收增量仓库包"
                    ));
                }
                Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
            }
        }

        let package = std::mem::take(&mut prepared.package);
        let (package_bytes, package_compressed) = match tokio::task::spawn_blocking(move || {
            encode_session_package_payload(&package)
        })
        .await
        .context("编码会话数据包线程异常退出")
        .and_then(|res| res)
        {
            Ok(encoded) => encoded,
            Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
        };

        let meta = receive_session_v2_meta(&prepared, &target_root, package_compressed);
        match transport
            .peer_upload_async(
                st,
                &prepared.target_pc_id,
                "/handoff/receive-session",
                meta,
                package_bytes,
            )
            .await
        {
            Ok(receipt) if receipt["ok"] == true => TransferStageOutcome::Committed(receipt),
            Ok(_) => TransferStageOutcome::UncertainAfterSubmit {
                target_root,
                send_err: anyhow!("目标电脑未确认接收会话"),
            },
            Err(send_err) => TransferStageOutcome::UncertainAfterSubmit {
                target_root,
                send_err,
            },
        }
    }
    .await;

    match stage {
        TransferStageOutcome::Committed(receipt) => {
            let st_done = Arc::clone(st);
            tokio::task::spawn_blocking(move || {
                finalize_outbound_transfer(
                    &st_done,
                    &prepared.transfer_id,
                    &prepared.requirement,
                    &prepared.root,
                    &prepared.target_pc_id,
                    receipt,
                )
            })
            .await
            .context("提交会话迁移终态线程异常退出")?
        }
        TransferStageOutcome::FailedBeforeSubmit(err) => {
            let st_rollback = Arc::clone(st);
            let _ = tokio::task::spawn_blocking(move || {
                rollback_outbound_transfer(
                    &st_rollback,
                    &prepared.transfer_id,
                    &prepared.requirement,
                    &prepared.root,
                    &prepared.prev_state,
                );
            })
            .await;
            Err(err)
        }
        TransferStageOutcome::UncertainAfterSubmit {
            target_root,
            send_err,
        } => {
            let status_body = json!({
                "transferId": prepared.transfer_id,
                "requirement": prepared.requirement,
            });
            match transport
                .peer_rpc_async(st, &prepared.target_pc_id, "/handoff/status", status_body)
                .await
            {
                Ok(status_resp) if status_resp.get("committed") == Some(&Value::Bool(true)) => {
                    let receipt = extract_committed_receipt(
                        &status_resp,
                        &prepared.transfer_id,
                        &prepared.requirement,
                        Some(&target_root),
                    );
                    let st_done = Arc::clone(st);
                    tokio::task::spawn_blocking(move || {
                        finalize_outbound_transfer(
                            &st_done,
                            &prepared.transfer_id,
                            &prepared.requirement,
                            &prepared.root,
                            &prepared.target_pc_id,
                            receipt,
                        )
                    })
                    .await
                    .context("提交会话迁移终态线程异常退出")?
                }
                Ok(status_resp) if status_resp.get("committed") == Some(&Value::Bool(false)) => {
                    let st_rollback = Arc::clone(st);
                    let _ = tokio::task::spawn_blocking(move || {
                        rollback_outbound_transfer(
                            &st_rollback,
                            &prepared.transfer_id,
                            &prepared.requirement,
                            &prepared.root,
                            &prepared.prev_state,
                        );
                    })
                    .await;
                    Err(send_err)
                }
                Ok(_) => Err(anyhow!(
                    "向目标电脑提交会话后状态响应异常，已保留迁移中状态等待对账: {send_err}"
                )),
                Err(status_err) => Err(anyhow!(
                    "向目标电脑提交会话后状态未确认，已保留迁移中状态等待自动对账或手动对账: {send_err}（状态查询失败: {status_err}）"
                )),
            }
        }
    }
}

fn transfer_session(st: &Arc<State>, b: &Value) -> Result<Value> {
    let req = TransferRequest::parse(b)?;
    let transfer_id = id();
    let _in_flight = InFlightTransferGuard::acquire(&transfer_id);
    let mut prepared = prepare_transfer_session(st, req, transfer_id)?;

    let transport = st.peer_transport();
    let stage = (|| -> TransferStageOutcome {
        let neg = match transport.peer_rpc(
            st,
            &prepared.target_pc_id,
            "/handoff/negotiate",
            negotiate_body(&prepared),
        ) {
            Ok(v) => v,
            Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
        };
        let (target_root, peer_haves) = match parse_negotiate_response(&neg) {
            Ok(v) => v,
            Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
        };
        let media_uploads = std::mem::take(&mut prepared.media_uploads);
        if !media_uploads.is_empty() {
            let mut uploaded_blobs = HashMap::with_capacity(media_uploads.len());
            for item in media_uploads {
                let media_meta = json!({
                    "name": item.name,
                    "mime": item.mime,
                });
                let raw_bytes = match read_prepared_media_bytes(&item) {
                    Ok(bytes) => bytes,
                    Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
                };
                let resp = match transport.peer_upload(
                    st,
                    &prepared.target_pc_id,
                    "/handoff/receive-media",
                    media_meta,
                    raw_bytes,
                ) {
                    Ok(v) => v,
                    Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
                };
                let blob = match parse_receive_media_response(&resp, &item.name) {
                    Ok(b) => b,
                    Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
                };
                uploaded_blobs.insert(item.token, blob);
            }
            if let Err(err) = apply_uploaded_media_refs(&mut prepared.package, &uploaded_blobs) {
                return TransferStageOutcome::FailedBeforeSubmit(err);
            }
        }
        let bundle_bytes = match create_incremental_bundle(
            Path::new(&prepared.root),
            &prepared.wants,
            &peer_haves,
        ) {
            Ok(bytes) => bytes,
            Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
        };
        if !bundle_bytes.is_empty() {
            let bundle_meta = receive_bundle_meta(&prepared, &target_root);
            match transport.peer_upload(
                st,
                &prepared.target_pc_id,
                "/handoff/receive-bundle",
                bundle_meta,
                bundle_bytes,
            ) {
                Ok(resp) if resp["ok"] == true => {}
                Ok(_) => {
                    return TransferStageOutcome::FailedBeforeSubmit(anyhow!(
                        "目标电脑未确认接收增量仓库包"
                    ));
                }
                Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
            }
        }
        let package = std::mem::take(&mut prepared.package);
        let (package_bytes, package_compressed) = match encode_session_package_payload(&package) {
            Ok(encoded) => encoded,
            Err(err) => return TransferStageOutcome::FailedBeforeSubmit(err),
        };
        let meta = receive_session_v2_meta(&prepared, &target_root, package_compressed);
        match transport.peer_upload(
            st,
            &prepared.target_pc_id,
            "/handoff/receive-session",
            meta,
            package_bytes,
        ) {
            Ok(receipt) if receipt["ok"] == true => TransferStageOutcome::Committed(receipt),
            Ok(_) => TransferStageOutcome::UncertainAfterSubmit {
                target_root,
                send_err: anyhow!("目标电脑未确认接收会话"),
            },
            Err(send_err) => TransferStageOutcome::UncertainAfterSubmit {
                target_root,
                send_err,
            },
        }
    })();

    match stage {
        TransferStageOutcome::Committed(receipt) => finalize_outbound_transfer(
            st,
            &prepared.transfer_id,
            &prepared.requirement,
            &prepared.root,
            &prepared.target_pc_id,
            receipt,
        ),
        TransferStageOutcome::FailedBeforeSubmit(err) => {
            rollback_outbound_transfer(
                st,
                &prepared.transfer_id,
                &prepared.requirement,
                &prepared.root,
                &prepared.prev_state,
            );
            Err(err)
        }
        TransferStageOutcome::UncertainAfterSubmit {
            target_root,
            send_err,
        } => {
            let status_body = json!({
                "transferId": prepared.transfer_id,
                "requirement": prepared.requirement,
            });
            match transport.peer_rpc(st, &prepared.target_pc_id, "/handoff/status", status_body) {
                Ok(status_resp) if status_resp.get("committed") == Some(&Value::Bool(true)) => {
                    let receipt = extract_committed_receipt(
                        &status_resp,
                        &prepared.transfer_id,
                        &prepared.requirement,
                        Some(&target_root),
                    );
                    finalize_outbound_transfer(
                        st,
                        &prepared.transfer_id,
                        &prepared.requirement,
                        &prepared.root,
                        &prepared.target_pc_id,
                        receipt,
                    )
                }
                Ok(status_resp) if status_resp.get("committed") == Some(&Value::Bool(false)) => {
                    rollback_outbound_transfer(
                        st,
                        &prepared.transfer_id,
                        &prepared.requirement,
                        &prepared.root,
                        &prepared.prev_state,
                    );
                    Err(send_err)
                }
                Ok(_) => Err(anyhow!(
                    "向目标电脑提交会话后状态响应异常，已保留迁移中状态等待对账: {send_err}"
                )),
                Err(status_err) => Err(anyhow!(
                    "向目标电脑提交会话后状态未确认，已保留迁移中状态等待自动对账或手动对账: {send_err}（状态查询失败: {status_err}）"
                )),
            }
        }
    }
}

struct PreparedReclaim {
    requirement: String,
    local_root: String,
    remote_pc_id: String,
    local_pc_id: String,
    run_verify: bool,
}

fn prepare_reclaim(st: &State, b: &Value) -> Result<PreparedReclaim> {
    let requirement = field(b, "requirement")?.to_owned();
    let run_verify = b.get("runVerify").and_then(Value::as_bool).unwrap_or(false);
    let given_root = b
        .get("root")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let (local_root, remote_pc_id) = st.read(|db| {
        let r = repo::session(db, &requirement)?;
        if let Some(given_root) = given_root.as_deref() {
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
    Ok(PreparedReclaim {
        requirement,
        local_root,
        remote_pc_id,
        local_pc_id,
        run_verify,
    })
}

pub(crate) async fn reclaim_session_async(
    st: &Arc<State>,
    b: &Value,
    remote: bool,
) -> Result<Value> {
    let st_prep = Arc::clone(st);
    let body = b.clone();
    let prepared = tokio::task::spawn_blocking(move || prepare_reclaim(&st_prep, &body))
        .await
        .context("准备会话迁回线程异常退出")??;

    let transport = st.peer_transport();
    let trigger = transport
        .peer_rpc_async(
            st,
            &prepared.remote_pc_id,
            "/handoff/remote-trigger",
            json!({
                "requirement": prepared.requirement,
                "targetPcId": prepared.local_pc_id,
                "targetRoot": prepared.local_root,
                "runVerify": prepared.run_verify,
            }),
        )
        .await?;
    ensure!(trigger["ok"] == true, "从远端电脑迁回会话失败");

    let st_snap = Arc::clone(st);
    let local_root_snap = prepared.local_root.clone();
    let snap = tokio::task::spawn_blocking(move || {
        repo::snapshot_response(&st_snap, &local_root_snap, &json!({}), remote)
    })
    .await
    .context("刷新迁回会话快照线程异常退出")??;

    Ok(json!({
        "ok": true,
        "requirement": prepared.requirement,
        "reclaimedFromPcId": prepared.remote_pc_id,
        "root": prepared.local_root,
        "snapshot": snap,
    }))
}

fn reclaim_session(st: &Arc<State>, b: &Value, remote: bool) -> Result<Value> {
    let prepared = prepare_reclaim(st, b)?;
    let transport = st.peer_transport();
    let trigger = transport.peer_rpc(
        st,
        &prepared.remote_pc_id,
        "/handoff/remote-trigger",
        json!({
            "requirement": prepared.requirement,
            "targetPcId": prepared.local_pc_id,
            "targetRoot": prepared.local_root,
            "runVerify": prepared.run_verify,
        }),
    )?;
    ensure!(trigger["ok"] == true, "从远端电脑迁回会话失败");
    let snap = repo::snapshot_response(st, &prepared.local_root, &json!({}), remote)?;
    Ok(json!({
        "ok": true,
        "requirement": prepared.requirement,
        "reclaimedFromPcId": prepared.remote_pc_id,
        "root": prepared.local_root,
        "snapshot": snap,
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DispatchMode {
    Transfer,
    Patch,
}

impl DispatchMode {
    fn parse(raw: &str) -> Result<Self> {
        match raw.trim() {
            "transfer" => Ok(Self::Transfer),
            "patch" => Ok(Self::Patch),
            other => bail!("不支持的接力模式: {other}"),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Transfer => "transfer",
            Self::Patch => "patch",
        }
    }
}

struct PreparedDispatch {
    mode: DispatchMode,
    source_is_local: bool,
    source_pc_id: String,
    target_pc_id: String,
    root: String,
    requirement: String,
    candidate: Option<String>,
    base: Option<String>,
    effective_target_root: Option<String>,
    run_verify: bool,
    preview_only: bool,
}

fn prepare_dispatch(st: &State, b: &Value) -> Result<PreparedDispatch> {
    let mode = DispatchMode::parse(field(b, "mode")?)?;
    let root = field(b, "root")?.trim().to_owned();
    ensure!(!root.is_empty(), "缺少字段 root");
    let requirement = b
        .get("requirement")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let candidate = b
        .get("candidate")
        .or_else(|| b.get("sha"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let base = b
        .get("base")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let requirement_str = match mode {
        DispatchMode::Transfer => requirement.context("缺少字段 requirement")?,
        DispatchMode::Patch => match requirement {
            Some(req) => req,
            None if base.is_some() && candidate.is_some() => String::new(),
            None => bail!("缺少字段 requirement"),
        },
    };

    let raw_source = b
        .get("sourcePcId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("local");
    let raw_target = target_peer_id(b)?;
    let explicit_target_root = b
        .get("remoteRoot")
        .or_else(|| b.get("targetRoot"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let run_verify = b.get("runVerify").and_then(Value::as_bool).unwrap_or(false);
    let preview_only = b
        .get("previewOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (local_pc_id, _, _) = st.ensure_local_identity()?;
    let source_is_local =
        raw_source.is_empty() || raw_source == "local" || raw_source == local_pc_id;
    let target_is_local = raw_target == "local" || raw_target == local_pc_id;
    let source_pc_id = if source_is_local {
        local_pc_id.clone()
    } else {
        raw_source.to_owned()
    };
    let target_pc_id = if target_is_local {
        local_pc_id
    } else {
        raw_target.to_owned()
    };
    ensure!(source_pc_id != target_pc_id, "源电脑和目标电脑不能是同一台设备");

    let effective_target_root = if target_is_local {
        if let Some(tr) = explicit_target_root {
            Some(ensure_listed_repo(st, &tr)?)
        } else if !requirement_str.is_empty() {
            st.read_snapshot(|db| {
                Ok(db
                    .query_row(
                        "SELECT s.root FROM sessions s
                         JOIN listed_projects lp ON lp.root = s.root
                         WHERE s.id = ?1",
                        [&requirement_str],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?)
            })?
        } else {
            None
        }
    } else {
        explicit_target_root
    };

    Ok(PreparedDispatch {
        mode,
        source_is_local,
        source_pc_id,
        target_pc_id,
        root,
        requirement: requirement_str,
        candidate,
        base,
        effective_target_root,
        run_verify,
        preview_only,
    })
}

fn build_dispatch_payload(prep: &PreparedDispatch) -> Value {
    let mut payload = json!({
        "root": prep.root,
        "targetPcId": prep.target_pc_id,
    });
    if !prep.requirement.is_empty() {
        payload["requirement"] = json!(prep.requirement);
    }
    if let Some(ref target_root) = prep.effective_target_root {
        payload["targetRoot"] = json!(target_root);
    }
    match prep.mode {
        DispatchMode::Transfer => {
            payload["runVerify"] = json!(prep.run_verify);
        }
        DispatchMode::Patch => {
            if let Some(ref candidate) = prep.candidate {
                payload["candidate"] = json!(candidate);
            }
            if let Some(ref base) = prep.base {
                payload["base"] = json!(base);
            }
            if prep.preview_only {
                payload["previewOnly"] = json!(true);
            }
        }
    }
    payload
}

fn format_dispatch_response(prep: &PreparedDispatch, res: Value) -> Result<Value> {
    ensure!(res["ok"] == true, "跨机接力执行失败");
    let target_root = res
        .get("targetRoot")
        .and_then(Value::as_str)
        .or_else(|| {
            res.get("receipt")
                .and_then(|r| r.get("targetRoot"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("目标电脑未返回权威目标仓库路径")?
        .to_owned();
    let requirement = res
        .get("requirement")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| prep.requirement.clone());
    let mut out = json!({
        "ok": true,
        "mode": prep.mode.as_str(),
        "requirement": requirement,
        "targetPcId": prep.target_pc_id,
        "targetRoot": target_root,
    });
    for key in ["state", "transferId", "receipt", "appliedFiles", "preview", "files"] {
        if let Some(val) = res.get(key)
            && !val.is_null()
        {
            out[key] = val.clone();
        }
    }
    Ok(out)
}

async fn dispatch_handoff_route_async(st: &Arc<State>, b: &Value) -> Result<Value> {
    let st_prep = Arc::clone(st);
    let body = b.clone();
    let prep = tokio::task::spawn_blocking(move || prepare_dispatch(&st_prep, &body))
        .await
        .context("准备跨机接力分发线程异常退出")??;
    let payload = build_dispatch_payload(&prep);
    let res = match (prep.mode, prep.source_is_local) {
        (DispatchMode::Transfer, true) => transfer_session_async(st, &payload).await?,
        (DispatchMode::Transfer, false) => {
            st.peer_transport()
                .peer_rpc_async(st, &prep.source_pc_id, "/handoff/remote-trigger", payload)
                .await?
        }
        (DispatchMode::Patch, true) => send_patch_async(st, &payload).await?,
        (DispatchMode::Patch, false) => {
            st.peer_transport()
                .peer_rpc_async(st, &prep.source_pc_id, "/handoff/send-patch", payload)
                .await?
        }
    };
    format_dispatch_response(&prep, res)
}

fn dispatch_handoff_route_sync(st: &Arc<State>, b: &Value) -> Result<Value> {
    let prep = prepare_dispatch(st, b)?;
    let payload = build_dispatch_payload(&prep);
    let res = match (prep.mode, prep.source_is_local) {
        (DispatchMode::Transfer, true) => transfer_session(st, &payload)?,
        (DispatchMode::Transfer, false) => st.peer_transport().peer_rpc(
            st,
            &prep.source_pc_id,
            "/handoff/remote-trigger",
            payload,
        )?,
        (DispatchMode::Patch, true) => send_patch(st, &payload)?,
        (DispatchMode::Patch, false) => {
            st.peer_transport()
                .peer_rpc(st, &prep.source_pc_id, "/handoff/send-patch", payload)?
        }
    };
    format_dispatch_response(&prep, res)
}

fn map_repo(st: &State, b: &Value) -> Result<Value> {
    let peer_pc_id = target_peer_id(b)?;
    let raw_local_root = field(b, "localRoot")?;
    let local_root = ensure_listed_repo(st, raw_local_root)?;
    let remote_root = b
        .get("remoteRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    st.write("*", |db| {
        ensure_listed_repo_in_db(db, &local_root)?;
        if remote_root.is_empty() {
            db.execute(
                "DELETE FROM peer_repo_overrides WHERE peer_pc_id=? AND local_root=?",
                params![peer_pc_id, local_root],
            )?;
        } else {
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

pub(crate) fn is_async_handoff_route(route: &str) -> bool {
    matches!(
        route,
        "/handoff/dispatch"
            | "/handoff/transfer"
            | "/handoff/remote-trigger"
            | "/handoff/reclaim"
            | "/handoff/send-patch"
            | "/handoff/reconcile"
    )
}

pub(crate) async fn dispatch_handoff_async(
    st: &Arc<State>,
    route: &str,
    body: Value,
    device: Option<&str>,
) -> Result<Value> {
    match route {
        "/handoff/dispatch" => dispatch_handoff_route_async(st, &body).await,
        "/handoff/transfer" | "/handoff/remote-trigger" => transfer_session_async(st, &body).await,
        "/handoff/reclaim" => reclaim_session_async(st, &body, device.is_some()).await,
        "/handoff/send-patch" => send_patch_async(st, &body).await,
        "/handoff/reconcile" => reconcile_transfers_async(st, &body).await,
        _ => {
            let st_sync = Arc::clone(st);
            let route_owned = route.to_owned();
            let device_owned = device.map(str::to_owned);
            tokio::task::spawn_blocking(move || {
                handle_route(&st_sync, &route_owned, &body, device_owned.as_deref())
            })
            .await
            .context("跨机接力处理线程异常退出")?
        }
    }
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
        "/handoff/dispatch" => dispatch_handoff_route_sync(st, b),
        "/handoff/transfer" | "/handoff/remote-trigger" => transfer_session(st, b),
        "/handoff/receive-bundle" => receive_bundle(st, b, None),
        "/handoff/receive-media" => receive_media(st, b, None),
        "/handoff/receive-session" => receive_session(st, b, None),
        "/handoff/status" => handoff_status(st, b),
        "/handoff/reconcile" => reconcile_transfers_sync(st, b),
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
        "/handoff/receive-bundle" => receive_bundle(st, meta, Some(bytes)),
        "/handoff/receive-media" => receive_media(st, meta, Some(bytes)),
        "/handoff/receive-session" => receive_session(st, meta, Some(bytes)),
        "/handoff/receive-patch" => receive_patch(st, meta, Some(bytes)),
        _ => bail!("不支持的跨机二进制路由 {route}"),
    }
}
