use super::{
    RpcIdempotencyCache, RpcLimits,
    chunks::{FRAME, PriorityClass, Receiver, classify_json_priority, random_hex},
    config::{Config, IngressTickets},
    crypto::{
        BinaryPayload, ClientChannel, ClientHandshake, DirectEndpointCandidate, MutualGrantPayload,
        PairLink, PairToken, PathSwitchFrame, PeerCaps, PeerIntroduction, TransportCaps,
        build_direct_client_ws_url, decode, is_cgnat_direct_url, merge_cap_names, valid_id,
        validate_direct_ws_url, validate_redeem_bundle, validate_relay_url,
        verify_peer_introduction,
    },
    lan_discovery::LanDiscovery,
    room::{RepoNotice, ReverseCall, ReverseReply},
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
    tungstenite::{
        Error as WsError, Message, client::IntoClientRequest, http::StatusCode,
        protocol::WebSocketConfig,
    },
};
use avaloon_protocol::{RELAY_BINARY_HEADER, base64_encode, build_client_ws_url};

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

    pub(crate) const fn rank(self) -> u8 {
        match self {
            Self::Offline => 0,
            Self::Relay => 1,
            Self::Direct => 2,
        }
    }
}

#[derive(Clone)]
pub(crate) struct InboundBidirEntry {
    pub(crate) conn: String,
    pub(crate) transcript: [u8; 32],
    pub(crate) link_mode: PeerLinkMode,
    pub(crate) active_jobs: usize,
    pub(crate) tx: mpsc::Sender<ReverseCall>,
}

