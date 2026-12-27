use super::{
    chunks::{FRAME, PriorityClass, Receiver, classify_json_priority, random_hex},
    config::Config,
    crypto::{
        BinaryPayload, ClientChannel, ClientHandshake, DirectEndpointCandidate, MutualGrantPayload,
        PairLink, PairToken, PathSwitchFrame, PeerCaps, PeerIntroduction, TransportCaps,
        build_direct_client_ws_url, decode, merge_cap_names, valid_id, validate_direct_ws_url,
        validate_redeem_bundle, validate_relay_url, verify_peer_introduction,
    },
    lan_discovery::LanDiscovery,
};
use crate::state::{State, field, now};
use anyhow::{Context, Result, anyhow, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::TcpStream,
    runtime::Handle,
    sync::{Notify, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{self, Instant},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};
use workbench_protocol::{RELAY_BINARY_HEADER, base64_encode, build_client_ws_url};

mod pairing;
mod rpc;
mod worker;

use worker::run_peer_worker;

type WsSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(crate) const DIRECT_PROBE_TIMEOUT: Duration = Duration::from_millis(800);
const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const RPC_TIMEOUT: Duration = Duration::from_secs(60);
const MEDIA_RPC_TIMEOUT: Duration = Duration::from_secs(180);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PeerLinkMode {
    Direct,
    Relay,
    Offline,
}

impl PeerLinkMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Relay => "relay",
            Self::Offline => "offline",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LocalPeerIdentity {
    pub pc_id: String,
    pub name: String,
    pub secret_key_hex: String,
    pub relay_url: String,
    pub client_ticket: String,
    pub direct_endpoints: Vec<String>,
}

impl LocalPeerIdentity {
    pub(super) fn from_config(cfg: &Config, direct_endpoints: Vec<String>) -> Self {
        Self {
            pc_id: cfg.pc.clone(),
            name: cfg.name.clone(),
            secret_key_hex: cfg.secret_key_hex(),
            relay_url: if cfg.enabled && cfg.tunnel_configured() {
                cfg.tunnel_ws_url()
            } else {
                String::new()
            },
            client_ticket: cfg.direct_only_ticket("client"),
            direct_endpoints,
        }
    }

    fn peer_info_json(&self) -> Value {
        json!({
            "relay_url": self.relay_url,
            "client_ticket": self.client_ticket,
            "direct_endpoints": self.direct_endpoints,
        })
    }
}

#[derive(Debug, Clone)]
struct StoredPeer {
    pc_id: String,
    name: String,
    host_public_key: String,
    relay_url: String,
    client_ticket: String,
    direct_endpoints: Vec<String>,
    role: String,
    created_at: i64,
    last_seen_at: i64,
}

struct WorkerStatus {
    link_mode: PeerLinkMode,
    connection_id: Option<String>,
    active_endpoint: Option<String>,
    rtt_ms: Option<u64>,
    attempted: bool,
}

enum WorkerCall {
    Json {
        id: String,
        route: String,
        body: Value,
        priority: PriorityClass,
        reply: oneshot::Sender<Result<Value>>,
    },
    BinaryUpload {
        id: String,
        route: String,
        meta: Value,
        bytes: Vec<u8>,
        reply: oneshot::Sender<Result<Value>>,
    },
    RefreshConfig,
    Shutdown,
}

struct WorkerEntry {
    tx: mpsc::Sender<WorkerCall>,
    status: Arc<Mutex<WorkerStatus>>,
    task: JoinHandle<()>,
}

struct OutboundPairEntry {
    session_id: String,
    peer_id: String,
    peer_name: String,
    code: String,
    host_public_key: String,
    expires_at: Instant,
    approve_tx: watch::Sender<bool>,
    cancel_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub(crate) struct PeerPool {
    st: Arc<State>,
    rt: Handle,
    local: Arc<Mutex<LocalPeerIdentity>>,
    lan: Arc<LanDiscovery>,
    shutdown: AtomicBool,
    workers: Mutex<HashMap<String, WorkerEntry>>,
    outbound_pending: Mutex<Option<OutboundPairEntry>>,
    introductions: Arc<Mutex<HashMap<String, PeerIntroduction>>>,
}

impl Drop for PeerPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl PeerPool {
    pub(crate) fn new(
        st: Arc<State>,
        rt: Handle,
        local: LocalPeerIdentity,
        lan: Arc<LanDiscovery>,
    ) -> Arc<Self> {
        let pool = Arc::new(Self {
            st,
            rt,
            local: Arc::new(Mutex::new(local)),
            lan,
            shutdown: AtomicBool::new(false),
            workers: Mutex::new(HashMap::new()),
            outbound_pending: Mutex::new(None),
            introductions: Arc::new(Mutex::new(HashMap::new())),
        });
        pool.sync_workers();
        pool
    }

    pub(crate) fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    fn shutdown_handles(&self) -> Vec<JoinHandle<()>> {
        self.shutdown.store(true, Ordering::SeqCst);
        let mut handles = Vec::new();
        if let Some(entry) = self
            .outbound_pending
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
        {
            let _ = entry.cancel_tx.send(true);
            entry.task.abort();
            handles.push(entry.task);
        }
        let drained: Vec<WorkerEntry> = self
            .workers
            .lock()
            .ok()
            .map(|mut guard| guard.drain().map(|(_, entry)| entry).collect())
            .unwrap_or_default();
        for entry in drained {
            let _ = entry.tx.try_send(WorkerCall::Shutdown);
            entry.task.abort();
            handles.push(entry.task);
        }
        handles
    }

    pub(crate) fn shutdown(&self) {
        let _ = self.shutdown_handles();
    }

    pub(crate) async fn shutdown_async(&self) {
        let handles = self.shutdown_handles();
        for handle in handles {
            let _ = handle.await;
        }
    }

    pub(crate) fn update_local_identity(&self, next: LocalPeerIdentity) {
        *self.local.lock().expect("local identity lock poisoned") = next;
        if self.is_shutdown() {
            return;
        }
        let senders: Vec<mpsc::Sender<WorkerCall>> = self
            .workers
            .lock()
            .expect("peer workers lock poisoned")
            .values()
            .map(|w| w.tx.clone())
            .collect();
        for tx in senders {
            let _ = tx.try_send(WorkerCall::RefreshConfig);
        }
    }

    pub(crate) fn sync_workers(self: &Arc<Self>) {
        if self.is_shutdown() {
            return;
        }
        if let Ok(stored) = load_all_peers(&self.st) {
            self.sync_workers_with(&stored);
        }
    }

    pub(crate) async fn sync_workers_async(self: &Arc<Self>) {
        if self.is_shutdown() {
            return;
        }
        let pool = self.clone();
        let _ = tokio::task::spawn_blocking(move || pool.sync_workers()).await;
    }

    pub(crate) fn spawn_sync_workers(self: &Arc<Self>) {
        if self.is_shutdown() {
            return;
        }
        let pool = self.clone();
        self.rt.spawn_blocking(move || pool.sync_workers());
    }

    fn sync_workers_with(self: &Arc<Self>, stored: &[StoredPeer]) {
        if self.is_shutdown() {
            return;
        }
        let wanted: HashMap<&str, &StoredPeer> =
            stored.iter().map(|p| (p.pc_id.as_str(), p)).collect();

        let mut guard = self.workers.lock().expect("peer workers lock poisoned");
        if self.is_shutdown() {
            return;
        }
        let stale: Vec<String> = guard
            .keys()
            .filter(|id| !wanted.contains_key(id.as_str()))
            .cloned()
            .collect();
        for id in stale {
            if let Some(entry) = guard.remove(&id) {
                let _ = entry.tx.try_send(WorkerCall::Shutdown);
                entry.task.abort();
            }
        }

        for peer in stored {
            if let Some(existing) = guard.get(&peer.pc_id) {
                if !existing.task.is_finished() {
                    continue;
                }
                guard.remove(&peer.pc_id);
            }
            let (tx, rx) = mpsc::channel(64);
            let status = Arc::new(Mutex::new(WorkerStatus {
                link_mode: PeerLinkMode::Offline,
                connection_id: None,
                active_endpoint: None,
                rtt_ms: None,
                attempted: false,
            }));
            let st = self.st.clone();
            let local = self.local.clone();
            let lan = self.lan.clone();
            let intros = self.introductions.clone();
            let status_clone = status.clone();
            let peer_pc = peer.pc_id.clone();
            let task = self.rt.spawn(async move {
                run_peer_worker(st, local, lan, intros, peer_pc, status_clone, rx).await;
            });
            guard.insert(peer.pc_id.clone(), WorkerEntry { tx, status, task });
        }
    }

    pub(crate) fn store_verified_introduction(&self, intro: PeerIntroduction) {
        insert_verified_introduction(&self.st, &self.introductions, intro);
    }

    pub(crate) fn pending_introductions(&self) -> Vec<PeerIntroduction> {
        let mut list: Vec<PeerIntroduction> = self
            .introductions
            .lock()
            .expect("introductions lock poisoned")
            .values()
            .cloned()
            .collect();
        list.sort_by(|a, b| a.peer_pc.cmp(&b.peer_pc));
        list
    }

    pub(crate) fn pending_introductions_json(&self) -> Vec<Value> {
        self.pending_introductions()
            .iter()
            .map(peer_introduction_json)
            .collect()
    }

    pub(crate) fn outbound_pending_json(&self) -> Value {
        if self.is_shutdown() {
            return Value::Null;
        }
        let mut guard = self
            .outbound_pending
            .lock()
            .expect("outbound pending lock poisoned");
        let now_inst = Instant::now();
        if guard.as_ref().is_some_and(|p| p.expires_at <= now_inst)
            && let Some(expired) = guard.take()
        {
            let _ = expired.cancel_tx.send(true);
        }
        match guard.as_ref() {
            Some(p) => json!({
                "sessionId": p.session_id,
                "peerId": p.peer_id,
                "peerName": p.peer_name,
                "code": p.code,
                "hostPublicKey": p.host_public_key,
                "expiresInMs": p.expires_at.saturating_duration_since(now_inst).as_millis() as u64,
            }),
            None => Value::Null,
        }
    }

    pub(crate) fn sync_and_list_peers(self: &Arc<Self>) -> Result<Value> {
        self.lan.probe_now();
        let stored = load_all_peers(&self.st)?;
        self.sync_workers_with(&stored);
        Ok(self.list_peers_from(&stored))
    }

    fn list_peers_from(&self, stored: &[StoredPeer]) -> Value {
        let peers = self.peer_summaries_from(stored);
        let lan_peers = self.lan.peers();
        let intros = self.pending_introductions_json();
        let outbound_pending = self.outbound_pending_json();
        json!({
            "peers": peers,
            "lanPeers": lan_peers,
            "introductions": intros,
            "outboundPending": outbound_pending,
        })
    }

    pub(crate) fn peer_summaries(&self) -> Result<Vec<Value>> {
        let stored = load_all_peers(&self.st)?;
        Ok(self.peer_summaries_from(&stored))
    }

    fn peer_summaries_from(&self, stored: &[StoredPeer]) -> Vec<Value> {
        let workers = self.workers.lock().expect("peer workers lock poisoned");
        stored
            .iter()
            .map(|p| {
                let status = workers
                    .get(&p.pc_id)
                    .map(|entry| entry.status.lock().expect("worker status lock poisoned"));
                peer_summary_json(p, status.as_deref())
            })
            .collect()
    }

    pub(crate) fn sync_and_owner_overview(self: &Arc<Self>) -> Vec<Value> {
        let Ok((stored, mut overrides)) = load_peers_and_overrides(&self.st) else {
            return Vec::new();
        };
        self.sync_workers_with(&stored);
        let workers = self.workers.lock().expect("peer workers lock poisoned");
        stored
            .into_iter()
            .filter(|p| p.role == "owner")
            .map(|p| {
                let (link_mode, rtt_ms) = match workers.get(&p.pc_id) {
                    Some(entry) => {
                        let st = entry.status.lock().expect("worker status lock poisoned");
                        (st.link_mode, st.rtt_ms)
                    }
                    None => (PeerLinkMode::Offline, None),
                };
                let peer_overrides = overrides.remove(&p.pc_id).unwrap_or_default();
                owner_peer_overview_json(&p, link_mode, rtt_ms, peer_overrides)
            })
            .collect()
    }

    pub(crate) fn configure_peer(self: &Arc<Self>, body: &Value) -> Result<Value> {
        let peer_id = body
            .get("peerId")
            .or_else(|| body.get("pcId"))
            .and_then(Value::as_str)
            .context("缺少 peerId")?;
        ensure!(valid_id(peer_id), "无效的节点 ID");

        if body["remove"].as_bool() == Some(true) {
            self.st.write("*", |db| {
                db.execute("DELETE FROM remote_peers WHERE pc_id=?", [peer_id])?;
                Ok(())
            })?;
            self.st.notify("remote");
            return self.sync_and_list_peers();
        }

        self.st.write("*", |db| {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM remote_peers WHERE pc_id=?)",
                [peer_id],
                |r| r.get(0),
            )?;
            ensure!(exists, "未找到该远端 PC");
            if let Some(name) = body
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 512)
            {
                db.execute(
                    "UPDATE remote_peers SET name=? WHERE pc_id=?",
                    params![name, peer_id],
                )?;
            }
            if let Some(arr) = body.get("directEndpoints").and_then(Value::as_array) {
                let mut eps = Vec::with_capacity(arr.len());
                for item in arr {
                    let ep = item.as_str().context("直连地址须为字符串")?.trim();
                    validate_direct_ws_url(ep)?;
                    eps.push(ep.to_owned());
                }
                db.execute(
                    "UPDATE remote_peers SET direct_endpoints=? WHERE pc_id=?",
                    params![serde_json::to_string(&eps)?, peer_id],
                )?;
            }
            if let Some(relay_url) = body.get("relayUrl").and_then(Value::as_str) {
                let trimmed = relay_url.trim();
                if !trimmed.is_empty() {
                    validate_relay_or_direct_ws(trimmed)?;
                }
                db.execute(
                    "UPDATE remote_peers SET relay_url=? WHERE pc_id=?",
                    params![trimmed, peer_id],
                )?;
            }
            Ok(())
        })?;
        self.st.notify("remote");
        let stored = load_all_peers(&self.st)?;
        self.sync_workers_with(&stored);
        if let Some(entry) = self
            .workers
            .lock()
            .expect("peer workers lock poisoned")
            .get(peer_id)
        {
            let _ = entry.tx.try_send(WorkerCall::RefreshConfig);
        }
        Ok(self.list_peers_from(&stored))
    }
}

