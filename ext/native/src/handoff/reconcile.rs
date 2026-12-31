use super::git_bundle::ensure_listed_repo_in_db;
use crate::{
    repo,
    state::{State, now},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock, Mutex},
};

static IN_FLIGHT_TRANSFERS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub(super) struct InFlightTransferGuard {
    transfer_id: String,
    owned: bool,
}

impl InFlightTransferGuard {
    pub(super) fn try_acquire(transfer_id: &str) -> Option<Self> {
        let mut active = IN_FLIGHT_TRANSFERS
            .lock()
            .expect("in-flight handoff transfers lock poisoned");
        if active.insert(transfer_id.to_owned()) {
            Some(Self {
                transfer_id: transfer_id.to_owned(),
                owned: true,
            })
        } else {
            None
        }
    }

    pub(super) fn acquire(transfer_id: &str) -> Self {
        Self::try_acquire(transfer_id).unwrap_or_else(|| Self {
            transfer_id: transfer_id.to_owned(),
            owned: false,
        })
    }
}

impl Drop for InFlightTransferGuard {
    fn drop(&mut self) {
        if !self.owned {
            return;
        }
        let mut active = IN_FLIGHT_TRANSFERS
            .lock()
            .expect("in-flight handoff transfers lock poisoned");
        active.remove(&self.transfer_id);
    }
}

pub(super) fn record_prepared_outbound_in_tx(
    db: &Connection,
    transfer_id: &str,
    requirement: &str,
    root: &str,
    peer_pc_id: &str,
    prev_state: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO handoff_transfers(
            transfer_id, direction, requirement, root, peer_pc_id, prev_state, status, receipt, updated_at
         ) VALUES (?1, 'outbound', ?2, ?3, ?4, ?5, 'prepared', NULL, ?6)",
        params![transfer_id, requirement, root, peer_pc_id, prev_state, now()],
    )?;
    Ok(())
}