#[derive(Debug, Clone)]
pub(crate) struct LocalPeerIdentity {
    pub pc_id: String,
    pub name: String,
    pub secret_key_hex: String,
    pub relay_url: String,
    pub client_ticket: String,
    pub direct_endpoints: Vec<String>,
    pub allow_cgnat_direct: bool,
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
            allow_cgnat_direct: cfg.allow_cgnat_direct,
        }
    }

    pub(super) fn peer_info_json_with_ticket(&self, client_ticket: &str) -> Value {
        let tk = if !client_ticket.is_empty() {
            client_ticket
        } else {
            self.client_ticket.as_str()
        };
        json!({
            "relay_url": self.relay_url,
            "client_ticket": tk,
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
    revoked: bool,
    active_jobs: usize,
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
    Notice {
        notice_id: String,
        pc: String,
        notice: RepoNotice,
    },
    RefreshConfig,
    Shutdown,
}

struct WorkerEntry {
    tx: mpsc::Sender<WorkerCall>,
    inbound_notify: Arc<Notify>,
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
    tickets: IngressTickets,
    limits: RpcLimits,
    idempotency: RpcIdempotencyCache,
    shutdown: AtomicBool,
    inbound_bidir: Arc<Mutex<HashMap<String, InboundBidirEntry>>>,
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
    pub(super) fn new(
        st: Arc<State>,
        rt: Handle,
        local: LocalPeerIdentity,
        lan: Arc<LanDiscovery>,
        tickets: IngressTickets,
        limits: RpcLimits,
        idempotency: RpcIdempotencyCache,
    ) -> Arc<Self> {
        let restored_intros = load_persisted_introductions(&st, &local.pc_id);
        let pool = Arc::new(Self {
            st,
            rt,
            local: Arc::new(Mutex::new(local)),
            lan,
            tickets,
            limits,
            idempotency,
            shutdown: AtomicBool::new(false),
            inbound_bidir: Arc::new(Mutex::new(HashMap::new())),
            workers: Mutex::new(HashMap::new()),
            outbound_pending: Mutex::new(None),
            introductions: Arc::new(Mutex::new(restored_intros)),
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
        if let Ok(mut guard) = self.inbound_bidir.lock() {
            guard.clear();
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
        self.refresh_all_workers();
    }

    pub(crate) fn register_inbound_bidir(
        &self,
        peer_id: String,
        conn: String,
        transcript: [u8; 32],
        link_mode: PeerLinkMode,
        active_jobs: usize,
        tx: mpsc::Sender<ReverseCall>,
    ) {
        if self.is_shutdown() {
            return;
        }
        {
            let mut guard = self
                .inbound_bidir
                .lock()
                .expect("inbound bidir lock poisoned");
            guard.insert(
                peer_id.clone(),
                InboundBidirEntry {
                    conn,
                    transcript,
                    link_mode,
                    active_jobs,
                    tx,
                },
            );
        }
        let notify = self
            .workers
            .lock()
            .expect("peer workers lock poisoned")
            .get(&peer_id)
            .map(|w| w.inbound_notify.clone());
        if let Some(notify) = notify {
            notify.notify_one();
        }
        self.st.notify("remote");
        self.st.notify(&format!("peer:{peer_id}:*"));
        let st_rec = Arc::clone(&self.st);
        let pid_rec = peer_id;
        self.rt.spawn(async move {
            crate::handoff::reconcile_peer_transfers_async(&st_rec, &pid_rec).await;
        });
    }

    pub(crate) fn unregister_inbound_bidir(&self, peer_id: &str, conn: &str) {
        let removed = {
            let mut guard = self
                .inbound_bidir
                .lock()
                .expect("inbound bidir lock poisoned");
            if guard.get(peer_id).is_some_and(|e| e.conn == conn) {
                guard.remove(peer_id);
                true
            } else {
                false
            }
        };
        if !removed {
            return;
        }
        let (notify, outbound_online) = {
            let guard = self.workers.lock().expect("peer workers lock poisoned");
            if let Some(w) = guard.get(peer_id) {
                let online = w
                    .status
                    .lock()
                    .expect("worker status lock poisoned")
                    .link_mode
                    != PeerLinkMode::Offline;
                (Some(w.inbound_notify.clone()), online)
            } else {
                (None, false)
            }
        };
        if let Some(notify) = notify {
            notify.notify_one();
        }
        self.st.notify("remote");
        if !outbound_online {
            self.st.notify("*");
        }
    }

    pub(crate) fn update_inbound_active_jobs(
        &self,
        peer_id: &str,
        conn: &str,
        active_jobs: usize,
    ) {
        let changed = {
            let mut guard = self
                .inbound_bidir
                .lock()
                .expect("inbound bidir lock poisoned");
            if let Some(entry) = guard.get_mut(peer_id)
                && entry.conn == conn
                && entry.active_jobs != active_jobs
            {
                entry.active_jobs = active_jobs;
                true
            } else {
                false
            }
        };
        if changed {
            self.st.notify("remote");
        }
    }

    pub(super) fn has_online_outbound_peers(&self) -> bool {
        if self.is_shutdown() {
            return false;
        }
        self.workers
            .lock()
            .expect("peer workers lock poisoned")
            .values()
            .any(|w| {
                w.status
                    .lock()
                    .expect("worker status lock poisoned")
                    .link_mode
                    != PeerLinkMode::Offline
            })
    }

    pub(super) fn broadcast_notice(&self, notice_id: &str, pc: &str, notice: &RepoNotice) {
        if self.is_shutdown() {
            return;
        }
        let senders: Vec<mpsc::Sender<WorkerCall>> = self
            .workers
            .lock()
            .expect("peer workers lock poisoned")
            .values()
            .filter_map(|w| {
                let online = w
                    .status
                    .lock()
                    .expect("worker status lock poisoned")
                    .link_mode
                    != PeerLinkMode::Offline;
                online.then(|| w.tx.clone())
            })
            .collect();
        for tx in senders {
            let _ = tx.try_send(WorkerCall::Notice {
                notice_id: notice_id.to_owned(),
                pc: pc.to_owned(),
                notice: notice.clone(),
            });
        }
    }

    pub(crate) fn refresh_all_workers(&self) {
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

    pub(crate) fn refresh_peer(&self, peer_id: &str) {
        if self.is_shutdown() {
            return;
        }
        let tx = self
            .workers
            .lock()
            .expect("peer workers lock poisoned")
            .get(peer_id)
            .map(|w| w.tx.clone());
        if let Some(tx) = tx {
            let _ = tx.try_send(WorkerCall::RefreshConfig);
        }
    }

    pub(crate) fn sync_introductions_from_db(&self) {
        let local_pc = self
            .local
            .lock()
            .expect("local identity lock poisoned")
            .pc_id
            .clone();
        let persisted = load_persisted_introductions(&self.st, &local_pc);
        *self
            .introductions
            .lock()
            .expect("introductions lock poisoned") = persisted;
    }

    pub(crate) fn sync_workers(self: &Arc<Self>) {
        if self.is_shutdown() {
            return;
        }
        self.sync_introductions_from_db();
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
        self.rt.spawn_blocking(move || {
            pool.sync_workers();
            pool.refresh_all_workers();
        });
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
            let inbound_notify = Arc::new(Notify::new());
            let status = Arc::new(Mutex::new(WorkerStatus {
                link_mode: PeerLinkMode::Offline,
                connection_id: None,
                active_endpoint: None,
                rtt_ms: None,
                attempted: false,
                revoked: false,
                active_jobs: 0,
            }));
            let st = self.st.clone();
            let local = self.local.clone();
            let lan = self.lan.clone();
            let intros = self.introductions.clone();
            let inbound_bidir = self.inbound_bidir.clone();
            let inbound_notify_clone = inbound_notify.clone();
            let limits = self.limits.clone();
            let idempotency = self.idempotency.clone();
            let status_clone = status.clone();
            let peer_pc = peer.pc_id.clone();
            let task = self.rt.spawn(async move {
                run_peer_worker(
                    st,
                    local,
                    lan,
                    intros,
                    inbound_bidir,
                    inbound_notify_clone,
                    limits,
                    idempotency,
                    peer_pc,
                    status_clone,
                    rx,
                )
                .await;
            });
            guard.insert(
                peer.pc_id.clone(),
                WorkerEntry {
                    tx,
                    inbound_notify,
                    status,
                    task,
                },
            );
        }
    }

    pub(crate) fn store_verified_introduction(&self, intro: PeerIntroduction) {
        let local_pc = self
            .local
            .lock()
            .expect("local identity lock poisoned")
            .pc_id
            .clone();
        let _ = insert_verified_introduction(&self.st, &self.introductions, &local_pc, intro);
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
        let names = load_known_peer_names(&self.st);
        self.pending_introductions()
            .iter()
            .map(|intro| {
                let introducer_name = names.get(&intro.introducer_pc).map(String::as_str);
                peer_introduction_json(intro, introducer_name)
            })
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
            Some(p) => {
                let normalized_name = if !p.peer_name.trim().is_empty() {
                    p.peer_name.trim()
                } else if !p.peer_id.trim().is_empty() {
                    p.peer_id.trim()
                } else {
                    "其他 PC"
                };
                json!({
                    "sessionId": p.session_id,
                    "peerId": p.peer_id,
                    "peerName": normalized_name,
                    "code": p.code,
                    "hostPublicKey": p.host_public_key,
                    "expiresInMs": p.expires_at.saturating_duration_since(now_inst).as_millis() as u64,
                })
            }
            None => Value::Null,
        }
    }

    pub(crate) fn sync_and_list_peers(self: &Arc<Self>) -> Result<Value> {
        self.lan.probe_now();
        let (stored, overrides) = load_peers_and_overrides(&self.st)?;
        self.sync_workers_with(&stored);
        Ok(self.list_peers_from(&stored, overrides))
    }

    fn list_peers_from(&self, stored: &[StoredPeer], overrides: PeerOverridesMap) -> Value {
        let peers = self.peer_summaries_from(stored, overrides);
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
        let (stored, overrides) = load_peers_and_overrides(&self.st)?;
        Ok(self.peer_summaries_from(&stored, overrides))
    }

    fn snapshot_inbound_links(&self) -> HashMap<String, InboundLinkSnapshot> {
        self.inbound_bidir
            .lock()
            .expect("inbound bidir lock poisoned")
            .iter()
            .map(|(pc_id, entry)| {
                (
                    pc_id.clone(),
                    InboundLinkSnapshot {
                        conn: entry.conn.clone(),
                        link_mode: entry.link_mode,
                        active_jobs: entry.active_jobs,
                    },
                )
            })
            .collect()
    }

    fn peer_summaries_from(
        &self,
        stored: &[StoredPeer],
        mut overrides: PeerOverridesMap,
    ) -> Vec<Value> {
        let local_pc_id = self
            .local
            .lock()
            .expect("local identity lock poisoned")
            .pc_id
            .clone();
        let inbound_map = self.snapshot_inbound_links();
        let workers = self.workers.lock().expect("peer workers lock poisoned");
        stored
            .iter()
            .map(|p| {
                let status = workers
                    .get(&p.pc_id)
                    .map(|entry| entry.status.lock().expect("worker status lock poisoned"));
                let inbound = inbound_map.get(&p.pc_id);
                let peer_overrides = overrides.remove(&p.pc_id).unwrap_or_default();
                peer_summary_json(
                    &local_pc_id,
                    p,
                    status.as_deref(),
                    inbound,
                    peer_overrides,
                )
            })
            .collect()
    }

    pub(crate) fn sync_and_owner_overview(self: &Arc<Self>) -> Vec<Value> {
        let Ok((stored, mut overrides)) = load_peers_and_overrides(&self.st) else {
            return Vec::new();
        };
        self.sync_workers_with(&stored);
        let local_pc_id = self
            .local
            .lock()
            .expect("local identity lock poisoned")
            .pc_id
            .clone();
        let inbound_map = self.snapshot_inbound_links();
        let workers = self.workers.lock().expect("peer workers lock poisoned");
        stored
            .into_iter()
            .filter(|p| p.role == "owner")
            .map(|p| {
                let status = workers
                    .get(&p.pc_id)
                    .map(|entry| entry.status.lock().expect("worker status lock poisoned"));
                let inbound = inbound_map.get(&p.pc_id);
                let peer_overrides = overrides.remove(&p.pc_id).unwrap_or_default();
                owner_peer_overview_json(
                    &local_pc_id,
                    &p,
                    status.as_deref(),
                    inbound,
                    peer_overrides,
                )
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
        let (stored, overrides) = load_peers_and_overrides(&self.st)?;
        self.sync_workers_with(&stored);
        self.refresh_peer(peer_id);
        Ok(self.list_peers_from(&stored, overrides))
    }
}

enum DialWsError {
    Unauthorized,
    Other(anyhow::Error),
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

async fn dial_ws_with_status(
    ws_url: &str,
    ticket: &str,
    timeout_dur: Duration,
) -> std::result::Result<(WsSocket, bool), DialWsError> {
    let mut req = ws_url
        .into_client_request()
        .map_err(|e| DialWsError::Other(e.into()))?;
    req.headers_mut().insert(
        "Authorization",
        format!("Bearer {ticket}")
            .parse()
            .map_err(|e: tokio_tungstenite::tungstenite::http::header::InvalidHeaderValue| {
                DialWsError::Other(e.into())
            })?,
    );
    let limits = WebSocketConfig::default()
        .max_frame_size(Some(FRAME))
        .max_message_size(Some(FRAME));
    let (socket, response) = match time::timeout(
        timeout_dur,
        connect_async_with_config(req, Some(limits), true),
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(WsError::Http(resp))) if resp.status() == StatusCode::UNAUTHORIZED => {
            return Err(DialWsError::Unauthorized);
        }
        Ok(Err(e)) => return Err(DialWsError::Other(e.into())),
        Err(e) => return Err(DialWsError::Other(e.into())),
    };
    let binary = response
        .headers()
        .get(RELAY_BINARY_HEADER)
        .is_some_and(|v| v == "1");
    Ok((socket, binary))
}

pub(super) async fn dial_ws(
    ws_url: &str,
    ticket: &str,
    timeout_dur: Duration,
) -> Result<(WsSocket, bool)> {
    match dial_ws_with_status(ws_url, ticket, timeout_dur).await {
        Ok(ok) => Ok(ok),
        Err(DialWsError::Unauthorized) => bail!("远端节点拒绝了连接票据 (401)"),
        Err(DialWsError::Other(err)) => Err(err),
    }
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
    local_pc: &str,
    intro: PeerIntroduction,
) -> Result<()> {
    if intro.peer_pc == local_pc {
        return Ok(());
    }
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
        let _ = st.write_silent(|db| {
            db.execute(
                "DELETE FROM pending_peer_intros WHERE peer_pc=?",
                [&intro.peer_pc],
            )?;
            Ok(())
        });
        intros
            .lock()
            .expect("introductions lock poisoned")
            .remove(&intro.peer_pc);
        return Ok(());
    }
    let payload = serde_json::to_string(&intro)?;
    let issued_at = i64::try_from(intro.issued_at).unwrap_or(0);
    st.write_silent(|db| {
        db.execute(
            "INSERT INTO pending_peer_intros(peer_pc, introducer_pc, payload, issued_at)
             VALUES(?,?,?,?)
             ON CONFLICT(peer_pc) DO UPDATE SET
                introducer_pc=excluded.introducer_pc,
                payload=excluded.payload,
                issued_at=excluded.issued_at",
            params![intro.peer_pc, intro.introducer_pc, payload, issued_at],
        )?;
        Ok(())
    })?;
    intros
        .lock()
        .expect("introductions lock poisoned")
        .insert(intro.peer_pc.clone(), intro);
    st.notify("remote");
    Ok(())
}

fn load_persisted_introductions(st: &State, local_pc: &str) -> HashMap<String, PeerIntroduction> {
    let mut out = HashMap::new();
    let mut stale_peers = Vec::new();
    let loaded = st.read_snapshot(|db| {
        let mut stmt = db.prepare_cached(
            "SELECT peer_pc, introducer_pc, payload FROM pending_peer_intros ORDER BY issued_at, peer_pc",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut valid = Vec::new();
        let mut stale = Vec::new();
        for (peer_pc, introducer_pc, payload) in rows {
            if peer_pc == local_pc {
                stale.push(peer_pc);
                continue;
            }
            let already_paired: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM remote_peers WHERE pc_id=?)",
                    [&peer_pc],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if already_paired {
                stale.push(peer_pc);
                continue;
            }
            let Ok(intro) = serde_json::from_str::<PeerIntroduction>(&payload) else {
                stale.push(peer_pc);
                continue;
            };
            if intro.peer_pc != peer_pc || intro.introducer_pc != introducer_pc {
                stale.push(peer_pc);
                continue;
            }
            let introducer_pk: Option<String> = db
                .query_row(
                    "SELECT host_public_key FROM remote_peers WHERE pc_id=? AND role='owner'",
                    [&introducer_pc],
                    |r| r.get(0),
                )
                .optional()?
                .or_else(|| {
                    db.query_row(
                        "SELECT public_key FROM remote_devices WHERE id=? AND kind='owner_pc'",
                        [&introducer_pc],
                        |r| r.get(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                });
            let Some(pk) = introducer_pk else {
                stale.push(peer_pc);
                continue;
            };
            if verify_peer_introduction(&pk, &intro).is_err() {
                stale.push(peer_pc);
                continue;
            }
            valid.push(intro);
        }
        Ok((valid, stale))
    });
    if let Ok((valid, stale)) = loaded {
        for intro in valid {
            out.insert(intro.peer_pc.clone(), intro);
        }
        stale_peers = stale;
    }
    if !stale_peers.is_empty() {
        let _ = st.write_silent(|db| {
            for peer_pc in &stale_peers {
                db.execute("DELETE FROM pending_peer_intros WHERE peer_pc=?", [peer_pc])?;
            }
            Ok(())
        });
    }
    out
}

fn load_known_peer_names(st: &State) -> HashMap<String, String> {
    st.read_snapshot(|db| {
        let mut names = HashMap::new();
        let mut stmt = db.prepare_cached("SELECT id, name FROM remote_devices")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            if let Ok((id, name)) = row {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    names.insert(id, trimmed.to_owned());
                }
            }
        }
        let mut stmt = db.prepare_cached("SELECT pc_id, name FROM remote_peers")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            if let Ok((id, name)) = row {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    names.insert(id, trimmed.to_owned());
                }
            }
        }
        Ok(names)
    })
    .unwrap_or_default()
}

fn load_local_device_ticket(st: &State, peer_pc_id: &str) -> Option<String> {
    st.read_snapshot(|db| {
        Ok(db
            .query_row(
                "SELECT client_ticket FROM remote_devices WHERE id=?",
                [peer_pc_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    })
    .ok()
    .flatten()
    .filter(|tk| decode::<32>(tk).is_ok())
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

struct InboundLinkSnapshot {
    conn: String,
    link_mode: PeerLinkMode,
    active_jobs: usize,
}

struct EffectivePeerView<'a> {
    link_mode: PeerLinkMode,
    link_direction: Option<&'static str>,
    connection_id: Option<&'a str>,
    active_endpoint: Option<&'a str>,
    rtt_ms: Option<u64>,
    revoked: bool,
    active_jobs: usize,
}

fn resolve_effective_view<'a>(
    local_pc_id: &str,
    peer_pc_id: &str,
    outbound: Option<&'a WorkerStatus>,
    inbound: Option<&'a InboundLinkSnapshot>,
) -> EffectivePeerView<'a> {
    let out_mode = outbound.map_or(PeerLinkMode::Offline, |st| st.link_mode);
    let in_mode = inbound.map_or(PeerLinkMode::Offline, |st| st.link_mode);
    let prefer_inbound = in_mode != PeerLinkMode::Offline
        && (in_mode.rank() > out_mode.rank()
            || (in_mode.rank() == out_mode.rank() && local_pc_id > peer_pc_id));
    if prefer_inbound {
        let entry = inbound.expect("inbound present when prefer_inbound");
        EffectivePeerView {
            link_mode: entry.link_mode,
            link_direction: Some("inbound"),
            connection_id: Some(entry.conn.as_str()),
            active_endpoint: None,
            rtt_ms: None,
            revoked: false,
            active_jobs: entry.active_jobs,
        }
    } else if out_mode != PeerLinkMode::Offline {
        let st = outbound.expect("outbound present when out_mode online");
        EffectivePeerView {
            link_mode: st.link_mode,
            link_direction: Some("outbound"),
            connection_id: st.connection_id.as_deref(),
            active_endpoint: st.active_endpoint.as_deref(),
            rtt_ms: st.rtt_ms,
            revoked: false,
            active_jobs: st.active_jobs,
        }
    } else {
        EffectivePeerView {
            link_mode: PeerLinkMode::Offline,
            link_direction: None,
            connection_id: None,
            active_endpoint: None,
            rtt_ms: None,
            revoked: outbound.is_some_and(|st| st.revoked),
            active_jobs: 0,
        }
    }
}

fn peer_summary_json(
    local_pc_id: &str,
    p: &StoredPeer,
    status: Option<&WorkerStatus>,
    inbound: Option<&InboundLinkSnapshot>,
    repo_overrides: Vec<Value>,
) -> Value {
    let view = resolve_effective_view(local_pc_id, &p.pc_id, status, inbound);
    let online = view.link_mode != PeerLinkMode::Offline;
    let display_name = if p.name.trim().is_empty() {
        p.pc_id.as_str()
    } else {
        p.name.trim()
    };
    let mut item = json!({
        "pcId": p.pc_id,
        "name": display_name,
        "hostPublicKey": p.host_public_key,
        "relayUrl": p.relay_url,
        "directEndpoints": p.direct_endpoints,
        "role": p.role,
        "online": online,
        "revoked": view.revoked,
        "linkMode": view.link_mode.as_str(),
        "activeJobs": view.active_jobs,
        "repoOverrides": repo_overrides,
        "connectionId": view.connection_id,
        "activeEndpoint": view.active_endpoint,
        "rttMs": view.rtt_ms,
        "createdAt": p.created_at,
        "lastSeenAt": p.last_seen_at,
    });
    if let Some(dir) = view.link_direction {
        item["linkDirection"] = json!(dir);
    }
    item
}

fn peer_introduction_json(intro: &PeerIntroduction, introducer_name: Option<&str>) -> Value {
    let peer_pc = intro.peer_pc.trim();
    let peer_name = intro.peer_name.trim();
    let normalized_name = if peer_name.is_empty() {
        peer_pc
    } else {
        peer_name
    };
    let relay_url = intro.relay_url.trim();
    let mut item = json!({
        "introducerPc": intro.introducer_pc.trim(),
        "peerPc": peer_pc,
        "peerName": normalized_name,
        "peerPk": intro.peer_pk.trim(),
        "relayUrl": if relay_url.is_empty() { Value::Null } else { json!(relay_url) },
        "clientTicket": intro.client_ticket,
        "directEndpoints": intro.direct_endpoints,
        "issuedAt": intro.issued_at,
        "signature": intro.signature,
    });
    if let Some(name) = introducer_name.map(str::trim).filter(|s| !s.is_empty()) {
        item["introducerName"] = json!(name);
    }
    item
}

fn owner_peer_overview_json(
    local_pc_id: &str,
    p: &StoredPeer,
    status: Option<&WorkerStatus>,
    inbound: Option<&InboundLinkSnapshot>,
    repo_overrides: Vec<Value>,
) -> Value {
    let view = resolve_effective_view(local_pc_id, &p.pc_id, status, inbound);
    let online = view.link_mode != PeerLinkMode::Offline;
    let display_name = if p.name.trim().is_empty() {
        p.pc_id.as_str()
    } else {
        p.name.trim()
    };
    let mut item = json!({
        "pcId": p.pc_id,
        "name": display_name,
        "hostPublicKey": p.host_public_key,
        "role": p.role,
        "online": online,
        "revoked": view.revoked,
        "linkMode": view.link_mode.as_str(),
        "rttMs": view.rtt_ms,
        "directEndpoints": p.direct_endpoints,
        "relayUrl": p.relay_url,
        "lastSeenAt": p.last_seen_at,
        "repoOverrides": repo_overrides,
        "repoMatched": false,
        "activeJobs": view.active_jobs,
    });
    if let Some(dir) = view.link_direction {
        item["linkDirection"] = json!(dir);
    }
    item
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
            owner_peer_overview_json("", &p, None, None, peer_overrides)
        })
        .collect()
}