fn validate_relay_or_direct_ws(url: &str) -> Result<()> {
    validate_relay_url(url)
        .or_else(|_| validate_direct_ws_url(url))
        .map(|_| ())
}

fn client_caps(binary: bool) -> TransportCaps {
    let mut caps = TransportCaps::all();
    caps.binary = binary;
    caps
}

pub(super) async fn dial_ws(
    ws_url: &str,
    ticket: &str,
    timeout_dur: Duration,
) -> Result<(WsSocket, bool)> {
    let mut req = ws_url.into_client_request()?;
    req.headers_mut()
        .insert("Authorization", format!("Bearer {ticket}").parse()?);
    let limits = WebSocketConfig::default()
        .max_frame_size(Some(FRAME))
        .max_message_size(Some(FRAME));
    let (socket, response) = time::timeout(
        timeout_dur,
        connect_async_with_config(req, Some(limits), true),
    )
    .await??;
    let binary = response
        .headers()
        .get(RELAY_BINARY_HEADER)
        .is_some_and(|v| v == "1");
    Ok((socket, binary))
}

async fn recv_handshake_ack(socket: &mut WsSocket, expected_conn: &str) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let msg = time::timeout_at(deadline, socket.next())
            .await
            .context("握手响应超时")?
            .context("连接已关闭")??;
        match msg {
            Message::Text(text) => {
                let val: Value = serde_json::from_str(&text)?;
                match val.get("kind").and_then(Value::as_str) {
                    Some("ping") => {
                        if let Some(ts) = val["ts"].as_u64() {
                            let pong = json!({"kind": "pong", "ts": ts}).to_string();
                            time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(pong.into())))
                                .await??;
                        }
                    }
                    Some("handshake")
                        if val.get("conn").and_then(Value::as_str) == Some(expected_conn) =>
                    {
                        return Ok(val["data"].clone());
                    }
                    _ => bail!("收到非预期的握手消息"),
                }
            }
            Message::Ping(d) => {
                time::timeout(WRITE_TIMEOUT, socket.send(Message::Pong(d))).await??;
            }
            Message::Pong(_) => {}
            _ => bail!("握手期间连接异常关闭"),
        }
    }
}