pub(super) fn finalize_outbound_transfer(
    st: &Arc<State>,
    transfer_id: &str,
    requirement: &str,
    root: &str,
    target_pc_id: &str,
    receipt: Value,
) -> Result<Value> {
    let gate = st.gate("session", requirement);
    let _guard = gate.lock().expect("session lock poisoned");
    let current_state = st.read(|db| {
        Ok(db
            .query_row(
                "SELECT state FROM sessions WHERE id=?",
                [requirement],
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
    let receipt_json = serde_json::to_string(&receipt)?;
    let removed = st.write(root, |db| {
        let changed = db.execute(
            "UPDATE sessions SET state='handed_off',handoff_to_pc=?,analyzing=0,analysis=NULL,analysis_started_at=NULL,candidate_run=NULL,dir=NULL WHERE id=? AND state='handing_off'",
            params![target_pc_id, requirement],
        )?;
        ensure!(
            changed == 1,
            "会话迁移终态提交失败：会话状态不再为 handing_off"
        );
        db.execute(
            "UPDATE handoff_transfers SET status='committed', receipt=?1, updated_at=?2
             WHERE transfer_id=?3 AND direction='outbound'",
            params![receipt_json, now(), transfer_id],
        )?;
        repo::log(
            db,
            requirement,
            None,
            None,
            &json!({
                "kind": "handoff",
                "direction": "outbound",
                "targetPcId": target_pc_id,
                "targetRoot": target_root,
            }),
        )?;
        db.execute("DELETE FROM board_cursors WHERE requirement=?", [requirement])?;
        db.execute(
            "DELETE FROM native_queued_messages WHERE requirement=?",
            [requirement],
        )?;
        repo::coordinator::storage::reset_for_handoff(db, requirement)
    })?;
    let _ = repo::cleanup_delivery(st, root, requirement, None);
    drop(_guard);
    repo::coordinator::cleanup(st, removed);
    st.notify("attention");
    Ok(json!({
        "ok": true,
        "transferId": transfer_id,
        "requirement": requirement,
        "targetPcId": target_pc_id,
        "targetRoot": target_root,
        "state": "handed_off",
        "receipt": receipt,
    }))
}

pub(super) fn rollback_outbound_transfer(
    st: &State,
    transfer_id: &str,
    requirement: &str,
    root: &str,
    prev_state: &str,
) {
    let restored = match prev_state.trim() {
        "" | "handing_off" => "stopped",
        other => other,
    };
    let gate = st.gate("session", requirement);
    let _guard = gate.lock().expect("session lock poisoned");
    let _ = st.write(root, |db| {
        db.execute(
            "UPDATE sessions SET state=?1 WHERE id=?2 AND state='handing_off'",
            params![restored, requirement],
        )?;
        db.execute(
            "UPDATE handoff_transfers SET status='rolled_back', updated_at=?1
             WHERE transfer_id=?2 AND direction='outbound' AND status='prepared'",
            params![now(), transfer_id],
        )?;
        Ok(())
    });
}

pub(crate) fn handoff_status(st: &State, b: &Value) -> Result<Value> {
    let transfer_id = b
        .get("transferId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let requirement = b
        .get("requirement")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if transfer_id.is_none() && requirement.is_none() {
        bail!("缺少 transferId 或 requirement");
    }
    let root_filter_raw = b
        .get("targetRoot")
        .or_else(|| b.get("root"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    st.read_snapshot(|db| {
        let root_filter = match root_filter_raw {
            Some(raw) => Some(ensure_listed_repo_in_db(db, raw)?),
            None => None,
        };
        if let Some(tid) = transfer_id {
            let row = db
                .query_row(
                    "SELECT requirement, root, status, receipt FROM handoff_transfers
                     WHERE transfer_id = ?1 AND direction = 'inbound'",
                    [tid],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                        ))
                    },
                )
                .optional()?;
            if let Some((stored_req, stored_root, status, receipt_raw)) = row
                && status == "committed"
                && requirement.is_none_or(|req| req == stored_req)
                && root_filter.as_deref().is_none_or(|rf| rf == stored_root)
            {
                let receipt = parse_stored_receipt(receipt_raw.as_deref(), tid, &stored_req, &stored_root);
                return Ok(json!({
                    "committed": true,
                    "transferId": tid,
                    "receipt": receipt,
                }));
            }
            return Ok(json!({ "committed": false }));
        }

        let req = requirement.expect("checked transfer_id or requirement is present");
        let row = if let Some(rf) = root_filter.as_deref() {
            db.query_row(
                "SELECT transfer_id, root, receipt FROM handoff_transfers
                 WHERE requirement = ?1 AND root = ?2 AND direction = 'inbound' AND status = 'committed'
                 ORDER BY updated_at DESC, rowid DESC
                 LIMIT 1",
                params![req, rf],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?
        } else {
            db.query_row(
                "SELECT transfer_id, root, receipt FROM handoff_transfers
                 WHERE requirement = ?1 AND direction = 'inbound' AND status = 'committed'
                 ORDER BY updated_at DESC, rowid DESC
                 LIMIT 1",
                [req],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?
        };
        if let Some((tid, stored_root, receipt_raw)) = row {
            let receipt = parse_stored_receipt(receipt_raw.as_deref(), &tid, req, &stored_root);
            return Ok(json!({
                "committed": true,
                "transferId": tid,
                "receipt": receipt,
            }));
        }
        Ok(json!({ "committed": false }))
    })
}

fn parse_stored_receipt(
    receipt_raw: Option<&str>,
    transfer_id: &str,
    requirement: &str,
    target_root: &str,
) -> Value {
    receipt_raw
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_else(|| {
            json!({
                "ok": true,
                "transferId": transfer_id,
                "requirement": requirement,
                "targetRoot": target_root,
            })
        })
}

#[derive(Clone, Debug)]
struct PendingOutboundTransfer {
    transfer_id: String,
    requirement: String,
    root: String,
    peer_pc_id: String,
    prev_state: Option<String>,
}

fn parse_reconcile_filters(b: &Value) -> (Option<String>, Option<String>) {
    let requirement = b
        .get("requirement")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let peer_id = b
        .get("peerId")
        .or_else(|| b.get("peerPcId"))
        .or_else(|| b.get("targetPcId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (requirement, peer_id)
}

fn list_pending_outbound(
    st: &State,
    requirement: Option<&str>,
    peer_id: Option<&str>,
) -> Result<Vec<PendingOutboundTransfer>> {
    st.read_snapshot(|db| {
        let mut stmt = db.prepare_cached(
            "SELECT transfer_id, requirement, root, peer_pc_id, prev_state
             FROM handoff_transfers
             WHERE direction = 'outbound'
               AND status = 'prepared'
               AND (?1 IS NULL OR requirement = ?1)
               AND (?2 IS NULL OR peer_pc_id = ?2)
             ORDER BY updated_at ASC, rowid ASC",
        )?;
        let rows = stmt
            .query_map(params![requirement, peer_id], |r| {
                Ok(PendingOutboundTransfer {
                    transfer_id: r.get(0)?,
                    requirement: r.get(1)?,
                    root: r.get(2)?,
                    peer_pc_id: r.get(3)?,
                    prev_state: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

enum PrecheckOutcome {
    NeedsRemoteStatus,
    AlreadySettled,
}

fn precheck_pending_outbound(
    st: &State,
    row: &PendingOutboundTransfer,
) -> Result<PrecheckOutcome> {
    let gate = st.gate("session", &row.requirement);
    let _guard = gate.lock().expect("session lock poisoned");
    let current_state = st.read(|db| {
        Ok(db
            .query_row(
                "SELECT state FROM sessions WHERE id=?",
                [&row.requirement],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    })?;
    if current_state.as_deref() == Some("handing_off") {
        return Ok(PrecheckOutcome::NeedsRemoteStatus);
    }
    let next_status = if current_state.as_deref() == Some("handed_off") {
        "committed"
    } else {
        "rolled_back"
    };
    let _ = st.write_silent(|db| {
        db.execute(
            "UPDATE handoff_transfers SET status=?1, updated_at=?2
             WHERE transfer_id=?3 AND direction='outbound' AND status='prepared'",
            params![next_status, now(), &row.transfer_id],
        )?;
        Ok(())
    });
    Ok(PrecheckOutcome::AlreadySettled)
}

pub(super) fn extract_committed_receipt(
    status_resp: &Value,
    transfer_id: &str,
    requirement: &str,
    fallback_target_root: Option<&str>,
) -> Value {
    if let Some(receipt) = status_resp.get("receipt").filter(|v| v.is_object()) {
        return receipt.clone();
    }
    let mut receipt = json!({
        "ok": true,
        "transferId": transfer_id,
        "requirement": requirement,
    });
    if let Some(root) = fallback_target_root.filter(|s| !s.is_empty()) {
        receipt["targetRoot"] = json!(root);
    }
    receipt
}

enum ReconcileOutcome {
    Finalized,
    RolledBack,
    Pending,
}

fn settle_status_response(
    st: &Arc<State>,
    row: &PendingOutboundTransfer,
    status_resp: &Value,
) -> Result<ReconcileOutcome> {
    if status_resp.get("committed") == Some(&Value::Bool(true)) {
        let receipt =
            extract_committed_receipt(status_resp, &row.transfer_id, &row.requirement, None);
        finalize_outbound_transfer(
            st,
            &row.transfer_id,
            &row.requirement,
            &row.root,
            &row.peer_pc_id,
            receipt,
        )?;
        Ok(ReconcileOutcome::Finalized)
    } else if status_resp.get("committed") == Some(&Value::Bool(false)) {
        let prev = row.prev_state.as_deref().unwrap_or("stopped");
        rollback_outbound_transfer(st, &row.transfer_id, &row.requirement, &row.root, prev);
        Ok(ReconcileOutcome::RolledBack)
    } else {
        Ok(ReconcileOutcome::Pending)
    }
}

pub(crate) async fn reconcile_transfers_async(st: &Arc<State>, b: &Value) -> Result<Value> {
    let (requirement, peer_id) = parse_reconcile_filters(b);
    let st_list = Arc::clone(st);
    let pending_rows = tokio::task::spawn_blocking(move || {
        list_pending_outbound(&st_list, requirement.as_deref(), peer_id.as_deref())
    })
    .await
    .context("读取待对账迁移记录线程异常退出")??;

    let transport = st.peer_transport();
    let mut finalized: usize = 0;
    let mut rolled_back: usize = 0;
    let mut pending: usize = 0;

    for row in pending_rows {
        let Some(_in_flight_guard) = InFlightTransferGuard::try_acquire(&row.transfer_id) else {
            pending += 1;
            continue;
        };
        let st_pre = Arc::clone(st);
        let row_pre = row.clone();
        let precheck =
            tokio::task::spawn_blocking(move || precheck_pending_outbound(&st_pre, &row_pre))
                .await
                .context("检查迁移记录状态线程异常退出")??;
        if matches!(precheck, PrecheckOutcome::AlreadySettled) {
            continue;
        }
        let status_body = json!({
            "transferId": row.transfer_id,
            "requirement": row.requirement,
        });
        match transport
            .peer_rpc_async(st, &row.peer_pc_id, "/handoff/status", status_body)
            .await
        {
            Ok(resp) => {
                let st_settle = Arc::clone(st);
                let row_settle = row.clone();
                match tokio::task::spawn_blocking(move || {
                    settle_status_response(&st_settle, &row_settle, &resp)
                })
                .await
                .context("收敛迁移状态线程异常退出")?
                {
                    Ok(ReconcileOutcome::Finalized) => finalized += 1,
                    Ok(ReconcileOutcome::RolledBack) => rolled_back += 1,
                    Ok(ReconcileOutcome::Pending) => pending += 1,
                    Err(err) => {
                        log::warn!("收敛迁移记录 {} 失败: {err:#}", row.transfer_id);
                        pending += 1;
                    }
                }
            }
            Err(_) => {
                pending += 1;
            }
        }
    }

    Ok(json!({
        "ok": true,
        "finalized": finalized,
        "rolledBack": rolled_back,
        "pending": pending,
    }))
}

pub(crate) fn reconcile_transfers_sync(st: &Arc<State>, b: &Value) -> Result<Value> {
    let (requirement, peer_id) = parse_reconcile_filters(b);
    let pending_rows = list_pending_outbound(st, requirement.as_deref(), peer_id.as_deref())?;
    let transport = st.peer_transport();
    let mut finalized: usize = 0;
    let mut rolled_back: usize = 0;
    let mut pending: usize = 0;

    for row in pending_rows {
        let Some(_in_flight_guard) = InFlightTransferGuard::try_acquire(&row.transfer_id) else {
            pending += 1;
            continue;
        };
        if matches!(
            precheck_pending_outbound(st, &row)?,
            PrecheckOutcome::AlreadySettled
        ) {
            continue;
        }
        let status_body = json!({
            "transferId": row.transfer_id,
            "requirement": row.requirement,
        });
        match transport.peer_rpc(st, &row.peer_pc_id, "/handoff/status", status_body) {
            Ok(resp) => match settle_status_response(st, &row, &resp) {
                Ok(ReconcileOutcome::Finalized) => finalized += 1,
                Ok(ReconcileOutcome::RolledBack) => rolled_back += 1,
                Ok(ReconcileOutcome::Pending) => pending += 1,
                Err(err) => {
                    log::warn!("收敛迁移记录 {} 失败: {err:#}", row.transfer_id);
                    pending += 1;
                }
            },
            Err(_) => {
                pending += 1;
            }
        }
    }

    Ok(json!({
        "ok": true,
        "finalized": finalized,
        "rolledBack": rolled_back,
        "pending": pending,
    }))
}

#[allow(dead_code)]
pub(crate) async fn reconcile_peer_transfers_async(st: &Arc<State>, peer_id: &str) {
    let peer_id = peer_id.trim();
    if peer_id.is_empty() {
        return;
    }
    if let Err(err) = reconcile_transfers_async(st, &json!({ "peerId": peer_id })).await {
        log::warn!("对账远端电脑 {peer_id} 遗留迁移失败: {err:#}");
    }
}
