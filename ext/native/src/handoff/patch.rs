use super::{
    git_bundle::{RepoIdentity, ensure_listed_repo, refresh_repo_identity},
    transfer::{decode_payload_bytes, target_peer_id},
};
use crate::{
    project, repo,
    state::{State, field},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

struct PreparedPatch {
    target_pc_id: String,
    local_pc_id: String,
    local_pc_name: String,
    base: String,
    candidate: String,
    files: Vec<String>,
    patch_bytes: Vec<u8>,
    preview_only: bool,
    resolved_target_root: Option<String>,
    repo_ident: Option<RepoIdentity>,
}

fn prepare_send_patch(st: &State, b: &Value) -> Result<PreparedPatch> {
    let root = field(b, "root")?;
    let target_pc_id = target_peer_id(b)?.to_owned();
    let preview_only = b
        .get("previewOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let explicit_target_root = b
        .get("targetRoot")
        .or_else(|| b.get("remoteRoot"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let given_base = b
        .get("base")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let given_sha = b
        .get("candidate")
        .and_then(Value::as_str)
        .or_else(|| b.get("sha").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (base, sha) = match (given_base, given_sha) {
        (Some(base), Some(sha)) => (base.to_owned(), sha.to_owned()),
        _ => {
            let requirement = field(b, "requirement")?;
            st.read(|db| {
                let r = repo::session(db, requirement)?;
                ensure!(r["root"] == root, "会话不属于此仓库");
                let base = given_base
                    .map(str::to_owned)
                    .unwrap_or_else(|| r["base"].as_str().unwrap_or("").to_owned());
                ensure!(!base.is_empty(), "缺少字段 base");
                let sha = given_sha
                    .map(str::to_owned)
                    .or_else(|| {
                        r["candidate"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .context("当前会话没有可投递的候选补丁")?;
                Ok((base, sha))
            })?
        }
    };

    let (patch_bytes, files) = project::export_binary_patch(Path::new(root), &base, &sha)?;
    ensure!(!patch_bytes.is_empty(), "所选提交范围没有可投递的代码改动");

    let resolved_target_root = match explicit_target_root {
        Some(tr) => Some(tr),
        None => st.read(|db| {
            Ok(db
                .query_row(
                    "SELECT remote_root FROM peer_repo_overrides WHERE peer_pc_id=? AND local_root=?",
                    params![target_pc_id, root],
                    |r| r.get::<_, String>(0),
                )
                .optional()?)
        })?,
    };
    let repo_ident = if resolved_target_root.is_none() {
        Some(refresh_repo_identity(st, Path::new(root))?)
    } else {
        None
    };
    let (local_pc_id, local_pc_name, _) = st.ensure_local_identity()?;

    Ok(PreparedPatch {
        target_pc_id,
        local_pc_id,
        local_pc_name,
        base,
        candidate: sha,
        files,
        patch_bytes,
        preview_only,
        resolved_target_root,
        repo_ident,
    })
}

fn negotiate_patch_body(ident: &RepoIdentity) -> Value {
    json!({
        "fingerprint": ident.fingerprint,
        "originUrl": ident.origin_url,
        "rootCommit": ident.root_commit,
        "wants": [],
        "allowManagedInit": false,
    })
}

fn receive_patch_meta(prepared: &PreparedPatch, target_root: &str) -> Value {
    json!({
        "sourcePcId": prepared.local_pc_id,
        "sourcePcName": prepared.local_pc_name,
        "targetRoot": target_root,
        "base": prepared.base,
        "candidate": prepared.candidate,
        "files": prepared.files,
        "previewOnly": prepared.preview_only,
    })
}

pub(crate) async fn send_patch_async(st: &Arc<State>, b: &Value) -> Result<Value> {
    let st_prep = Arc::clone(st);
    let body = b.clone();
    let prepared = tokio::task::spawn_blocking(move || prepare_send_patch(&st_prep, &body))
        .await
        .context("准备补丁投递线程异常退出")??;

    let transport = st.peer_transport();
    let target_root = match &prepared.resolved_target_root {
        Some(tr) => tr.clone(),
        None => {
            let ident = prepared
                .repo_ident
                .as_ref()
                .context("缺少仓库身份信息以协商补丁目标路径")?;
            let neg = transport
                .peer_rpc_async(
                    st,
                    &prepared.target_pc_id,
                    "/handoff/negotiate",
                    negotiate_patch_body(ident),
                )
                .await?;
            field(&neg, "targetRoot")?.to_owned()
        }
    };

    let meta = receive_patch_meta(&prepared, &target_root);
    transport
        .peer_upload_async(
            st,
            &prepared.target_pc_id,
            "/handoff/receive-patch",
            meta,
            prepared.patch_bytes,
        )
        .await
}

pub(crate) fn send_patch(st: &Arc<State>, b: &Value) -> Result<Value> {
    let prepared = prepare_send_patch(st, b)?;
    let transport = st.peer_transport();
    let target_root = match &prepared.resolved_target_root {
        Some(tr) => tr.clone(),
        None => {
            let ident = prepared
                .repo_ident
                .as_ref()
                .context("缺少仓库身份信息以协商补丁目标路径")?;
            let neg = transport.peer_rpc(
                st,
                &prepared.target_pc_id,
                "/handoff/negotiate",
                negotiate_patch_body(ident),
            )?;
            field(&neg, "targetRoot")?.to_owned()
        }
    };

    let meta = receive_patch_meta(&prepared, &target_root);
    transport.peer_upload(
        st,
        &prepared.target_pc_id,
        "/handoff/receive-patch",
        meta,
        prepared.patch_bytes,
    )
}

pub(crate) fn receive_patch(
    st: &Arc<State>,
    meta: &Value,
    raw_patch: Option<Vec<u8>>,
) -> Result<Value> {
    let raw_target_root = field(meta, "targetRoot")?;
    let canonical_root = ensure_listed_repo(st, raw_target_root)?;
    let target_root = canonical_root.as_str();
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