async fn recv_encrypted_control(
    socket: &mut WsSocket,
    channel: &mut ClientChannel,
) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let msg = time::timeout_at(deadline, socket.next())
            .await
            .context("授权确认超时")?
            .context("连接已关闭")??;
        match msg {
            Message::Text(text) => {
                let val: Value = serde_json::from_str(&text)?;
                match val.get("kind").and_then(Value::as_str) {
                    Some("ping") => {
                        if let Some(ts) = val["ts"].as_u64() {
                            let pong = json!({"kind": "pong", "ts": ts}).to_string();
                            time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(pong.into())))
                                .await??;
                        }
                    }
                    Some("pong") => {}
                    Some("frame") => {
                        let data = val["data"].as_str().context("缺少密文数据")?;
                        return channel.open_json(data);
                    }
                    _ => bail!("收到非预期的控制帧"),
                }
            }
            Message::Ping(d) => {
                time::timeout(WRITE_TIMEOUT, socket.send(Message::Pong(d))).await??;
            }
            Message::Pong(_) => {}
            _ => bail!("授权期间连接断开"),
        }
    }
}

fn insert_verified_introduction(
    st: &State,
    intros: &Mutex<HashMap<String, PeerIntroduction>>,
    intro: PeerIntroduction,
) {
    let already_paired = st
        .read_snapshot(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM remote_peers WHERE pc_id=?)",
                [&intro.peer_pc],
                |r| r.get::<_, bool>(0),
            )?)
        })
        .unwrap_or(false);
    if already_paired {
        return;
    }
    intros
        .lock()
        .expect("introductions lock poisoned")
        .insert(intro.peer_pc.clone(), intro);
    st.notify("remote");
}

fn map_stored_peer(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredPeer> {
    let eps_raw: String = r.get(5)?;
    let direct_endpoints = serde_json::from_str::<Vec<String>>(&eps_raw)
        .unwrap_or_default()
        .into_iter()
        .filter(|ep| validate_direct_ws_url(ep).is_ok())
        .collect();
    Ok(StoredPeer {
        pc_id: r.get(0)?,
        name: r.get(1)?,
        host_public_key: r.get(2)?,
        relay_url: r.get(3)?,
        client_ticket: r.get(4)?,
        direct_endpoints,
        role: r.get(6)?,
        created_at: r.get(7)?,
        last_seen_at: r.get(8)?,
    })
}

fn peer_summary_json(p: &StoredPeer, status: Option<&WorkerStatus>) -> Value {
    let link_mode = status.map_or(PeerLinkMode::Offline, |st| st.link_mode);
    json!({
        "pcId": p.pc_id,
        "name": p.name,
        "hostPublicKey": p.host_public_key,
        "relayUrl": p.relay_url,
        "directEndpoints": p.direct_endpoints,
        "role": p.role,
        "online": link_mode != PeerLinkMode::Offline,
        "linkMode": link_mode.as_str(),
        "connectionId": status.and_then(|st| st.connection_id.as_deref()),
        "activeEndpoint": status.and_then(|st| st.active_endpoint.as_deref()),
        "rttMs": status.and_then(|st| st.rtt_ms),
        "createdAt": p.created_at,
        "lastSeenAt": p.last_seen_at,
    })
}

fn peer_introduction_json(intro: &PeerIntroduction) -> Value {
    json!({
        "introducerPc": intro.introducer_pc,
        "peerPc": intro.peer_pc,
        "peerName": intro.peer_name,
        "peerPk": intro.peer_pk,
        "relayUrl": intro.relay_url,
        "clientTicket": intro.client_ticket,
        "directEndpoints": intro.direct_endpoints,
        "issuedAt": intro.issued_at,
        "signature": intro.signature,
    })
}

fn owner_peer_overview_json(
    p: &StoredPeer,
    link_mode: PeerLinkMode,
    rtt_ms: Option<u64>,
    repo_overrides: Vec<Value>,
) -> Value {
    json!({
        "pcId": p.pc_id,
        "name": p.name,
        "hostPublicKey": p.host_public_key,
        "role": p.role,
        "online": link_mode != PeerLinkMode::Offline,
        "linkMode": link_mode.as_str(),
        "rttMs": rtt_ms,
        "directEndpoints": p.direct_endpoints,
        "relayUrl": p.relay_url,
        "lastSeenAt": p.last_seen_at,
        "repoOverrides": repo_overrides,
        "repoMatched": false,
    })
}

fn load_all_peers_in(db: &rusqlite::Connection) -> Result<Vec<StoredPeer>> {
    let mut stmt = db.prepare_cached(
        "SELECT pc_id, name, host_public_key, relay_url, client_ticket, direct_endpoints,
                role, created_at, last_seen_at
         FROM remote_peers ORDER BY created_at, pc_id",
    )?;
    let rows = stmt
        .query_map([], map_stored_peer)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn load_all_peers(st: &State) -> Result<Vec<StoredPeer>> {
    st.read_snapshot(load_all_peers_in)
}

fn load_single_peer(st: &State, pc_id: &str) -> Result<Option<StoredPeer>> {
    st.read_snapshot(|db| {
        let mut stmt = db.prepare_cached(
            "SELECT pc_id, name, host_public_key, relay_url, client_ticket, direct_endpoints,
                    role, created_at, last_seen_at
             FROM remote_peers WHERE pc_id=?",
        )?;
        Ok(stmt.query_row([pc_id], map_stored_peer).optional()?)
    })
}

type PeerOverridesMap = HashMap<String, Vec<Value>>;

fn load_peers_and_overrides(st: &State) -> Result<(Vec<StoredPeer>, PeerOverridesMap)> {
    st.read_snapshot(|db| {
        let peers = load_all_peers_in(db)?;
        let mut stmt = db.prepare_cached(
            "SELECT peer_pc_id, local_root, remote_root
             FROM peer_repo_overrides ORDER BY peer_pc_id, local_root",
        )?;
        let mut map: HashMap<String, Vec<Value>> = HashMap::new();
        for item in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (peer_id, local_root, remote_root) = item?;
            map.entry(peer_id).or_default().push(json!({
                "localRoot": local_root,
                "remoteRoot": remote_root,
            }));
        }
        Ok((peers, map))
    })
}

pub(crate) fn fallback_owner_peers_from_db(st: &State) -> Vec<Value> {
    let Ok((stored, mut overrides)) = load_peers_and_overrides(st) else {
        return Vec::new();
    };
    stored
        .into_iter()
        .filter(|p| p.role == "owner")
        .map(|p| {
            let peer_overrides = overrides.remove(&p.pc_id).unwrap_or_default();
            owner_peer_overview_json(&p, PeerLinkMode::Offline, None, peer_overrides)
        })
        .collect()
}
