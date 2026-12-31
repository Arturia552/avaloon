use super::{
    chunks::{
        self, AssembledDecodePolicy, BinaryInboundStage1, EncodedOutbound, HostTextFormat,
        PriorityClass, Receiver, SinglePlaintext, TextDecodeScope, TextInboundStage1,
        TrackedOutboundStream, classify_json_priority,
    },
    config::{Config, IngressTickets},
    crypto::{
        BinaryPayload, Channel, MutualGrantPayload, Opening, PairToken, PeerCaps, PeerIntroduction,
        StaticSecret, TransportCaps, decode, intersect_caps, merge_cap_names, random,
        sign_peer_introduction, valid_id, validate_direct_ws_url, verify_peer_introduction,
    },
    tunnel_ingress::{TunnelPairBundle, TunnelPairRegistry},
};
use crate::{
    remote_storage::{self, Device, DeviceKind},
    repo::stream::StreamEvent,
    state::{State, field, now},
    terminal::TerminalEvent,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

const TTL: Duration = Duration::from_secs(avaloon_protocol::PAIR_TTL_SECONDS);
/// Maximum concurrent inbound peers per host room (Relay + Direct WS).
pub(super) const MAX_ROOM_PEERS: usize = 32;
/// Maximum distinct topics retained per background peer before collapsing to `"*"`.
pub(super) const MAX_DEFERRED_TOPICS: usize = 16;
/// Soft backpressure watermark on per-peer queued inbound frames before pausing socket reads.
pub(super) const PENDING_INBOUND_PAUSE_FRAMES: usize = 96;
/// Soft backpressure watermark on per-peer queued inbound bytes before pausing socket reads.
pub(super) const PENDING_INBOUND_PAUSE_BYTES: usize = 16 * 1024 * 1024;
/// Hard per-peer limit on queued inbound frames before disconnecting the peer.
pub(super) const PENDING_INBOUND_MAX_FRAMES: usize = 256;
/// Hard per-peer limit on queued inbound bytes before disconnecting the peer.
pub(super) const PENDING_INBOUND_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Maximum direct endpoints stored per peer record.
const MAX_PEER_DIRECT_ENDPOINTS: usize = 8;

pub(super) struct PreparedPair {
    pub(super) token: String,
    pub(super) ticket: String,
    pub(super) url: String,
    pub(super) qr: String,
}

pub(super) fn encode_pair_qr(url: &str) -> Result<String> {
    Invite::qr(url)
}

struct Invite {
    token: String,
    ticket: String,
    url: String,
    qr: String,
    code: String,
    registered: bool,
    expires: Instant,
}

fn short_code() -> Result<String> {
    const SYMBOLS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ23456789";
    const LIMIT: usize = 256 / SYMBOLS.len() * SYMBOLS.len();
    let mut code = String::with_capacity(6);
    loop {
        for byte in random::<6>()? {
            let n = usize::from(byte);
            if n < LIMIT {
                code.push(char::from(SYMBOLS[n % SYMBOLS.len()]));
                if code.len() == 6 {
                    return Ok(code);
                }
            }
        }
    }
}

impl Invite {
    fn qr(url: &str) -> Result<String> {
        let image = qrcode::QrCode::with_error_correction_level(url, qrcode::EcLevel::L)?
            .render::<image::Luma<u8>>()
            .module_dimensions(6, 6)
            .build();
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png)?;
        Ok(format!(
            "data:image/png;base64,{}",
            avaloon_protocol::base64_encode(&png.into_inner())
        ))
    }

    fn pair_token(&self, cfg: &Config, direct_endpoints: &[String]) -> String {
        if self.registered && !cfg.tunnel_domain.is_empty() {
            return format!("avaloon1:{}#{}", cfg.tunnel_domain, self.code);
        }
        if let Some(ep) = direct_endpoints.first()
            && let Ok(lan_tok) = (PairToken::DirectLan {
                endpoint: ep.clone(),
                pc: cfg.pc.clone(),
                tk: self.ticket.clone(),
                invite: self.token.clone(),
            })
            .format()
        {
            return lan_tok;
        }
        self.url.clone()
    }
}

#[derive(Debug, Clone)]
struct ClientPeerInfo {
    relay_url: String,
    client_ticket: String,
    direct_endpoints: Vec<String>,
}

impl ClientPeerInfo {
    fn from_proof(data: &Value) -> Option<Self> {
        let info = data.get("peer_info")?.as_object()?;
        let relay_url = info
            .get("relay_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if !relay_url.is_empty()
            && avaloon_protocol::validate_relay_url(&relay_url).is_err()
            && validate_direct_ws_url(&relay_url).is_err()
        {
            return None;
        }
        let client_ticket = info
            .get("client_ticket")
            .and_then(Value::as_str)
            .filter(|tk| decode::<32>(tk).is_ok())?
            .to_owned();
        let mut direct_endpoints = Vec::new();
        if let Some(arr) = info.get("direct_endpoints").and_then(Value::as_array) {
            for ep in arr.iter().filter_map(Value::as_str) {
                if validate_direct_ws_url(ep).is_ok()
                    && !direct_endpoints.iter().any(|existing| existing == ep)
                {
                    direct_endpoints.push(ep.to_owned());
                    if direct_endpoints.len() >= MAX_PEER_DIRECT_ENDPOINTS {
                        break;
                    }
                }
            }
        }
        Some(Self {
            relay_url,
            client_ticket,
            direct_endpoints,
        })
    }
}

struct PeerIdentity {
    device_id: String,
    public_key: String,
    transcript: [u8; 32],
}

struct PeerCryptoBox {
    channel: Channel,
    receiver: Receiver,
}

enum PeerCryptoState {
    Idle(Box<PeerCryptoBox>),
    Busy,
}

enum OutboundEntry {
    Ready(SinglePlaintext),
    PendingEncode(u64),
}

enum BulkOutbound {
    Single(SinglePlaintext),
    Stream(TrackedOutboundStream),
}

#[derive(Default)]
struct PeerOutboundQueue {
    p0: VecDeque<SinglePlaintext>,
    p1: VecDeque<OutboundEntry>,
    p2: VecDeque<BulkOutbound>,
    next_slot: u64,
}

impl PeerOutboundQueue {
    fn is_empty(&self) -> bool {
        self.p0.is_empty() && self.p1.is_empty() && self.p2.is_empty()
    }

    fn reserve_p1_slot(&mut self) -> u64 {
        let slot = self.next_slot;
        self.next_slot = self.next_slot.wrapping_add(1);
        self.p1.push_back(OutboundEntry::PendingEncode(slot));
        slot
    }

    fn push_encoded(&mut self, priority: PriorityClass, encoded: EncodedOutbound) {
        match encoded {
            EncodedOutbound::Single(single) => match priority {
                PriorityClass::P0Control => self.p0.push_back(single),
                PriorityClass::P1Interactive => self.p1.push_back(OutboundEntry::Ready(single)),
                PriorityClass::P2Bulk => self.p2.push_back(BulkOutbound::Single(single)),
            },
            EncodedOutbound::Stream(stream) => {
                self.p2.push_back(BulkOutbound::Stream(stream));
            }
        }
    }

    fn fill_p1_slot(&mut self, slot_id: u64, encoded: EncodedOutbound) {
        let Some(pos) = self
            .p1
            .iter()
            .position(|entry| matches!(entry, OutboundEntry::PendingEncode(id) if *id == slot_id))
        else {
            return;
        };
        match encoded {
            EncodedOutbound::Single(single) => {
                self.p1[pos] = OutboundEntry::Ready(single);
            }
            EncodedOutbound::Stream(stream) => {
                self.p1.remove(pos);
                self.p2.push_back(BulkOutbound::Stream(stream));
            }
        }
    }

    fn pop_ready_p1(&mut self) -> Option<SinglePlaintext> {
        if matches!(self.p1.front(), Some(OutboundEntry::Ready(_))) {
            let Some(OutboundEntry::Ready(single)) = self.p1.pop_front() else {
                unreachable!();
            };
            Some(single)
        } else {
            None
        }
    }

    fn p1_blocked_on_encode(&self) -> bool {
        matches!(self.p1.front(), Some(OutboundEntry::PendingEncode(_)))
    }
}

enum QueuedInbound {
    TextData { data: String, at: Instant },
    Binary { bytes: Vec<u8>, at: Instant },
}

impl QueuedInbound {
    fn byte_len(&self) -> usize {
        match self {
            Self::TextData { data, .. } => data.len(),
            Self::Binary { bytes, .. } => bytes.len(),
        }
    }

    fn is_large(&self) -> bool {
        chunks::should_offload_bytes(self.byte_len())
    }

    fn at(&self) -> Instant {
        match self {
            Self::TextData { at, .. } | Self::Binary { at, .. } => *at,
        }
    }
}

pub(crate) enum ReverseReply {
    Json(Value),
    Binary(Vec<u8>),
}

pub(crate) enum ReverseCall {
    Json {
        conn: String,
        transcript: [u8; 32],
        id: String,
        route: String,
        body: Value,
        priority: PriorityClass,
        reply: oneshot::Sender<Result<ReverseReply>>,
    },
    BinaryUpload {
        conn: String,
        transcript: [u8; 32],
        id: String,
        route: String,
        meta: Value,
        bytes: Vec<u8>,
        reply: oneshot::Sender<Result<ReverseReply>>,
    },
}

pub(super) enum BidirLifecycleEvent {
    Activated {
        peer_id: String,
        conn: String,
        transcript: [u8; 32],
        active_jobs: usize,
    },
    Deactivated {
        peer_id: String,
        conn: String,
    },
    ActiveJobsUpdated {
        peer_id: String,
        conn: String,
        active_jobs: usize,
    },
}

struct ActivePeer {
    identity: PeerIdentity,
    crypto: PeerCryptoState,
    inbound_decoding: bool,
    pending_inbound: VecDeque<QueuedInbound>,
    pending_inbound_bytes: usize,
    outbound: PeerOutboundQueue,
    pending_reverse_calls: HashMap<String, oneshot::Sender<Result<ReverseReply>>>,
}

impl ActivePeer {
    fn new(channel: Channel) -> Self {
        let identity = PeerIdentity {
            device_id: channel.id().to_owned(),
            public_key: channel.pk().to_owned(),
            transcript: *channel.transcript(),
        };
        Self {
            identity,
            crypto: PeerCryptoState::Idle(Box::new(PeerCryptoBox {
                channel,
                receiver: Receiver::default(),
            })),
            inbound_decoding: false,
            pending_inbound: VecDeque::new(),
            pending_inbound_bytes: 0,
            outbound: PeerOutboundQueue::default(),
            pending_reverse_calls: HashMap::new(),
        }
    }

    fn fail_pending_reverse_calls(&mut self, reason: &str) {
        for (_, reply) in self.pending_reverse_calls.drain() {
            let _ = reply.send(Err(anyhow!("远端 PC 当前离线 ({reason})")));
        }
    }

    fn push_pending_inbound(&mut self, item: QueuedInbound) -> bool {
        let bytes = item.byte_len();
        if self.pending_inbound.len() >= PENDING_INBOUND_MAX_FRAMES
            || self.pending_inbound_bytes.saturating_add(bytes) > PENDING_INBOUND_MAX_BYTES
        {
            return false;
        }
        self.pending_inbound_bytes = self.pending_inbound_bytes.saturating_add(bytes);
        self.pending_inbound.push_back(item);
        true
    }

    fn pop_pending_inbound(&mut self) -> Option<QueuedInbound> {
        let item = self.pending_inbound.pop_front()?;
        self.pending_inbound_bytes = self.pending_inbound_bytes.saturating_sub(item.byte_len());
        Some(item)
    }

    fn is_inbound_backpressured(&self) -> bool {
        self.pending_inbound.len() >= PENDING_INBOUND_PAUSE_FRAMES
            || self.pending_inbound_bytes >= PENDING_INBOUND_PAUSE_BYTES
    }
}

#[derive(Clone, Copy)]
enum PostDecodePump {
    DeferToCaller,
    Pump { relay_backpressured: bool },
}

enum HostDecodedInbound {
    Json(Value),
    BinaryRpcRequest {
        id: String,
        meta: Value,
        payload: Vec<u8>,
    },
    BinaryRpcResponse {
        id: String,
        payload: Vec<u8>,
    },
}

enum HostInboundStage1 {
    None,
    Decoded(HostDecodedInbound),
    NeedsBinaryDecode(Vec<u8>),
    NeedsTextDecode(Vec<u8>),
}

pub(super) struct OffloadDone(OffloadDoneKind);

enum OffloadDoneKind {
    OutboundReplyEncoded {
        conn: String,
        transcript: [u8; 32],
        result: Result<EncodedOutbound>,
    },
    OutboundReverseCallEncoded {
        conn: String,
        transcript: [u8; 32],
        id: String,
        priority: PriorityClass,
        result: Result<EncodedOutbound>,
    },
    OutboundSlotEncoded {
        conn: String,
        transcript: [u8; 32],
        slot_id: u64,
        result: Result<EncodedOutbound>,
    },
    OutboundEncrypted {
        conn: String,
        transcript: [u8; 32],
        crypto: Option<Box<PeerCryptoBox>>,
        remainder: Option<TrackedOutboundStream>,
        result: Result<Option<Outbound>>,
    },
    InboundStage1 {
        conn: String,
        transcript: [u8; 32],
        crypto: Option<Box<PeerCryptoBox>>,
        at: Instant,
        result: Result<HostInboundStage1>,
    },
    InboundStage2 {
        conn: String,
        transcript: [u8; 32],
        at: Instant,
        result: Result<HostDecodedInbound>,
    },
}

struct OffloadChannel {
    tx: mpsc::UnboundedSender<OffloadDone>,
    rx: mpsc::UnboundedReceiver<OffloadDone>,
    in_flight: usize,
}

impl OffloadChannel {
    fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            tx,
            rx,
            in_flight: 0,
        }
    }

    fn spawn_blocking_done<F, E>(&mut self, work: F, on_join_err: E)
    where
        F: FnOnce() -> OffloadDoneKind + Send + 'static,
        E: FnOnce(anyhow::Error) -> OffloadDoneKind + Send + 'static,
    {
        let tx = self.tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            let done = match tokio::task::spawn_blocking(work).await {
                Ok(done) => done,
                Err(e) => on_join_err(anyhow::anyhow!("网关编解码阻塞任务异常退出: {e}")),
            };
            let _ = tx.send(OffloadDone(done));
        });
    }
}

enum Phase {
    Hello,
    Opening(Opening),
    Proof(Channel),
    Pending(Channel, String),
    Active(ActivePeer),
}

struct Peer {
    phase: Phase,
    pairing: bool,
    transport_binary: bool,
    peer_v2: bool,
    bidir_requested: bool,
    bidir: bool,
    active_jobs: usize,
    client_peer_info: Option<ClientPeerInfo>,
    deadline: Instant,
    foreground: Option<Instant>,
    background: bool,
    caps: TransportCaps,
    deferred_topics: BTreeSet<String>,
}

fn negotiated_cap_names(caps: TransportCaps, bidir: bool) -> Vec<&'static str> {
    let mut peer_caps = PeerCaps::none();
    peer_caps.bidir = bidir;
    merge_cap_names(caps, peer_caps)
}

impl Peer {
    fn is_pc(&self) -> bool {
        self.peer_v2 || self.client_peer_info.is_some()
    }

    fn uses_mobile_routes(&self, kind: DeviceKind) -> bool {
        kind == DeviceKind::Mobile
    }

    fn negotiated_cap_names(&self) -> Vec<&'static str> {
        negotiated_cap_names(self.caps, self.bidir)
    }

    fn text_decode_scope(&self) -> TextDecodeScope {
        if self.bidir {
            TextDecodeScope::HostBidir
        } else {
            TextDecodeScope::Host
        }
    }

    fn is_foreground(&self, at: Instant) -> bool {
        matches!(self.phase, Phase::Active(..))
            && self
                .foreground
                .is_some_and(|last| at.saturating_duration_since(last) < Duration::from_secs(15))
    }
}

pub(super) struct Rpc {
    pub conn: String,
    pub transcript: [u8; 32],
    pub device: String,
    pub key: String,
    pub id: Value,
    pub route: String,
    pub body: Value,
    pub binary_payload: Option<Vec<u8>>,
}

#[derive(Clone)]
pub(super) struct RepoNotice {
    pub root: String,
    pub req: String,
    pub title: String,
    pub body: String,
}

pub(super) enum Outbound {
    Text(Value),
    SerializedText { conn: String, wire: String },
    Binary(Vec<u8>),
}

#[cfg(test)]
impl Outbound {
    pub(super) fn into_text(self) -> Value {
        match self {
            Self::Text(v) => v,
            Self::SerializedText { wire, .. } => {
                serde_json::from_str(&wire).expect("valid serialized text outbound frame")
            }
            Self::Binary(_) => panic!("expected text outbound frame"),
        }
    }
}

fn push_json(
    out: &mut Vec<Outbound>,
    ch: &mut Channel,
    conn: &str,
    caps: TransportCaps,
    value: &Value,
) -> Result<()> {
    if caps.binary {
        let frames = chunks::binary_json_frames(ch, conn, value, caps)?;
        out.extend(frames.into_iter().map(Outbound::Binary));
    } else {
        let frames = chunks::text_frames(ch, conn, value, caps)?;
        out.extend(frames.into_iter().map(Outbound::Text));
    }
    Ok(())
}

fn push_active_json(
    out: &mut Vec<Outbound>,
    offload: Option<&mut OffloadChannel>,
    conn: &str,
    caps: TransportCaps,
    active: &mut ActivePeer,
    value: &Value,
    shared_large: Option<&Arc<Value>>,
    needs_pump: &mut bool,
) -> Result<()> {
    let Some(offload) = offload else {
        let PeerCryptoState::Idle(crypto) = &mut active.crypto else {
            bail!("加密通道忙");
        };
        return push_json(out, &mut crypto.channel, conn, caps, value);
    };

    let priority = classify_json_priority(value);
    if chunks::is_large_json(value) {
        let slot_id = active.outbound.reserve_p1_slot();
        let transcript = active.identity.transcript;
        let conn_owned = conn.to_owned();
        let conn_err = conn.to_owned();
        let payload = shared_large
            .map(Arc::clone)
            .unwrap_or_else(|| Arc::new(value.clone()));
        offload.spawn_blocking_done(
            move || OffloadDoneKind::OutboundSlotEncoded {
                conn: conn_owned,
                transcript,
                slot_id,
                result: chunks::encode_json_outbound(&payload, caps),
            },
            move |err| OffloadDoneKind::OutboundSlotEncoded {
                conn: conn_err,
                transcript,
                slot_id,
                result: Err(err),
            },
        );
        return Ok(());
    }

    let encoded = chunks::encode_json_outbound(value, caps)?;
    if let EncodedOutbound::Single(single) = &encoded
        && !single.is_large()
        && active.outbound.is_empty()
        && let PeerCryptoState::Idle(crypto) = &mut active.crypto
    {
        out.push(chunks::encrypt_host_single(
            &mut crypto.channel,
            conn,
            single,
            HostTextFormat::Value,
        )?);
        return Ok(());
    }

    active.outbound.push_encoded(priority, encoded);
    if matches!(active.crypto, PeerCryptoState::Idle(_)) {
        *needs_pump = true;
    }
    Ok(())
}

fn run_host_inbound_stage1(
    crypto: &mut PeerCryptoBox,
    conn: &str,
    caps: TransportCaps,
    bidir: bool,
    queued: QueuedInbound,
    policy: AssembledDecodePolicy,
) -> Result<HostInboundStage1> {
    let scope = if bidir {
        TextDecodeScope::HostBidir
    } else {
        TextDecodeScope::Host
    };
    match queued {
        QueuedInbound::TextData { data, at } => {
            let bytes = crypto.channel.decrypt(&data)?;
            match chunks::receive_text_stage1(
                &mut crypto.receiver,
                &bytes,
                caps,
                at,
                scope,
                policy,
            )? {
                TextInboundStage1::None => Ok(HostInboundStage1::None),
                TextInboundStage1::Decoded(v) => {
                    Ok(HostInboundStage1::Decoded(HostDecodedInbound::Json(v)))
                }
                TextInboundStage1::NeedsDecode(assembled) => {
                    Ok(HostInboundStage1::NeedsTextDecode(assembled))
                }
            }
        }
        QueuedInbound::Binary { bytes, at } => {
            ensure!(caps.binary, "对端未协商二进制传输");
            let plaintext = crypto.channel.open_binary_frame(conn, &bytes)?;
            match chunks::receive_binary_stage1(&mut crypto.receiver, &plaintext, caps, at, policy)?
            {
                BinaryInboundStage1::None => Ok(HostInboundStage1::None),
                BinaryInboundStage1::Decoded(BinaryPayload::Json(v)) => {
                    Ok(HostInboundStage1::Decoded(HostDecodedInbound::Json(v)))
                }
                BinaryInboundStage1::Decoded(BinaryPayload::RpcRequest { id, meta, payload }) => {
                    Ok(HostInboundStage1::Decoded(
                        HostDecodedInbound::BinaryRpcRequest { id, meta, payload },
                    ))
                }
                BinaryInboundStage1::Decoded(BinaryPayload::RpcResponse { id, payload }) => {
                    ensure!(bidir, "无效业务请求");
                    Ok(HostInboundStage1::Decoded(
                        HostDecodedInbound::BinaryRpcResponse { id, payload },
                    ))
                }
                BinaryInboundStage1::NeedsDecode(assembled) => {
                    Ok(HostInboundStage1::NeedsBinaryDecode(assembled))
                }
            }
        }
    }
}

fn defer_topic(deferred: &mut BTreeSet<String>, topic: &str) {
    if deferred.contains("*") {
        return;
    }
    if topic == "*" {
        deferred.clear();
        deferred.insert("*".into());
        return;
    }
    deferred.insert(topic.to_owned());
    if deferred.len() > MAX_DEFERRED_TOPICS {
        deferred.clear();
        deferred.insert("*".into());
    }
}

fn role_for_kind(kind: DeviceKind) -> Option<&'static str> {
    match kind {
        DeviceKind::Mobile => None,
        DeviceKind::OwnerPc => Some("owner"),
    }
}

fn build_pending_outbound_intros(
    st: &State,
    cfg: &Config,
    target_pc_id: &str,
) -> Result<Vec<PeerIntroduction>> {
    let rows = st.read_snapshot(|db| {
        let mut stmt = db.prepare_cached(
            "SELECT rp.pc_id, rp.name, rp.host_public_key, rp.relay_url, rp.client_ticket, rp.direct_endpoints
             FROM pending_outbound_intros poi
             JOIN remote_peers rp ON rp.pc_id = poi.intro_peer_pc
             WHERE poi.target_pc_id = ? AND rp.role = 'owner' AND rp.pc_id != ?
             ORDER BY poi.issued_at, rp.pc_id",
        )?;
        let rows = stmt
            .query_map(params![target_pc_id, target_pc_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;

    let issued_at = (now().max(0) as u64) / 1000;
    let mut intros = Vec::with_capacity(rows.len());
    for (p_id, p_name, p_pk, p_relay, p_tk, p_eps_json) in rows {
        if decode::<32>(&p_pk).is_err() || decode::<32>(&p_tk).is_err() {
            continue;
        }
        let p_eps: Vec<String> = serde_json::from_str::<Vec<String>>(&p_eps_json)
            .unwrap_or_default()
            .into_iter()
            .filter(|ep| validate_direct_ws_url(ep).is_ok())
            .take(MAX_PEER_DIRECT_ENDPOINTS)
            .collect();
        let mut intro = PeerIntroduction::default();
        intro.introducer_pc = cfg.pc.clone();
        intro.peer_pc = p_id;
        intro.peer_name = p_name;
        intro.peer_pk = p_pk;
        intro.relay_url = p_relay;
        intro.client_ticket = p_tk;
        intro.direct_endpoints = p_eps;
        intro.issued_at = issued_at;
        if sign_peer_introduction(&cfg.identity, &mut intro).is_ok() {
            intros.push(intro);
        }
    }
    Ok(intros)
}

#[derive(Default)]
pub(super) struct Room {
    pub online: bool,
    pub binary: bool,
    pub reconnect: bool,
    pub direct_endpoints: Vec<String>,
    direct_conns: HashSet<String>,
    lan_pair_conns: HashSet<String>,
    endpoint_generation: u64,
    pub evicted_direct_conns: Vec<String>,
    pub mutual_peer_updated: bool,
    bidir_events: Vec<BidirLifecycleEvent>,
    pair_registry: TunnelPairRegistry,
    tickets: IngressTickets,
    invite: Option<Invite>,
    peers: HashMap<String, Peer>,
    next_notice_id: u64,
    pub out: Vec<Outbound>,
    offload: Option<OffloadChannel>,
    relay_backpressured: bool,
    ready_rpcs: VecDeque<Rpc>,
}

impl Room {
    pub(super) fn with_services(
        pair_registry: TunnelPairRegistry,
        tickets: IngressTickets,
    ) -> Self {
        Self {
            pair_registry,
            tickets,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn pair_registry(&self) -> &TunnelPairRegistry {
        &self.pair_registry
    }

    #[cfg(test)]
    pub(super) fn tickets(&self) -> &IngressTickets {
        &self.tickets
    }

    pub(super) fn enable_offload(&mut self) {
        if self.offload.is_none() {
            self.offload = Some(OffloadChannel::new());
        }
    }

    pub(super) fn has_pending_offload(&self) -> bool {
        self.offload.as_ref().is_some_and(|ch| ch.in_flight > 0)
    }

    fn is_transport_inbound_backpressured(&self, direct: bool) -> bool {
        if !self.has_pending_offload() {
            return false;
        }
        let mut total_bytes = 0usize;
        for (conn, peer) in &self.peers {
            if self.direct_conns.contains(conn) != direct {
                continue;
            }
            if let Phase::Active(active) = &peer.phase {
                if active.is_inbound_backpressured() {
                    return true;
                }
                total_bytes = total_bytes.saturating_add(active.pending_inbound_bytes);
                if total_bytes >= PENDING_INBOUND_MAX_BYTES {
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn is_direct_inbound_backpressured(&self) -> bool {
        self.is_transport_inbound_backpressured(true)
    }

    pub(super) fn drain_bidir_events(&mut self) -> Vec<BidirLifecycleEvent> {
        std::mem::take(&mut self.bidir_events)
    }

    pub(super) async fn recv_offload(&mut self) -> Option<OffloadDone> {
        self.offload.as_mut()?.rx.recv().await
    }

    fn take_first_or_queue_rpcs(&mut self, rpcs: Vec<Rpc>) -> Option<Rpc> {
        let mut iter = rpcs.into_iter();
        let first = iter.next();
        self.ready_rpcs.extend(iter);
        first
    }

    fn take_active_crypto(&mut self, conn: &str) -> Option<Box<PeerCryptoBox>> {
        let peer = self.peers.get_mut(conn)?;
        let Phase::Active(active) = &mut peer.phase else {
            return None;
        };
        let state = std::mem::replace(&mut active.crypto, PeerCryptoState::Busy);
        match state {
            PeerCryptoState::Idle(crypto) => Some(crypto),
            PeerCryptoState::Busy => None,
        }
    }

    pub(super) fn pump_all_peers(&mut self, st: &State, relay_backpressured: bool) -> Vec<Rpc> {
        self.relay_backpressured = relay_backpressured;
        let mut rpcs: Vec<Rpc> = self.ready_rpcs.drain(..).collect();
        if self.offload.is_none() {
            return rpcs;
        }
        let candidates: Vec<String> = self
            .peers
            .iter()
            .filter_map(|(conn, peer)| {
                let Phase::Active(active) = &peer.phase else {
                    return None;
                };
                if matches!(active.crypto, PeerCryptoState::Busy) {
                    return None;
                }
                let is_direct = self.direct_conns.contains(conn);
                let pause_bulk = !is_direct && relay_backpressured;
                let has_work = !active.outbound.p0.is_empty()
                    || (!active.inbound_decoding && !active.pending_inbound.is_empty())
                    || matches!(active.outbound.p1.front(), Some(OutboundEntry::Ready(_)))
                    || (!pause_bulk
                        && !active.outbound.p1_blocked_on_encode()
                        && !active.outbound.p2.is_empty());
                has_work.then(|| conn.clone())
            })
            .collect();
        for conn in candidates {
            rpcs.extend(self.pump_peer_crypto(st, &conn, relay_backpressured));
        }
        rpcs
    }

    fn pump_peer_crypto(&mut self, st: &State, conn: &str, relay_backpressured: bool) -> Vec<Rpc> {
        if self.offload.is_none() {
            return Vec::new();
        }
        let mut ready_rpcs = Vec::new();
        loop {
            let is_direct = self.direct_conns.contains(conn);
            let pause_bulk = !is_direct && relay_backpressured;

            enum Step {
                None,
                OutboundSingle(SinglePlaintext),
                OutboundStream(TrackedOutboundStream),
                Inbound(QueuedInbound),
            }

            let (step, caps, bidir, transcript) = {
                let Some(peer) = self.peers.get_mut(conn) else {
                    break;
                };
                let bidir = peer.bidir;
                let Phase::Active(active) = &mut peer.phase else {
                    break;
                };
                if matches!(active.crypto, PeerCryptoState::Busy) {
                    break;
                }
                let step = if let Some(p0) = active.outbound.p0.pop_front() {
                    Step::OutboundSingle(p0)
                } else if !active.inbound_decoding && !active.pending_inbound.is_empty() {
                    Step::Inbound(
                        active
                            .pop_pending_inbound()
                            .expect("pending_inbound checked non-empty"),
                    )
                } else if let Some(p1) = active.outbound.pop_ready_p1() {
                    Step::OutboundSingle(p1)
                } else if !pause_bulk && !active.outbound.p1_blocked_on_encode() {
                    match active.outbound.p2.pop_front() {
                        Some(BulkOutbound::Single(s)) => Step::OutboundSingle(s),
                        Some(BulkOutbound::Stream(stream)) => Step::OutboundStream(stream),
                        None => Step::None,
                    }
                } else {
                    Step::None
                };
                (step, peer.caps, bidir, active.identity.transcript)
            };

            match step {
                Step::None => break,
                Step::OutboundSingle(single) => {
                    if single.is_large() {
                        let Some(crypto) = self.take_active_crypto(conn) else {
                            break;
                        };
                        let conn_owned = conn.to_owned();
                        let conn_err = conn.to_owned();
                        let offload = self.offload.as_mut().expect("offload enabled");
                        offload.spawn_blocking_done(
                            move || {
                                let mut crypto = crypto;
                                let result = chunks::encrypt_host_single(
                                    &mut crypto.channel,
                                    &conn_owned,
                                    &single,
                                    HostTextFormat::Serialized,
                                )
                                .map(Some);
                                OffloadDoneKind::OutboundEncrypted {
                                    conn: conn_owned,
                                    transcript,
                                    crypto: Some(crypto),
                                    remainder: None,
                                    result,
                                }
                            },
                            move |err| OffloadDoneKind::OutboundEncrypted {
                                conn: conn_err,
                                transcript,
                                crypto: None,
                                remainder: None,
                                result: Err(err),
                            },
                        );
                        break;
                    }
                    let res = {
                        let Some(Peer {
                            phase: Phase::Active(active),
                            ..
                        }) = self.peers.get_mut(conn)
                        else {
                            break;
                        };
                        let PeerCryptoState::Idle(crypto) = &mut active.crypto else {
                            break;
                        };
                        chunks::encrypt_host_single(
                            &mut crypto.channel,
                            conn,
                            &single,
                            HostTextFormat::Value,
                        )
                    };
                    match res {
                        Ok(frame) => self.out.push(frame),
                        Err(_) => {
                            self.remove_peer(st, conn);
                            st.notify("remote");
                            break;
                        }
                    }
                }
                Step::OutboundStream(mut stream) => {
                    if stream.next_chunk_is_large() {
                        let Some(crypto) = self.take_active_crypto(conn) else {
                            break;
                        };
                        let conn_owned = conn.to_owned();
                        let conn_err = conn.to_owned();
                        let offload = self.offload.as_mut().expect("offload enabled");
                        offload.spawn_blocking_done(
                            move || {
                                let mut crypto = crypto;
                                let result = stream.next_host_frame(
                                    &mut crypto.channel,
                                    &conn_owned,
                                    HostTextFormat::Serialized,
                                );
                                let remainder = (!stream.is_finished()).then_some(stream);
                                OffloadDoneKind::OutboundEncrypted {
                                    conn: conn_owned,
                                    transcript,
                                    crypto: Some(crypto),
                                    remainder,
                                    result,
                                }
                            },
                            move |err| OffloadDoneKind::OutboundEncrypted {
                                conn: conn_err,
                                transcript,
                                crypto: None,
                                remainder: None,
                                result: Err(err),
                            },
                        );
                        break;
                    }
                    let res = {
                        let Some(Peer {
                            phase: Phase::Active(active),
                            ..
                        }) = self.peers.get_mut(conn)
                        else {
                            break;
                        };
                        let PeerCryptoState::Idle(crypto) = &mut active.crypto else {
                            break;
                        };
                        stream.next_host_frame(&mut crypto.channel, conn, HostTextFormat::Value)
                    };
                    match res {
                        Ok(maybe_frame) => {
                            if let Some(frame) = maybe_frame {
                                self.out.push(frame);
                            }
                            if !stream.is_finished()
                                && let Some(Peer {
                                    phase: Phase::Active(active),
                                    ..
                                }) = self.peers.get_mut(conn)
                            {
                                active.outbound.p2.push_front(BulkOutbound::Stream(stream));
                            }
                        }
                        Err(_) => {
                            self.remove_peer(st, conn);
                            st.notify("remote");
                            break;
                        }
                    }
                }
                Step::Inbound(queued) => {
                    let at = queued.at();
                    if queued.is_large() {
                        let Some(crypto) = self.take_active_crypto(conn) else {
                            break;
                        };
                        let conn_owned = conn.to_owned();
                        let conn_err = conn.to_owned();
                        let offload = self.offload.as_mut().expect("offload enabled");
                        offload.spawn_blocking_done(
                            move || {
                                let mut crypto = crypto;
                                let result = run_host_inbound_stage1(
                                    &mut crypto,
                                    &conn_owned,
                                    caps,
                                    bidir,
                                    queued,
                                    AssembledDecodePolicy::DeferLarge,
                                );
                                OffloadDoneKind::InboundStage1 {
                                    conn: conn_owned,
                                    transcript,
                                    crypto: Some(crypto),
                                    at,
                                    result,
                                }
                            },
                            move |err| OffloadDoneKind::InboundStage1 {
                                conn: conn_err,
                                transcript,
                                crypto: None,
                                at,
                                result: Err(err),
                            },
                        );
                        break;
                    }
                    let stage1 = {
                        let Some(Peer {
                            phase: Phase::Active(active),
                            ..
                        }) = self.peers.get_mut(conn)
                        else {
                            break;
                        };
                        let PeerCryptoState::Idle(crypto) = &mut active.crypto else {
                            break;
                        };
                        run_host_inbound_stage1(
                            crypto,
                            conn,
                            caps,
                            bidir,
                            queued,
                            AssembledDecodePolicy::DeferLarge,
                        )
                    };
                    ready_rpcs.extend(self.apply_host_inbound_stage1(
                        st,
                        conn,
                        transcript,
                        caps,
                        bidir,
                        at,
                        stage1,
                        PostDecodePump::DeferToCaller,
                    ));
                }
            }
        }
        ready_rpcs
    }

    pub(super) fn finish_offload(
        &mut self,
        st: &State,
        done: OffloadDone,
        relay_backpressured: bool,
    ) -> Vec<Rpc> {
        self.relay_backpressured = relay_backpressured;
        if let Some(offload) = &mut self.offload {
            offload.in_flight = offload.in_flight.saturating_sub(1);
        }
        match done.0 {
            OffloadDoneKind::OutboundReplyEncoded {
                conn,
                transcript,
                result,
            } => {
                let matched = matches!(
                    self.peers.get(&conn),
                    Some(Peer { phase: Phase::Active(active), .. }) if active.identity.transcript == transcript
                );
                if !matched {
                    return Vec::new();
                }
                match result {
                    Ok(encoded) => {
                        if let Some(Peer {
                            phase: Phase::Active(active),
                            ..
                        }) = self.peers.get_mut(&conn)
                        {
                            active
                                .outbound
                                .push_encoded(PriorityClass::P1Interactive, encoded);
                        }
                        self.pump_peer_crypto(st, &conn, relay_backpressured)
                    }
                    Err(_) => {
                        self.remove_peer(st, &conn);
                        st.notify("remote");
                        Vec::new()
                    }
                }
            }
            OffloadDoneKind::OutboundReverseCallEncoded {
                conn,
                transcript,
                id,
                priority,
                result,
            } => {
                let matched = matches!(
                    self.peers.get(&conn),
                    Some(Peer { phase: Phase::Active(active), bidir: true, .. })
                        if active.identity.transcript == transcript
                );
                if !matched {
                    return Vec::new();
                }
                match result {
                    Ok(encoded) => {
                        let should_pump = if let Some(Peer {
                            phase: Phase::Active(active),
                            ..
                        }) = self.peers.get_mut(&conn)
                        {
                            if active.pending_reverse_calls.contains_key(&id) {
                                active.outbound.push_encoded(priority, encoded);
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if should_pump {
                            self.pump_peer_crypto(st, &conn, relay_backpressured)
                        } else {
                            Vec::new()
                        }
                    }
                    Err(err) => {
                        if let Some(Peer {
                            phase: Phase::Active(active),
                            ..
                        }) = self.peers.get_mut(&conn)
                            && let Some(reply) = active.pending_reverse_calls.remove(&id)
                        {
                            let _ = reply.send(Err(err));
                        }
                        Vec::new()
                    }
                }
            }
            OffloadDoneKind::OutboundSlotEncoded {
                conn,
                transcript,
                slot_id,
                result,
            } => {
                let matched = matches!(
                    self.peers.get(&conn),
                    Some(Peer { phase: Phase::Active(active), .. }) if active.identity.transcript == transcript
                );
                if !matched {
                    return Vec::new();
                }
                match result {
                    Ok(encoded) => {
                        if let Some(Peer {
                            phase: Phase::Active(active),
                            ..
                        }) = self.peers.get_mut(&conn)
                        {
                            active.outbound.fill_p1_slot(slot_id, encoded);
                        }
                        self.pump_peer_crypto(st, &conn, relay_backpressured)
                    }
                    Err(_) => {
                        self.remove_peer(st, &conn);
                        st.notify("remote");
                        Vec::new()
                    }
                }
            }
            OffloadDoneKind::OutboundEncrypted {
                conn,
                transcript,
                crypto,
                remainder,
                result,
            } => {
                let matched = matches!(
                    self.peers.get(&conn),
                    Some(Peer { phase: Phase::Active(active), .. }) if active.identity.transcript == transcript
                );
                if !matched {
                    return Vec::new();
                }
                let (Some(crypto), Ok(maybe_frame)) = (crypto, result) else {
                    self.remove_peer(st, &conn);
                    st.notify("remote");
                    return Vec::new();
                };
                if let Some(frame) = maybe_frame {
                    self.out.push(frame);
                }
                if let Some(Peer {
                    phase: Phase::Active(active),
                    ..
                }) = self.peers.get_mut(&conn)
                {
                    active.crypto = PeerCryptoState::Idle(crypto);
                    if let Some(stream) = remainder {
                        active.outbound.p2.push_front(BulkOutbound::Stream(stream));
                    }
                }
                self.pump_peer_crypto(st, &conn, relay_backpressured)
            }
            OffloadDoneKind::InboundStage1 {
                conn,
                transcript,
                crypto,
                at,
                result,
            } => {
                let (caps, bidir) = match self.peers.get_mut(&conn) {
                    Some(Peer {
                        phase: Phase::Active(active),
                        caps,
                        bidir,
                        ..
                    }) if active.identity.transcript == transcript => {
                        let Some(crypto) = crypto else {
                            self.remove_peer(st, &conn);
                            st.notify("remote");
                            return Vec::new();
                        };
                        active.crypto = PeerCryptoState::Idle(crypto);
                        (*caps, *bidir)
                    }
                    _ => return Vec::new(),
                };
                let mut rpcs = self.apply_host_inbound_stage1(
                    st,
                    &conn,
                    transcript,
                    caps,
                    bidir,
                    at,
                    result,
                    PostDecodePump::DeferToCaller,
                );
                rpcs.extend(self.pump_peer_crypto(st, &conn, relay_backpressured));
                rpcs
            }
            OffloadDoneKind::InboundStage2 {
                conn,
                transcript,
                at,
                result,
            } => {
                let matched = match self.peers.get_mut(&conn) {
                    Some(Peer {
                        phase: Phase::Active(active),
                        ..
                    }) if active.identity.transcript == transcript => {
                        active.inbound_decoding = false;
                        true
                    }
                    _ => false,
                };
                if !matched {
                    return Vec::new();
                }
                let mut rpcs = self.apply_host_decoded_inbound(
                    st,
                    &conn,
                    at,
                    result,
                    PostDecodePump::DeferToCaller,
                );
                rpcs.extend(self.pump_peer_crypto(st, &conn, relay_backpressured));
                rpcs
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_host_inbound_stage1(
        &mut self,
        st: &State,
        conn: &str,
        transcript: [u8; 32],
        caps: TransportCaps,
        bidir: bool,
        at: Instant,
        stage1: Result<HostInboundStage1>,
        pump: PostDecodePump,
    ) -> Vec<Rpc> {
        match stage1 {
            Ok(HostInboundStage1::None) => Vec::new(),
            Ok(HostInboundStage1::Decoded(decoded)) => {
                self.apply_host_decoded_inbound(st, conn, at, Ok(decoded), pump)
            }
            Ok(HostInboundStage1::NeedsBinaryDecode(assembled)) => {
                if let Some(Peer {
                    phase: Phase::Active(active),
                    ..
                }) = self.peers.get_mut(conn)
                {
                    active.inbound_decoding = true;
                }
                let conn_owned = conn.to_owned();
                let conn_err = conn.to_owned();
                let offload = self.offload.as_mut().expect("offload enabled");
                offload.spawn_blocking_done(
                    move || {
                        let result =
                            chunks::decode_binary_payload(&assembled, caps).and_then(|payload| {
                                match payload {
                                    BinaryPayload::Json(v) => Ok(HostDecodedInbound::Json(v)),
                                    BinaryPayload::RpcRequest { id, meta, payload } => {
                                        Ok(HostDecodedInbound::BinaryRpcRequest {
                                            id,
                                            meta,
                                            payload,
                                        })
                                    }
                                    BinaryPayload::RpcResponse { id, payload } => {
                                        ensure!(bidir, "无效业务请求");
                                        Ok(HostDecodedInbound::BinaryRpcResponse { id, payload })
                                    }
                                }
                            });
                        OffloadDoneKind::InboundStage2 {
                            conn: conn_owned,
                            transcript,
                            at,
                            result,
                        }
                    },
                    move |err| OffloadDoneKind::InboundStage2 {
                        conn: conn_err,
                        transcript,
                        at,
                        result: Err(err),
                    },
                );
                Vec::new()
            }
            Ok(HostInboundStage1::NeedsTextDecode(assembled)) => {
                if let Some(Peer {
                    phase: Phase::Active(active),
                    ..
                }) = self.peers.get_mut(conn)
                {
                    active.inbound_decoding = true;
                }
                let scope = if bidir {
                    TextDecodeScope::HostBidir
                } else {
                    TextDecodeScope::Host
                };
                let conn_owned = conn.to_owned();
                let conn_err = conn.to_owned();
                let offload = self.offload.as_mut().expect("offload enabled");
                offload.spawn_blocking_done(
                    move || {
                        let result = chunks::decode_assembled_text(&assembled, caps, scope)
                            .map(HostDecodedInbound::Json);
                        OffloadDoneKind::InboundStage2 {
                            conn: conn_owned,
                            transcript,
                            at,
                            result,
                        }
                    },
                    move |err| OffloadDoneKind::InboundStage2 {
                        conn: conn_err,
                        transcript,
                        at,
                        result: Err(err),
                    },
                );
                Vec::new()
            }
            Err(_) => {
                self.remove_peer(st, conn);
                st.notify("remote");
                Vec::new()
            }
        }
    }

    fn apply_host_decoded_inbound(
        &mut self,
        st: &State,
        conn: &str,
        at: Instant,
        decoded: Result<HostDecodedInbound>,
        pump: PostDecodePump,
    ) -> Vec<Rpc> {
        let Ok(decoded) = decoded else {
            self.remove_peer(st, conn);
            st.notify("remote");
            return Vec::new();
        };
        let mut needs_pump = false;
        let result = {
            let Some(peer) = self.peers.get_mut(conn) else {
                return Vec::new();
            };
            match decoded {
                HostDecodedInbound::Json(msg) => Self::handle_json_message(
                    &mut self.out,
                    self.offload.as_mut(),
                    &mut self.mutual_peer_updated,
                    &mut self.bidir_events,
                    st,
                    conn,
                    peer,
                    msg,
                    at,
                    &mut needs_pump,
                ),
                HostDecodedInbound::BinaryRpcRequest { id, meta, payload } => {
                    let Phase::Active(active) = &peer.phase else {
                        return Vec::new();
                    };
                    field(&meta, "route").map(str::to_owned).map(|route| {
                        Some(Rpc {
                            conn: conn.into(),
                            transcript: active.identity.transcript,
                            device: active.identity.device_id.clone(),
                            key: active.identity.public_key.clone(),
                            id: Value::String(id),
                            route,
                            body: meta,
                            binary_payload: Some(payload),
                        })
                    })
                }
                HostDecodedInbound::BinaryRpcResponse { id, payload } => {
                    if !peer.bidir {
                        Err(anyhow!("无效业务请求"))
                    } else {
                        if let Phase::Active(active) = &mut peer.phase
                            && let Some(reply) = active.pending_reverse_calls.remove(&id)
                        {
                            let _ = reply.send(Ok(ReverseReply::Binary(payload)));
                        }
                        Ok(None)
                    }
                }
            }
        };
        match result {
            Ok(rpc) => {
                let mut rpcs = Vec::new();
                if let Some(rpc) = rpc {
                    rpcs.push(rpc);
                }
                if needs_pump
                    && let PostDecodePump::Pump {
                        relay_backpressured,
                    } = pump
                {
                    rpcs.extend(self.pump_peer_crypto(st, conn, relay_backpressured));
                }
                rpcs
            }
            Err(_) => {
                self.remove_peer(st, conn);
                st.notify("remote");
                Vec::new()
            }
        }
    }

    fn push_text(&mut self, value: Value) {
        self.out.push(Outbound::Text(value));
    }

    pub(super) fn accepting(&self) -> bool {
        self.online || !self.direct_endpoints.is_empty()
    }

    pub(super) fn set_direct_endpoints(&mut self, endpoints: Vec<String>) {
        if self.direct_endpoints == endpoints {
            return;
        }
        self.direct_endpoints = endpoints;
        self.endpoint_generation = self.endpoint_generation.wrapping_add(1);
        let generation = self.endpoint_generation;
        let candidates: Vec<Value> = self
            .direct_endpoints
            .iter()
            .enumerate()
            .map(|(idx, url)| json!({"url": url, "priority": idx.min(255) as u8}))
            .collect();
        let frame = json!({
            "kind": "direct_endpoints",
            "generation": generation,
            "endpoints": candidates,
        });
        for (conn, peer) in &mut self.peers {
            if peer.peer_v2
                && let Phase::Active(active) = &mut peer.phase
            {
                let mut needs_pump = false;
                let _ = push_active_json(
                    &mut self.out,
                    self.offload.as_mut(),
                    conn,
                    peer.caps,
                    active,
                    &frame,
                    None,
                    &mut needs_pump,
                );
            }
        }
    }

    pub(super) fn mark_direct_conn(
        &mut self,
        conn: &str,
        connected: bool,
        lan_pair_only: bool,
    ) -> bool {
        if connected {
            if self.peers.len() >= MAX_ROOM_PEERS || self.peers.contains_key(conn) {
                return false;
            }
            self.direct_conns.insert(conn.to_owned());
            if lan_pair_only {
                self.lan_pair_conns.insert(conn.to_owned());
            }
        } else {
            self.direct_conns.remove(conn);
            self.lan_pair_conns.remove(conn);
        }
        true
    }

    pub(super) fn disconnect_direct_peer(&mut self, st: &State, conn: &str) {
        self.mark_direct_conn(conn, false, false);
        if self.remove_peer(st, conn).is_some() {
            st.notify("remote");
        }
    }

    pub(super) fn on_tunnel_offline(&mut self) {
        self.online = false;
        self.pair_registry.clear();
        if let Some(inv) = &mut self.invite {
            inv.registered = false;
        }
    }

    fn detach_peer(&mut self, st: &State, conn: &str) {
        self.lan_pair_conns.remove(conn);
        st.terminals.detach_connection(conn);
        if self.direct_conns.remove(conn) {
            self.evicted_direct_conns.push(conn.to_owned());
        }
    }

    fn remove_peer(&mut self, st: &State, conn: &str) -> Option<Peer> {
        let mut peer = self.peers.remove(conn)?;
        if let Phase::Active(active) = &mut peer.phase {
            active.fail_pending_reverse_calls("连接已断开");
            if peer.bidir {
                self.bidir_events.push(BidirLifecycleEvent::Deactivated {
                    peer_id: active.identity.device_id.clone(),
                    conn: conn.to_owned(),
                });
            }
        }
        self.ready_rpcs.retain(|rpc| rpc.conn != conn);
        self.detach_peer(st, conn);
        Some(peer)
    }

    fn retain_peers(
        &mut self,
        st: &State,
        mut f: impl FnMut(
            &mut Vec<Outbound>,
            Option<&mut OffloadChannel>,
            &str,
            &mut Peer,
            &mut bool,
        ) -> Result<()>,
    ) {
        let mut removed = Vec::new();
        let mut deactivated_bidir = Vec::new();
        let mut to_pump = Vec::new();
        let out = &mut self.out;
        let offload = &mut self.offload;
        self.peers.retain(|conn, peer| {
            let mut needs_pump = false;
            if f(out, offload.as_mut(), conn, peer, &mut needs_pump).is_ok() {
                if needs_pump {
                    to_pump.push(conn.clone());
                }
                true
            } else {
                if let Phase::Active(active) = &mut peer.phase {
                    active.fail_pending_reverse_calls("连接已断开");
                    if peer.bidir {
                        deactivated_bidir.push((active.identity.device_id.clone(), conn.clone()));
                    }
                }
                removed.push(conn.clone());
                false
            }
        });
        for (peer_id, conn) in deactivated_bidir {
            self.bidir_events
                .push(BidirLifecycleEvent::Deactivated { peer_id, conn });
        }
        if !removed.is_empty() {
            for conn in &removed {
                self.detach_peer(st, conn);
            }
            st.notify("remote");
        }
        for conn in to_pump {
            let rpcs = self.pump_peer_crypto(st, &conn, self.relay_backpressured);
            self.ready_rpcs.extend(rpcs);
        }
    }

    fn reset_for_reconnect(&mut self, st: &State) {
        let mut deactivated_bidir = std::mem::take(&mut self.bidir_events);
        for (conn, mut peer) in self.peers.drain() {
            st.terminals.detach_connection(&conn);
            if let Phase::Active(active) = &mut peer.phase {
                active.fail_pending_reverse_calls("网关重连");
                if peer.bidir {
                    deactivated_bidir.push(BidirLifecycleEvent::Deactivated {
                        peer_id: active.identity.device_id.clone(),
                        conn,
                    });
                }
            }
        }
        let direct_endpoints = std::mem::take(&mut self.direct_endpoints);
        let endpoint_generation = self.endpoint_generation;
        let offload = self.offload.is_some().then(OffloadChannel::new);
        let evicted_direct: Vec<String> = std::mem::take(&mut self.direct_conns)
            .into_iter()
            .chain(std::mem::take(&mut self.evicted_direct_conns))
            .collect();
        self.pair_registry.clear();
        self.tickets.set_invite_ticket(None);
        let pair_registry = self.pair_registry.clone();
        let tickets = self.tickets.clone();
        *self = Room {
            reconnect: true,
            direct_endpoints,
            endpoint_generation,
            evicted_direct_conns: evicted_direct,
            bidir_events: deactivated_bidir,
            pair_registry,
            tickets,
            offload,
            ..Room::default()
        };
    }

    pub(super) fn has_active_peers(&self) -> bool {
        self.accepting()
            && self
                .peers
                .values()
                .any(|p| matches!(p.phase, Phase::Active(..)))
    }

    pub(super) fn expire(&mut self, st: &State, at: Instant) -> Result<()> {
        if self.invite.as_ref().is_some_and(|i| i.expires <= at) {
            let inv = self.invite.take().expect("invite exists");
            if inv.registered {
                self.pair_registry.unregister(&inv.token);
            }
            self.tickets.set_invite_ticket(None);
            st.notify("remote");
        }
        let mut expired = Vec::new();
        for (conn, peer) in &mut self.peers {
            match &mut peer.phase {
                Phase::Active(active) => {
                    if let PeerCryptoState::Idle(crypto) = &mut active.crypto {
                        crypto.receiver.expire(at);
                    }
                }
                _ if peer.deadline <= at => expired.push(conn.clone()),
                _ => (),
            }
        }
        for conn in expired {
            self.end(st, &conn, "expired")?;
            st.notify("remote");
        }
        Ok(())
    }

    fn end(&mut self, st: &State, conn: &str, reason: &str) -> Result<()> {
        let removed = self.remove_peer(st, conn);
        if let Some(Peer {
            phase: Phase::Pending(mut ch, _) | Phase::Proof(mut ch),
            pairing: true,
            ..
        }) = removed
        {
            self.push_text(ch.encrypt_frame(
                conn,
                &serde_json::to_vec(&json!({"kind":"pair_end","reason":reason}))?,
            )?);
        }
        Ok(())
    }

    fn cancel(&mut self, st: &State) -> Result<()> {
        if let Some(i) = self.invite.take() {
            if i.registered {
                self.pair_registry.unregister(&i.token);
            }
            self.tickets.set_invite_ticket(None);
        }
        if let Some(conn) = self
            .peers
            .iter()
            .find(|(_, p)| p.pairing)
            .map(|(c, _)| c.clone())
        {
            self.end(st, &conn, "rejected")?;
        }
        Ok(())
    }

    pub(super) fn peer_binary(&self, conn: &str) -> bool {
        self.peers
            .get(conn)
            .is_some_and(|p| matches!(p.phase, Phase::Active(..)) && p.caps.binary)
    }

    pub(super) fn foreground(&self, at: Instant) -> bool {
        self.peers.values().any(|p| p.is_foreground(at))
    }

    pub(super) fn status(&self, st: &State, cfg: &Config) -> Result<Value> {
        let mut status = cfg.status(st)?;
        let pair_token = self
            .invite
            .as_ref()
            .map(|i| i.pair_token(cfg, &self.direct_endpoints));
        status["online"] = json!(self.online);
        status["directEndpoints"] = json!(self.direct_endpoints);
        status["pairToken"] = json!(pair_token);
        status["foreground"] = json!(self.foreground(Instant::now()));
        status["invite"] = json!(self.invite.as_ref().map(|i| json!({
            "url": i.url,
            "qr": i.qr,
            "shortCode": i.registered.then_some(&i.code),
            "pairToken": i.pair_token(cfg, &self.direct_endpoints),
            "expiresInMs": i.expires.saturating_duration_since(Instant::now()).as_millis() as u64
        })));
        status["pending"] = json!(self.peers.values().find_map(|p| match &p.phase {
            Phase::Pending(ch, name) => Some(json!({
                "transcript": hex::encode(ch.transcript()),
                "deviceId": ch.id(),
                "deviceName": name,
                "code": ch.code(),
                "isPc": p.is_pc(),
                "deviceKind": if p.is_pc() { "owner_pc" } else { "mobile" },
                "expiresInMs": p.deadline.saturating_duration_since(Instant::now()).as_millis() as u64
            })),
            _ => None
        }));
        status["onlineDevices"] = json!(
            self.peers
                .values()
                .filter_map(|p| match &p.phase {
                    Phase::Active(active) => Some(active.identity.device_id.as_str()),
                    _ => None,
                })
                .collect::<BTreeSet<_>>()
        );
        status["peers"] = json!([]);
        status["lanPeers"] = json!([]);
        status["introductions"] = json!([]);
        status["outboundPending"] = Value::Null;
        status["tunnel"] = cfg.default_tunnel_status(self.online);
        Ok(status)
    }

    fn add_mobile_routes(&self, cfg: &Config, device_ticket: &str, ok: &mut Value) {
        ok["host_pc"] = json!(cfg.pc);
        ok["pc_name"] = json!(cfg.name);
        ok["direct_endpoints"] = json!(&self.direct_endpoints);
        let tunnel_ws_url = cfg.tunnel_ws_url();
        let relay_enabled = cfg.enabled
            && cfg.tunnel_configured()
            && avaloon_protocol::validate_relay_url(&tunnel_ws_url).is_ok();
        ok["relay_enabled"] = json!(relay_enabled);
        ok["client_ticket"] = json!(device_ticket);
        if relay_enabled {
            ok["relay_url"] = json!(tunnel_ws_url);
        }
    }

    fn approve(&mut self, st: &State, cfg: &Config, conn: String, body: &Value) -> Result<()> {
        let inferred_kind = if self.peers.get(&conn).is_some_and(Peer::is_pc) {
            DeviceKind::OwnerPc
        } else {
            DeviceKind::Mobile
        };
        let kind = match body.get("mode") {
            None | Some(Value::Null) => inferred_kind,
            Some(Value::String(s)) if s.trim().is_empty() => inferred_kind,
            Some(Value::String(s)) => DeviceKind::parse(s.trim())?,
            Some(_) => bail!("无效设备角色"),
        };

        let mut peer = self.peers.remove(&conn).expect("pending peer exists");
        let mobile_routes = peer.uses_mobile_routes(kind);
        let Phase::Pending(mut channel, name) = peer.phase else {
            unreachable!()
        };

        let device_ticket = avaloon_protocol::random_hex(32)?;
        let accepting = self.accepting();
        let saved: Result<(Option<MutualGrantPayload>, Vec<PeerIntroduction>, bool)> =
            st.write_silent(|db| {
                ensure!(accepting && Instant::now() < peer.deadline, "配对请求已过期");
                let time = now();
                let bound = db.execute(
                    "INSERT INTO remote_devices(
                        id, name, public_key, created_at, last_seen_at, kind, client_ticket
                     ) VALUES(?,?,?,?,?,?,?)
                     ON CONFLICT(id) DO UPDATE SET
                        name=excluded.name,
                        last_seen_at=excluded.last_seen_at,
                        kind=excluded.kind,
                        client_ticket=excluded.client_ticket
                     WHERE remote_devices.public_key=excluded.public_key",
                    params![
                        channel.id(),
                        name,
                        channel.pk(),
                        time,
                        time,
                        kind.as_str(),
                        device_ticket,
                    ],
                )?;
                ensure!(bound == 1, "设备已绑定其他公钥");

                let mut mutual_grant = None;
                let mut intros_for_new_peer = Vec::new();
                let mut queued_outbound_intros = false;

                if kind == DeviceKind::OwnerPc {
                    let issued_at = (time.max(0) as u64) / 1000;
                    let mut stmt = db.prepare(
                        "SELECT pc_id, name, host_public_key, relay_url, client_ticket, direct_endpoints
                         FROM remote_peers WHERE role='owner' AND pc_id != ? ORDER BY created_at, pc_id",
                    )?;
                    let existing_owners = stmt
                        .query_map([channel.id()], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, String>(5)?,
                            ))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    drop(stmt);

                    let existing_owner_ids: Vec<String> = existing_owners
                        .iter()
                        .map(|(p_id, ..)| p_id.clone())
                        .collect();

                    for (p_id, p_name, p_pk, p_relay, p_tk, p_eps_json) in existing_owners {
                        if decode::<32>(&p_pk).is_err() || decode::<32>(&p_tk).is_err() {
                            continue;
                        }
                        let p_eps: Vec<String> =
                            serde_json::from_str(&p_eps_json).unwrap_or_default();
                        let mut intro = PeerIntroduction::default();
                        intro.introducer_pc = cfg.pc.clone();
                        intro.peer_pc = p_id;
                        intro.peer_name = p_name;
                        intro.peer_pk = p_pk;
                        intro.relay_url = p_relay;
                        intro.client_ticket = p_tk;
                        intro.direct_endpoints = p_eps;
                        intro.issued_at = issued_at;
                        if sign_peer_introduction(&cfg.identity, &mut intro).is_ok() {
                            intros_for_new_peer.push(intro);
                        }
                    }

                    if let Some(info) = &peer.client_peer_info {
                        let eps_json = serde_json::to_string(&info.direct_endpoints)?;
                        db.execute(
                            "INSERT INTO remote_peers(
                                pc_id, name, host_public_key, relay_url, client_ticket,
                                direct_endpoints, role, created_at, last_seen_at
                             ) VALUES(?,?,?,?,?,?,'owner',?,?)
                             ON CONFLICT(pc_id) DO UPDATE SET
                                name=excluded.name,
                                relay_url=CASE WHEN excluded.relay_url!='' THEN excluded.relay_url ELSE remote_peers.relay_url END,
                                client_ticket=CASE WHEN excluded.client_ticket!='' THEN excluded.client_ticket ELSE remote_peers.client_ticket END,
                                direct_endpoints=excluded.direct_endpoints,
                                role='owner',
                                last_seen_at=excluded.last_seen_at
                             WHERE remote_peers.host_public_key=excluded.host_public_key",
                            params![
                                channel.id(),
                                name,
                                channel.pk(),
                                info.relay_url,
                                info.client_ticket,
                                eps_json,
                                time,
                                time,
                            ],
                        )?;
                        for target_pc_id in &existing_owner_ids {
                            db.execute(
                                "INSERT INTO pending_outbound_intros(target_pc_id, intro_peer_pc, issued_at)
                                 VALUES(?,?,?)
                                 ON CONFLICT(target_pc_id, intro_peer_pc) DO UPDATE SET
                                    issued_at=excluded.issued_at",
                                params![target_pc_id, channel.id(), time],
                            )?;
                            queued_outbound_intros = true;
                        }
                    }

                    let mut grant = MutualGrantPayload::default();
                    grant.host_pc = cfg.pc.clone();
                    grant.host_name = cfg.name.clone();
                    grant.host_pk = cfg.public_key_hex();
                    grant.relay_url = if cfg.enabled && cfg.tunnel_configured() {
                        cfg.tunnel_ws_url()
                    } else {
                        String::new()
                    };
                    grant.client_ticket = device_ticket.clone();
                    grant.direct_endpoints = self.direct_endpoints.clone();
                    mutual_grant = Some(grant);
                }

                ensure!(Instant::now() < peer.deadline, "配对请求已过期");
                Ok((mutual_grant, intros_for_new_peer, queued_outbound_intros))
            });

        if saved.is_ok() {
            st.auth_cache.invalidate_device(channel.id());
            let _ = self.tickets.refresh_devices(st);
        }
        st.notify("remote");
        let (mutual_grant, introductions, queued_outbound_intros) = match saved {
            Ok(tuple) => tuple,
            Err(e) => {
                let reason = if Instant::now() >= peer.deadline {
                    "expired"
                } else {
                    "rejected"
                };
                self.detach_peer(st, &conn);
                self.push_text(channel.encrypt_frame(
                    &conn,
                    &serde_json::to_vec(&json!({"kind":"pair_end","reason":reason}))?,
                )?);
                return Err(e);
            }
        };

        if mutual_grant.is_some() && peer.client_peer_info.is_some() {
            self.mutual_peer_updated = true;
            st.notify("*");
        }

        peer.bidir = kind == DeviceKind::OwnerPc && peer.bidir_requested;
        let mut ok = json!({
            "kind": "pair_ok",
            "pc_name": cfg.name,
            "caps": negotiated_cap_names(peer.caps, peer.bidir),
        });
        if let Some(role) = role_for_kind(kind) {
            ok["role"] = json!(role);
        }
        if mobile_routes {
            self.add_mobile_routes(cfg, &device_ticket, &mut ok);
        } else {
            ok["host_pc"] = json!(&cfg.pc);
            ok["direct_endpoints"] = json!(&self.direct_endpoints);
            ok["client_ticket"] = json!(&device_ticket);
        }
        if let Some(grant) = mutual_grant {
            ok["mutual_grant"] = serde_json::to_value(grant)?;
            ok["introductions"] = serde_json::to_value(introductions)?;
        }

        self.push_text(channel.encrypt_frame(&conn, &serde_json::to_vec(&ok)?)?);
        let new_peer_id = channel.id().to_owned();
        let new_transcript = *channel.transcript();
        let mut active = ActivePeer::new(channel);
        if peer.bidir {
            let mut needs_pump = false;
            let _ = push_active_json(
                &mut self.out,
                self.offload.as_mut(),
                &conn,
                peer.caps,
                &mut active,
                &json!({"kind": "peer_sync", "active_jobs": st.active()}),
                None,
                &mut needs_pump,
            );
            self.bidir_events.push(BidirLifecycleEvent::Activated {
                peer_id: new_peer_id.clone(),
                conn: conn.clone(),
                transcript: new_transcript,
                active_jobs: peer.active_jobs,
            });
        }
        peer.phase = Phase::Active(active);
        peer.pairing = false;
        self.peers.insert(conn.clone(), peer);

        // Push persisted pending outbound introductions to online v2 owner_pc peers.
        if queued_outbound_intros {
            let mut to_pump = Vec::new();
            for (other_conn, other_peer) in &mut self.peers {
                if other_conn == &conn || !other_peer.peer_v2 {
                    continue;
                }
                if let Phase::Active(other_active) = &mut other_peer.phase
                    && other_active.identity.device_id != new_peer_id
                {
                    let is_owner = st
                        .read_snapshot(|db| {
                            let g = remote_storage::authorize_grant(
                                db,
                                &Device {
                                    id: &other_active.identity.device_id,
                                    public_key: &other_active.identity.public_key,
                                },
                            )?;
                            Ok(g.kind == DeviceKind::OwnerPc)
                        })
                        .unwrap_or(false);
                    if is_owner
                        && let Ok(pending_intros) = build_pending_outbound_intros(
                            st,
                            cfg,
                            &other_active.identity.device_id,
                        )
                    {
                        for intro in pending_intros {
                            let intro_msg = json!({
                                "kind": "peer_intro",
                                "introduction": intro,
                            });
                            let mut needs_pump = false;
                            let _ = push_active_json(
                                &mut self.out,
                                self.offload.as_mut(),
                                other_conn,
                                other_peer.caps,
                                other_active,
                                &intro_msg,
                                None,
                                &mut needs_pump,
                            );
                            if needs_pump {
                                to_pump.push(other_conn.clone());
                            }
                        }
                    }
                }
            }
            for other_conn in to_pump {
                let rpcs = self.pump_peer_crypto(st, &other_conn, self.relay_backpressured);
                self.ready_rpcs.extend(rpcs);
            }
        }
        Ok(())
    }

    fn pair_url_for(&self, cfg: &Config, token: &str, ticket: &str) -> Result<String> {
        if self.online && !cfg.tunnel_domain.is_empty() {
            cfg.pair_url(token, ticket)
        } else {
            let ep = self
                .direct_endpoints
                .first()
                .context("无可用局域网直连地址")?;
            (PairToken::DirectLan {
                endpoint: ep.clone(),
                pc: cfg.pc.clone(),
                tk: ticket.to_owned(),
                invite: token.to_owned(),
            })
            .format()
        }
    }

    pub(super) fn prepare_pair_url(&self, cfg: &Config) -> Result<(String, String, String)> {
        ensure!(self.accepting(), "远程通道未连接");
        let token = avaloon_protocol::random_hex(16)?;
        let ticket = avaloon_protocol::random_hex(32)?;
        let url = self.pair_url_for(cfg, &token, &ticket)?;
        Ok((token, ticket, url))
    }

    pub(super) fn local(
        &mut self,
        st: &State,
        cfg: &mut Config,
        route: &str,
        body: &Value,
        prepared_pair: Option<PreparedPair>,
    ) -> Result<Value> {
        self.expire(st, Instant::now())?;
        match route {
            "/remote/status" => return self.status(st, cfg),
            "/remote/background" => cfg.background(st, body)?,
            "/remote/configure" => {
                cfg.save(st, body)?;
                self.tickets.sync_config(cfg);
                let _ = self.tickets.refresh_devices(st);
                self.reset_for_reconnect(st);
            }
            "/remote/pair" => {
                ensure!(self.accepting(), "远程通道未连接");
                let (token, ticket, url, qr) = match prepared_pair {
                    Some(prepared) => {
                        let expected_url =
                            self.pair_url_for(cfg, &prepared.token, &prepared.ticket)?;
                        ensure!(expected_url == prepared.url, "远程配置已变更，请重试");
                        (prepared.token, prepared.ticket, prepared.url, prepared.qr)
                    }
                    None => {
                        let (token, ticket, url) = self.prepare_pair_url(cfg)?;
                        let qr = Invite::qr(&url)?;
                        (token, ticket, url, qr)
                    }
                };
                self.cancel(st)?;
                let code = short_code()?;
                let mut registered = false;
                if self.online && !cfg.tunnel_domain.is_empty() {
                    let bundle = TunnelPairBundle {
                        pc: cfg.pc.clone(),
                        tk: ticket.clone(),
                        invite: token.clone(),
                    };
                    ensure!(
                        self.pair_registry.register(&code, bundle, TTL),
                        "注册本地 Tunnel 配对短码失败"
                    );
                    registered = true;
                }
                self.tickets.set_invite_ticket(Some(ticket.clone()));
                self.invite = Some(Invite {
                    token,
                    ticket,
                    url,
                    qr,
                    code,
                    registered,
                    expires: Instant::now() + TTL,
                });
            }
            "/remote/cancel" => self.cancel(st)?,
            "/remote/approve" | "/remote/reject" => {
                let t = decode::<32>(field(body, "transcript")?)?;
                let conn = self
                    .peers
                    .iter()
                    .find_map(|(conn, p)| match &p.phase {
                        Phase::Pending(ch, _) if *ch.transcript() == t => Some(conn.clone()),
                        _ => None,
                    })
                    .context("配对请求已失效")?;
                if route == "/remote/reject" {
                    self.end(st, &conn, "rejected")?;
                } else {
                    self.approve(st, cfg, conn, body)?;
                }
            }
            "/remote/revoke" => {
                let id = field(body, "deviceId")?;
                let removed_peer = st.write_silent(|db| {
                    db.execute("DELETE FROM remote_devices WHERE id=?", [id])?;
                    let peers_deleted = db.execute("DELETE FROM remote_peers WHERE pc_id=?", [id])?;
                    db.execute(
                        "DELETE FROM pending_outbound_intros WHERE target_pc_id=? OR intro_peer_pc=?",
                        params![id, id],
                    )?;
                    db.execute(
                        "DELETE FROM pending_peer_intros WHERE peer_pc=? OR introducer_pc=?",
                        params![id, id],
                    )?;
                    Ok(peers_deleted > 0)
                })?;
                st.auth_cache.invalidate_device(id);
                st.apk.lock().expect("APK build lock").forget(id);
                let _ = self.tickets.refresh_devices(st);
                self.mutual_peer_updated = true;
                if removed_peer {
                    st.notify("*");
                }
                let matching_conns: Vec<String> = self
                    .peers
                    .iter()
                    .filter_map(|(c, p)| match &p.phase {
                        Phase::Active(active) if active.identity.device_id == id => Some(c.clone()),
                        Phase::Pending(ch, _) | Phase::Proof(ch) if ch.id() == id => {
                            Some(c.clone())
                        }
                        _ => None,
                    })
                    .collect();
                let had_relay_peer = matching_conns
                    .iter()
                    .any(|c| !self.direct_conns.contains(c));
                for c in &matching_conns {
                    self.remove_peer(st, c);
                }
                if had_relay_peer {
                    // The relay closes client sockets when their host leaves the room.
                    self.reset_for_reconnect(st);
                    self.mutual_peer_updated = true;
                }
            }
            _ => bail!("未知远程设置操作"),
        }
        st.notify("remote");
        self.status(st, cfg)
    }

    pub(super) fn incoming(
        &mut self,
        st: &State,
        cfg: &Config,
        msg: &Value,
    ) -> Result<Option<Rpc>> {
        let Some(kind) = msg["kind"].as_str() else {
            return Ok(None);
        };
        match kind {
            "ping" => {
                self.push_text(json!({"kind":"pong","ts":msg["ts"].as_u64().context("无效心跳")?}));
                return Ok(None);
            }
            "pong" => return Ok(None),
            _ => (),
        }
        let Some(conn) = msg["conn"].as_str().filter(|id| decode::<16>(id).is_ok()) else {
            return Ok(None);
        };
        if kind == "peer_state" {
            let Some(online) = msg["online"].as_bool() else {
                return Ok(None);
            };
            if online {
                if self.peers.len() >= MAX_ROOM_PEERS || self.peers.contains_key(conn) {
                    return Ok(None);
                }
                let transport_binary = self.direct_conns.contains(conn) || self.binary;
                self.peers.insert(
                    conn.into(),
                    Peer {
                        phase: Phase::Hello,
                        pairing: false,
                        transport_binary,
                        peer_v2: false,
                        bidir_requested: false,
                        bidir: false,
                        active_jobs: 0,
                        client_peer_info: None,
                        deadline: Instant::now()
                            + Duration::from_secs(avaloon_protocol::DISCONNECT_SECS),
                        foreground: None,
                        background: false,
                        caps: TransportCaps::none(),
                        deferred_topics: BTreeSet::new(),
                    },
                );
            } else if self.remove_peer(st, conn).is_some() {
                st.notify("remote");
            }
            return Ok(None);
        }
        if matches!(
            self.peers.get(conn),
            Some(Peer {
                phase: Phase::Active(_),
                ..
            })
        ) {
            return self.incoming_active_text(st, conn, kind, &msg["data"]);
        }
        let Some(mut peer) = self.peers.remove(conn) else {
            return Ok(None);
        };
        // A failed transition consumes the connection and its keys.
        match self.advance(st, cfg, conn, &mut peer, kind, &msg["data"]) {
            Ok(rpc) => {
                self.peers.insert(conn.into(), peer);
                Ok(rpc)
            }
            Err(_) => {
                self.detach_peer(st, conn);
                st.notify("remote");
                Ok(None)
            }
        }
    }

    fn incoming_active_text(
        &mut self,
        st: &State,
        conn: &str,
        kind: &str,
        data: &Value,
    ) -> Result<Option<Rpc>> {
        let Some(data_str) = (kind == "frame").then(|| data.as_str()).flatten() else {
            self.remove_peer(st, conn);
            st.notify("remote");
            return Ok(None);
        };
        let at = Instant::now();
        let should_queue = self.offload.is_some()
            && self.peers.get(conn).is_some_and(|peer| {
                let Phase::Active(active) = &peer.phase else {
                    return false;
                };
                chunks::should_offload_bytes(data_str.len())
                    || !active.pending_inbound.is_empty()
                    || active.inbound_decoding
                    || matches!(active.crypto, PeerCryptoState::Busy)
            });
        if should_queue {
            let pushed = self
                .peers
                .get_mut(conn)
                .is_some_and(|peer| match &mut peer.phase {
                    Phase::Active(active) => active.push_pending_inbound(QueuedInbound::TextData {
                        data: data_str.to_owned(),
                        at,
                    }),
                    _ => false,
                });
            if !pushed {
                self.remove_peer(st, conn);
                st.notify("remote");
                return Ok(None);
            }
            let rpcs = self.pump_peer_crypto(st, conn, self.relay_backpressured);
            return Ok(self.take_first_or_queue_rpcs(rpcs));
        }

        let policy = if self.offload.is_some() {
            AssembledDecodePolicy::DeferLarge
        } else {
            AssembledDecodePolicy::Inline
        };
        let (stage1, caps, bidir, transcript) = {
            let Some(peer) = self.peers.get_mut(conn) else {
                return Ok(None);
            };
            let caps = peer.caps;
            let bidir = peer.bidir;
            let scope = peer.text_decode_scope();
            let Phase::Active(active) = &mut peer.phase else {
                return Ok(None);
            };
            let transcript = active.identity.transcript;
            let PeerCryptoState::Idle(crypto) = &mut active.crypto else {
                return Ok(None);
            };
            let stage1 = (|| -> Result<HostInboundStage1> {
                let bytes = crypto.channel.decrypt(data_str)?;
                match chunks::receive_text_stage1(
                    &mut crypto.receiver,
                    &bytes,
                    caps,
                    at,
                    scope,
                    policy,
                )? {
                    TextInboundStage1::None => Ok(HostInboundStage1::None),
                    TextInboundStage1::Decoded(v) => {
                        Ok(HostInboundStage1::Decoded(HostDecodedInbound::Json(v)))
                    }
                    TextInboundStage1::NeedsDecode(assembled) => {
                        Ok(HostInboundStage1::NeedsTextDecode(assembled))
                    }
                }
            })();
            (stage1, caps, bidir, transcript)
        };
        let rpcs = self.apply_host_inbound_stage1(
            st,
            conn,
            transcript,
            caps,
            bidir,
            at,
            stage1,
            PostDecodePump::Pump {
                relay_backpressured: self.relay_backpressured,
            },
        );
        Ok(self.take_first_or_queue_rpcs(rpcs))
    }

    pub(super) fn incoming_binary(
        &mut self,
        st: &State,
        _cfg: &Config,
        bytes: Vec<u8>,
    ) -> Result<Option<Rpc>> {
        let Some(id) = bytes.get(..16) else {
            return Ok(None);
        };
        let conn = hex::encode(id);
        let at = Instant::now();
        let Some(peer) = self.peers.get(&conn) else {
            return Ok(None);
        };
        let (is_active, binary_enabled, should_queue) = match &peer.phase {
            Phase::Active(active) => (
                true,
                peer.caps.binary,
                self.offload.is_some()
                    && (chunks::should_offload_bytes(bytes.len())
                        || !active.pending_inbound.is_empty()
                        || active.inbound_decoding
                        || matches!(active.crypto, PeerCryptoState::Busy)),
            ),
            _ => (false, false, false),
        };
        if !is_active || !binary_enabled {
            self.remove_peer(st, &conn);
            st.notify("remote");
            return Ok(None);
        }
        if should_queue {
            let pushed = self
                .peers
                .get_mut(&conn)
                .is_some_and(|peer| match &mut peer.phase {
                    Phase::Active(active) => {
                        active.push_pending_inbound(QueuedInbound::Binary { bytes, at })
                    }
                    _ => false,
                });
            if !pushed {
                self.remove_peer(st, &conn);
                st.notify("remote");
                return Ok(None);
            }
            let rpcs = self.pump_peer_crypto(st, &conn, self.relay_backpressured);
            return Ok(self.take_first_or_queue_rpcs(rpcs));
        }

        let policy = if self.offload.is_some() {
            AssembledDecodePolicy::DeferLarge
        } else {
            AssembledDecodePolicy::Inline
        };
        let (stage1, caps, bidir, transcript) = {
            let Some(peer) = self.peers.get_mut(&conn) else {
                return Ok(None);
            };
            let caps = peer.caps;
            let bidir = peer.bidir;
            let Phase::Active(active) = &mut peer.phase else {
                return Ok(None);
            };
            let transcript = active.identity.transcript;
            let PeerCryptoState::Idle(crypto) = &mut active.crypto else {
                return Ok(None);
            };
            let stage1 = (|| -> Result<HostInboundStage1> {
                let plaintext = crypto.channel.open_binary_frame(&conn, &bytes)?;
                match chunks::receive_binary_stage1(
                    &mut crypto.receiver,
                    &plaintext,
                    caps,
                    at,
                    policy,
                )? {
                    BinaryInboundStage1::None => Ok(HostInboundStage1::None),
                    BinaryInboundStage1::Decoded(BinaryPayload::Json(v)) => {
                        Ok(HostInboundStage1::Decoded(HostDecodedInbound::Json(v)))
                    }
                    BinaryInboundStage1::Decoded(BinaryPayload::RpcRequest {
                        id,
                        meta,
                        payload,
                    }) => Ok(HostInboundStage1::Decoded(
                        HostDecodedInbound::BinaryRpcRequest { id, meta, payload },
                    )),
                    BinaryInboundStage1::Decoded(BinaryPayload::RpcResponse { id, payload }) => {
                        ensure!(bidir, "无效业务请求");
                        Ok(HostInboundStage1::Decoded(
                            HostDecodedInbound::BinaryRpcResponse { id, payload },
                        ))
                    }
                    BinaryInboundStage1::NeedsDecode(assembled) => {
                        Ok(HostInboundStage1::NeedsBinaryDecode(assembled))
                    }
                }
            })();
            (stage1, caps, bidir, transcript)
        };
        let rpcs = self.apply_host_inbound_stage1(
            st,
            &conn,
            transcript,
            caps,
            bidir,
            at,
            stage1,
            PostDecodePump::Pump {
                relay_backpressured: self.relay_backpressured,
            },
        );
        Ok(self.take_first_or_queue_rpcs(rpcs))
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_json_message(
        out: &mut Vec<Outbound>,
        mut offload: Option<&mut OffloadChannel>,
        mutual_peer_updated: &mut bool,
        bidir_events: &mut Vec<BidirLifecycleEvent>,
        st: &State,
        conn: &str,
        peer: &mut Peer,
        mut msg: Value,
        at: Instant,
        needs_pump: &mut bool,
    ) -> Result<Option<Rpc>> {
        let caps = peer.caps;
        match msg.get("kind").and_then(Value::as_str) {
            Some("presence") => {
                let active = msg["active"].as_bool().context("无效设备状态")?;
                if active {
                    peer.foreground = Some(at);
                    peer.background = false;
                    let deferred = std::mem::take(&mut peer.deferred_topics);
                    if let Phase::Active(active_peer) = &mut peer.phase {
                        for topic in deferred {
                            if crate::remote_storage::visible_topic(
                                st,
                                &Device {
                                    id: &active_peer.identity.device_id,
                                    public_key: &active_peer.identity.public_key,
                                },
                                &topic,
                            )? {
                                push_active_json(
                                    out,
                                    offload.as_deref_mut(),
                                    conn,
                                    caps,
                                    active_peer,
                                    &json!({"kind": "event", "topic": topic}),
                                    None,
                                    needs_pump,
                                )?;
                            }
                        }
                    }
                } else {
                    peer.foreground = None;
                    peer.background = true;
                }
                return Ok(None);
            }
            Some("notice_ack") => {
                msg["id"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 128)
                    .context("无效通知回执 ID")?;
                msg["handled"].as_bool().context("无效通知回执状态")?;
                return Ok(None);
            }
            Some("path_switch") => {
                return Ok(None);
            }
            Some("peer_intro_ack") => {
                let intro_peer_pc = msg
                    .get("peer_pc")
                    .or_else(|| msg.get("peerPc"))
                    .and_then(Value::as_str)
                    .filter(|s| valid_id(s))
                    .context("无效节点引荐回执")?;
                if let Phase::Active(active_peer) = &peer.phase {
                    let target_pc_id = active_peer.identity.device_id.as_str();
                    let _ = st.write_silent(|db| {
                        db.execute(
                            "DELETE FROM pending_outbound_intros
                             WHERE target_pc_id=? AND intro_peer_pc=?",
                            params![target_pc_id, intro_peer_pc],
                        )?;
                        Ok(())
                    });
                }
                return Ok(None);
            }
            Some("peer_sync") => {
                if let Some(info) = ClientPeerInfo::from_proof(&msg)
                    && let Phase::Active(active_peer) = &peer.phase
                {
                    let dev_id = active_peer.identity.device_id.as_str();
                    let dev_pk = active_peer.identity.public_key.as_str();
                    let updated = st
                        .write_silent(|db| {
                            let grant = remote_storage::authorize_grant(
                                db,
                                &Device {
                                    id: dev_id,
                                    public_key: dev_pk,
                                },
                            )?;
                            if grant.kind != DeviceKind::OwnerPc {
                                return Ok(false);
                            }
                            let eps_json = serde_json::to_string(&info.direct_endpoints)?;
                            let existing: Option<(String, String, String)> = db
                                .query_row(
                                    "SELECT relay_url, client_ticket, direct_endpoints
                                     FROM remote_peers WHERE pc_id=? AND host_public_key=?",
                                    params![dev_id, dev_pk],
                                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                                )
                                .optional()?;
                            if let Some((cur_relay, cur_tk, cur_eps)) = &existing {
                                let same_eps = cur_eps == &eps_json;
                                let same_relay =
                                    info.relay_url.is_empty() || cur_relay == &info.relay_url;
                                let same_tk =
                                    info.client_ticket.is_empty() || cur_tk == &info.client_ticket;
                                if same_eps && same_relay && same_tk {
                                    return Ok(false);
                                }
                            }
                            let time = now();
                            let changed = db.execute(
                                "INSERT INTO remote_peers(
                                    pc_id, name, host_public_key, relay_url, client_ticket,
                                    direct_endpoints, role, created_at, last_seen_at
                                 ) VALUES(?,?,?,?,?,?,'owner',?,?)
                                 ON CONFLICT(pc_id) DO UPDATE SET
                                    direct_endpoints=excluded.direct_endpoints,
                                    relay_url=CASE WHEN excluded.relay_url!='' THEN excluded.relay_url ELSE remote_peers.relay_url END,
                                    client_ticket=CASE WHEN excluded.client_ticket!='' THEN excluded.client_ticket ELSE remote_peers.client_ticket END,
                                    last_seen_at=excluded.last_seen_at
                                 WHERE remote_peers.host_public_key=excluded.host_public_key",
                                params![
                                    dev_id,
                                    grant.name,
                                    dev_pk,
                                    info.relay_url,
                                    info.client_ticket,
                                    eps_json,
                                    time,
                                    time,
                                ],
                            )?;
                            Ok(changed > 0)
                        })
                        .unwrap_or(false);
                    if updated {
                        *mutual_peer_updated = true;
                        st.notify("remote");
                    }
                }
                if let Some(jobs_u64) = msg.get("active_jobs").and_then(Value::as_u64)
                    && let Phase::Active(active_peer) = &peer.phase
                {
                    let allow_jobs = peer.bidir
                        || remote_storage::authorize_grant_cached(
                            st,
                            &Device {
                                id: &active_peer.identity.device_id,
                                public_key: &active_peer.identity.public_key,
                            },
                        )
                        .is_ok_and(|grant| grant.kind == DeviceKind::OwnerPc);
                    if allow_jobs {
                        let jobs = usize::try_from(jobs_u64).unwrap_or(usize::MAX);
                        if peer.active_jobs != jobs {
                            peer.active_jobs = jobs;
                            if peer.bidir {
                                bidir_events.push(BidirLifecycleEvent::ActiveJobsUpdated {
                                    peer_id: active_peer.identity.device_id.clone(),
                                    conn: conn.to_owned(),
                                    active_jobs: jobs,
                                });
                            }
                        }
                    }
                }
                return Ok(None);
            }
            Some("event") if peer.bidir => {
                if let Some(topic) = msg["topic"].as_str().filter(|t| !t.is_empty())
                    && let Phase::Active(active_peer) = &peer.phase
                {
                    st.notify(&format!("peer:{}:{topic}", active_peer.identity.device_id));
                }
                return Ok(None);
            }
            Some("notice") if peer.bidir => {
                if let Phase::Active(active_peer) = &mut peer.phase {
                    let peer_id = active_peer.identity.device_id.clone();
                    if let Some(nid) = msg["id"].as_str().filter(|s| !s.is_empty()) {
                        let ack = json!({"kind": "notice_ack", "id": nid, "handled": true});
                        let _ = push_active_json(
                            out,
                            offload.as_deref_mut(),
                            conn,
                            caps,
                            active_peer,
                            &ack,
                            None,
                            needs_pump,
                        );
                    }
                    st.notify(&format!("peer:{peer_id}:attention"));
                }
                return Ok(None);
            }
            Some("terminal") if peer.bidir => {
                if let Phase::Active(active_peer) = &peer.phase
                    && let Some(raw_event) = msg.get("event")
                    && let Ok(event) = serde_json::from_value::<TerminalEvent>(raw_event.clone())
                {
                    let _ = st
                        .terminal_events
                        .send(event.with_peer_id(Some(active_peer.identity.device_id.clone())));
                }
                return Ok(None);
            }
            Some("stream") if peer.bidir => {
                if let Phase::Active(active_peer) = &peer.phase
                    && let Some(raw_event) = msg.get_mut("event").map(Value::take)
                    && let Ok(event) = serde_json::from_value::<StreamEvent>(raw_event)
                    && !event.root().is_empty()
                    && !event.requirement().is_empty()
                {
                    let _ = st
                        .stream_events
                        .send(event.with_peer_id(Some(active_peer.identity.device_id.clone())));
                }
                return Ok(None);
            }
            Some("direct_endpoints") if peer.bidir => {
                let urls: Vec<String> = msg["endpoints"]
                    .as_array()
                    .map(|arr| {
                        let mut deduped = Vec::new();
                        for ep in arr.iter().filter_map(|item| {
                            item.as_str()
                                .or_else(|| item.get("url").and_then(Value::as_str))
                        }) {
                            if validate_direct_ws_url(ep).is_ok()
                                && !deduped.iter().any(|existing| existing == ep)
                            {
                                deduped.push(ep.to_owned());
                                if deduped.len() >= MAX_PEER_DIRECT_ENDPOINTS {
                                    break;
                                }
                            }
                        }
                        deduped
                    })
                    .unwrap_or_default();
                if !urls.is_empty()
                    && let Phase::Active(active_peer) = &peer.phase
                    && let Ok(eps_json) = serde_json::to_string(&urls)
                {
                    let dev_id = active_peer.identity.device_id.as_str();
                    let dev_pk = active_peer.identity.public_key.as_str();
                    let updated = st
                        .write_silent(|db| {
                            let changed = db.execute(
                                "UPDATE remote_peers SET direct_endpoints=?, last_seen_at=?
                                 WHERE pc_id=? AND host_public_key=? AND direct_endpoints!=?",
                                params![eps_json, now(), dev_id, dev_pk, eps_json],
                            )?;
                            Ok(changed > 0)
                        })
                        .unwrap_or(false);
                    if updated {
                        *mutual_peer_updated = true;
                        st.notify("remote");
                    }
                }
                return Ok(None);
            }
            Some("peer_intro") if peer.bidir => {
                if let Phase::Active(active_peer) = &mut peer.phase
                    && let Ok(intro) =
                        serde_json::from_value::<PeerIntroduction>(msg["introduction"].clone())
                    && intro.introducer_pc == active_peer.identity.device_id
                    && verify_peer_introduction(&active_peer.identity.public_key, &intro).is_ok()
                {
                    let intro_peer_pc = intro.peer_pc.clone();
                    let saved = st
                        .write_silent(|db| {
                            let local_pc: Option<String> = db
                                .query_row("SELECT pc FROM remote_config WHERE id=1", [], |r| {
                                    r.get(0)
                                })
                                .optional()?;
                            if local_pc.as_deref() == Some(intro.peer_pc.as_str()) {
                                return Ok(false);
                            }
                            let already_paired: bool = db.query_row(
                                "SELECT EXISTS(SELECT 1 FROM remote_peers WHERE pc_id=?)",
                                [&intro.peer_pc],
                                |r| r.get(0),
                            )?;
                            if already_paired {
                                db.execute(
                                    "DELETE FROM pending_peer_intros WHERE peer_pc=?",
                                    [&intro.peer_pc],
                                )?;
                                return Ok(false);
                            }
                            let payload = serde_json::to_string(&intro)?;
                            let issued_at = i64::try_from(intro.issued_at).unwrap_or(0);
                            db.execute(
                                "INSERT INTO pending_peer_intros(peer_pc, introducer_pc, payload, issued_at)
                                 VALUES(?,?,?,?)
                                 ON CONFLICT(peer_pc) DO UPDATE SET
                                    introducer_pc=excluded.introducer_pc,
                                    payload=excluded.payload,
                                    issued_at=excluded.issued_at",
                                params![intro.peer_pc, intro.introducer_pc, payload, issued_at],
                            )?;
                            Ok(true)
                        })
                        .unwrap_or(false);
                    let ack = json!({
                        "kind": "peer_intro_ack",
                        "peer_pc": intro_peer_pc,
                    });
                    let _ = push_active_json(
                        out,
                        offload.as_deref_mut(),
                        conn,
                        caps,
                        active_peer,
                        &ack,
                        None,
                        needs_pump,
                    );
                    if saved {
                        *mutual_peer_updated = true;
                        st.notify("remote");
                    }
                }
                return Ok(None);
            }
            None | Some("rpc") => {
                if peer.bidir
                    && msg.get("route").is_none()
                    && (msg.get("result").is_some() || msg.get("error").is_some())
                {
                    if let Some(id_str) = msg.get("id").and_then(Value::as_str)
                        && let Phase::Active(active_peer) = &mut peer.phase
                        && let Some(reply) = active_peer.pending_reverse_calls.remove(id_str)
                    {
                        if let Some(err) = msg.get("error").and_then(Value::as_str) {
                            let _ = reply.send(Err(anyhow!("{err}")));
                        } else {
                            let val = msg
                                .get_mut("result")
                                .map(Value::take)
                                .unwrap_or(Value::Null);
                            let _ = reply.send(Ok(ReverseReply::Json(val)));
                        }
                    }
                    return Ok(None);
                }
            }
            _ => bail!("无效业务请求"),
        }
        ensure!(
            msg["id"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 128)
                || msg["id"].is_u64(),
            "无效请求 ID"
        );
        let Phase::Active(active_peer) = &peer.phase else {
            bail!("连接尚未激活");
        };
        Ok(Some(Rpc {
            conn: conn.into(),
            transcript: active_peer.identity.transcript,
            device: active_peer.identity.device_id.clone(),
            key: active_peer.identity.public_key.clone(),
            route: field(&msg, "route")?.to_owned(),
            id: msg["id"].take(),
            body: msg["body"].take(),
            binary_payload: None,
        }))
    }

    fn advance(
        &mut self,
        st: &State,
        cfg: &Config,
        conn: &str,
        peer: &mut Peer,
        kind: &str,
        data: &Value,
    ) -> Result<Option<Rpc>> {
        let at = Instant::now();
        ensure!(
            matches!(peer.phase, Phase::Active(..)) || at < peer.deadline,
            "握手已过期"
        );
        let phase = std::mem::replace(&mut peer.phase, Phase::Hello);
        peer.phase = match phase {
            Phase::Hello => {
                ensure!(
                    kind == "handshake" && data["kind"] == "hello" && data["v"].as_u64() == Some(1),
                    "需要 hello"
                );
                let token = field(data, "invite")?;
                let mode = field(data, "mode")?;
                if self.lan_pair_conns.contains(conn) {
                    ensure!(mode == "pair", "局域网免邀请通道仅允许配对握手");
                }
                let matched_invite = self
                    .invite
                    .as_ref()
                    .is_some_and(|i| i.token == token && at < i.expires);
                if mode == "pair" {
                    ensure!(
                        matched_invite || self.lan_pair_conns.contains(conn),
                        "邀请无效"
                    );
                    ensure!(!self.peers.values().any(|p| p.pairing), "已有配对请求");
                } else {
                    ensure!(mode == "auth" && token.is_empty(), "无效握手模式");
                }
                let (opening, ack) = Opening::start(
                    &cfg.identity,
                    &cfg.pc,
                    conn,
                    data,
                    StaticSecret::from(random::<32>()?),
                )?;
                if mode == "pair" {
                    if matched_invite {
                        let invite = self.invite.take().expect("validated invite");
                        peer.deadline = invite.expires;
                        if invite.registered {
                            self.pair_registry.unregister(&invite.token);
                        }
                        self.tickets.set_invite_ticket(None);
                    } else {
                        peer.deadline =
                            at + Duration::from_secs(avaloon_protocol::PAIR_TTL_SECONDS);
                    }
                    peer.pairing = true;
                    st.notify("remote");
                }
                self.push_text(json!({"kind":"handshake","conn":conn,"data":ack}));
                Phase::Opening(opening)
            }
            Phase::Opening(opening) => {
                ensure!(
                    kind == "handshake" && data["kind"] == "hello_open",
                    "需要 hello_open"
                );
                Phase::Proof(opening.open(data)?)
            }
            Phase::Proof(mut ch) => {
                ensure!(kind == "frame", "需要加密持钥证明");
                let bytes = ch.decrypt(data.as_str().context("需要密文")?)?;
                let proof_json: Value = serde_json::from_slice(&bytes)?;
                let (name, client_caps, peer_caps) = ch.proof_with_peer_caps(&proof_json)?;
                peer.peer_v2 = peer_caps.multipath || peer_caps.peer_v2;
                peer.bidir_requested = peer_caps.bidir;
                peer.client_peer_info = ClientPeerInfo::from_proof(&proof_json);
                let mut host_caps = TransportCaps::all();
                host_caps.binary = peer.transport_binary;
                peer.caps = intersect_caps(host_caps, client_caps);
                st.notify("remote");
                if peer.pairing {
                    self.push_text(ch.encrypt_frame(conn, br#"{"kind":"pair_pending"}"#)?);
                    Phase::Pending(ch, name)
                } else {
                    let (kind, device_ticket, ticket_upgraded) = match st.write_silent(|db| {
                        let kind = remote_storage::authorize_handshake(db, ch.id(), ch.pk())?;
                        let current_ticket: String = db.query_row(
                            "SELECT client_ticket FROM remote_devices WHERE id=? AND public_key=?",
                            params![ch.id(), ch.pk()],
                            |r| r.get(0),
                        )?;
                        if decode::<32>(&current_ticket).is_ok() {
                            Ok((kind, current_ticket, false))
                        } else {
                            let generated = avaloon_protocol::random_hex(32)?;
                            db.execute(
                                "UPDATE remote_devices SET client_ticket=? WHERE id=? AND public_key=?",
                                params![generated, ch.id(), ch.pk()],
                            )?;
                            Ok((kind, generated, true))
                        }
                    }) {
                        Ok(tuple) => tuple,
                        Err(err) => {
                            if self.direct_conns.contains(conn) {
                                self.push_text(ch.encrypt_frame(conn, br#"{"kind":"auth_end"}"#)?);
                            }
                            return Err(err);
                        }
                    };
                    if ticket_upgraded {
                        let _ = self.tickets.refresh_devices(st);
                    }
                    peer.bidir = kind == DeviceKind::OwnerPc && peer.bidir_requested;
                    let mut ok = json!({
                        "kind": "auth_ok",
                        "caps": peer.negotiated_cap_names(),
                    });
                    if peer.uses_mobile_routes(kind) {
                        self.add_mobile_routes(cfg, &device_ticket, &mut ok);
                    } else {
                        ok["client_ticket"] = json!(&device_ticket);
                        if peer.peer_v2 && !self.direct_endpoints.is_empty() {
                            ok["direct_endpoints"] = json!(&self.direct_endpoints);
                        }
                    }
                    self.push_text(ch.encrypt_frame(conn, &serde_json::to_vec(&ok)?)?);
                    let mut active = ActivePeer::new(ch);
                    if peer.bidir {
                        let mut needs_pump = false;
                        let _ = push_active_json(
                            &mut self.out,
                            self.offload.as_mut(),
                            conn,
                            peer.caps,
                            &mut active,
                            &json!({"kind": "peer_sync", "active_jobs": st.active()}),
                            None,
                            &mut needs_pump,
                        );
                        self.bidir_events.push(BidirLifecycleEvent::Activated {
                            peer_id: active.identity.device_id.clone(),
                            conn: conn.to_owned(),
                            transcript: active.identity.transcript,
                            active_jobs: peer.active_jobs,
                        });
                    }
                    if kind == DeviceKind::OwnerPc
                        && peer.peer_v2
                        && let Ok(pending_intros) =
                            build_pending_outbound_intros(st, cfg, &active.identity.device_id)
                    {
                        for intro in pending_intros {
                            let intro_msg = json!({
                                "kind": "peer_intro",
                                "introduction": intro,
                            });
                            let mut needs_pump = false;
                            let _ = push_active_json(
                                &mut self.out,
                                self.offload.as_mut(),
                                conn,
                                peer.caps,
                                &mut active,
                                &intro_msg,
                                None,
                                &mut needs_pump,
                            );
                        }
                    }
                    Phase::Active(active)
                }
            }
            Phase::Pending(..) => bail!("等待 PC 确认"),
            Phase::Active(..) => bail!("连接已激活"),
        };
        Ok(None)
    }

    pub(super) fn send_reverse_call(&mut self, st: &State, call: ReverseCall) {
        let (conn, transcript, id) = match &call {
            ReverseCall::Json {
                conn,
                transcript,
                id,
                ..
            }
            | ReverseCall::BinaryUpload {
                conn,
                transcript,
                id,
                ..
            } => (conn.clone(), *transcript, id.clone()),
        };
        let Some(caps) = self.peers.get(&conn).and_then(|peer| match &peer.phase {
            Phase::Active(active) if peer.bidir && active.identity.transcript == transcript => {
                Some(peer.caps)
            }
            _ => None,
        }) else {
            match call {
                ReverseCall::Json { reply, .. } | ReverseCall::BinaryUpload { reply, .. } => {
                    let _ = reply.send(Err(anyhow!("远端 PC 当前离线")));
                }
            }
            return;
        };

        let (priority, encoded_or_offload) = match call {
            ReverseCall::Json {
                id,
                route,
                body,
                priority,
                reply,
                ..
            } => {
                let prio = if priority == PriorityClass::P0Control {
                    PriorityClass::P0Control
                } else {
                    let probe = match body.get("action").and_then(Value::as_str) {
                        Some(action) => json!({ "route": &route, "body": { "action": action } }),
                        None => json!({ "route": &route }),
                    };
                    classify_json_priority(&probe)
                };
                if let Some(Peer {
                    phase: Phase::Active(active),
                    ..
                }) = self.peers.get_mut(&conn)
                {
                    active.pending_reverse_calls.insert(id.clone(), reply);
                }
                if self.offload.is_some() && chunks::is_large_json(&body) {
                    let conn_owned = conn.clone();
                    let conn_err = conn.clone();
                    let id_owned = id.clone();
                    let id_err = id;
                    let offload = self.offload.as_mut().expect("offload enabled");
                    offload.spawn_blocking_done(
                        move || {
                            let rpc = json!({
                                "kind": "rpc",
                                "id": &id_owned,
                                "route": &route,
                                "body": body,
                            });
                            OffloadDoneKind::OutboundReverseCallEncoded {
                                conn: conn_owned,
                                transcript,
                                id: id_owned,
                                priority: prio,
                                result: chunks::encode_json_outbound(&rpc, caps),
                            }
                        },
                        move |err| OffloadDoneKind::OutboundReverseCallEncoded {
                            conn: conn_err,
                            transcript,
                            id: id_err,
                            priority: prio,
                            result: Err(err),
                        },
                    );
                    return;
                }
                let rpc = json!({
                    "kind": "rpc",
                    "id": &id,
                    "route": &route,
                    "body": body,
                });
                (prio, chunks::encode_json_outbound(&rpc, caps))
            }
            ReverseCall::BinaryUpload {
                id,
                route,
                meta,
                bytes,
                reply,
                ..
            } => {
                if let Some(Peer {
                    phase: Phase::Active(active),
                    ..
                }) = self.peers.get_mut(&conn)
                {
                    active.pending_reverse_calls.insert(id.clone(), reply);
                }
                if self.offload.is_some()
                    && (chunks::should_offload_bytes(bytes.len()) || chunks::is_large_json(&meta))
                {
                    let conn_owned = conn.clone();
                    let conn_err = conn.clone();
                    let id_owned = id.clone();
                    let id_err = id;
                    let offload = self.offload.as_mut().expect("offload enabled");
                    offload.spawn_blocking_done(
                        move || OffloadDoneKind::OutboundReverseCallEncoded {
                            conn: conn_owned,
                            transcript,
                            id: id_owned.clone(),
                            priority: PriorityClass::P1Interactive,
                            result: chunks::encode_client_binary_upload_outbound(
                                &id_owned, &route, &meta, &bytes, caps,
                            ),
                        },
                        move |err| OffloadDoneKind::OutboundReverseCallEncoded {
                            conn: conn_err,
                            transcript,
                            id: id_err,
                            priority: PriorityClass::P1Interactive,
                            result: Err(err),
                        },
                    );
                    return;
                }
                (
                    PriorityClass::P1Interactive,
                    chunks::encode_client_binary_upload_outbound(&id, &route, &meta, &bytes, caps),
                )
            }
        };

        let encoded = match encoded_or_offload {
            Ok(encoded) => encoded,
            Err(err) => {
                if let Some(Peer {
                    phase: Phase::Active(active),
                    ..
                }) = self.peers.get_mut(&conn)
                    && let Some(reply) = active.pending_reverse_calls.remove(&id)
                {
                    let _ = reply.send(Err(err));
                }
                return;
            }
        };

        if self.offload.is_none() {
            let encrypt_res = (|| -> Result<()> {
                let Some(Peer {
                    phase: Phase::Active(active),
                    ..
                }) = self.peers.get_mut(&conn)
                else {
                    bail!("连接已关闭");
                };
                let PeerCryptoState::Idle(crypto) = &mut active.crypto else {
                    bail!("加密通道忙");
                };
                match encoded {
                    EncodedOutbound::Single(single) => {
                        self.out.push(chunks::encrypt_host_single(
                            &mut crypto.channel,
                            &conn,
                            &single,
                            HostTextFormat::Value,
                        )?);
                    }
                    EncodedOutbound::Stream(mut stream) => {
                        while let Some(frame) = stream.next_host_frame(
                            &mut crypto.channel,
                            &conn,
                            HostTextFormat::Value,
                        )? {
                            self.out.push(frame);
                        }
                    }
                }
                Ok(())
            })();
            if encrypt_res.is_err() {
                self.remove_peer(st, &conn);
                st.notify("remote");
            }
            return;
        }

        let mut needs_pump = false;
        let inline_err = {
            let Some(Peer {
                phase: Phase::Active(active),
                ..
            }) = self.peers.get_mut(&conn)
            else {
                return;
            };
            if let EncodedOutbound::Single(single) = &encoded
                && !single.is_large()
                && active.outbound.is_empty()
                && let PeerCryptoState::Idle(crypto) = &mut active.crypto
            {
                match chunks::encrypt_host_single(
                    &mut crypto.channel,
                    &conn,
                    single,
                    HostTextFormat::Value,
                ) {
                    Ok(frame) => {
                        self.out.push(frame);
                        false
                    }
                    Err(_) => true,
                }
            } else {
                active.outbound.push_encoded(priority, encoded);
                if matches!(active.crypto, PeerCryptoState::Idle(_)) {
                    needs_pump = true;
                }
                false
            }
        };
        if inline_err {
            self.remove_peer(st, &conn);
            st.notify("remote");
        } else if needs_pump {
            let rpcs = self.pump_peer_crypto(st, &conn, self.relay_backpressured);
            self.ready_rpcs.extend(rpcs);
        }
    }

    pub(super) fn sync_active_jobs(&mut self, st: &State, active_jobs: usize) {
        let payload = json!({
            "kind": "peer_sync",
            "active_jobs": active_jobs,
        });
        self.retain_peers(st, |out, offload, conn, peer, needs_pump| {
            let caps = peer.caps;
            let is_owner_target = peer.bidir
                || (peer.peer_v2
                    && matches!(&peer.phase, Phase::Active(active)
                        if remote_storage::authorize_grant_cached(
                            st,
                            &Device {
                                id: &active.identity.device_id,
                                public_key: &active.identity.public_key,
                            },
                        )
                        .is_ok_and(|grant| grant.kind == DeviceKind::OwnerPc)));
            if is_owner_target
                && let Phase::Active(active) = &mut peer.phase
            {
                push_active_json(
                    out, offload, conn, caps, active, &payload, None, needs_pump,
                )?;
            }
            Ok(())
        });
    }

    pub(super) fn reply(
        &mut self,
        st: &State,
        conn: &str,
        t: [u8; 32],
        id: Value,
        result: Result<remote_storage::Response>,
    ) -> Result<()> {
        let Some(caps) = self.peers.get(conn).and_then(|peer| match &peer.phase {
            Phase::Active(active) if active.identity.transcript == t => Some(peer.caps),
            _ => None,
        }) else {
            return Ok(());
        };

        if let Some(offload) = &mut self.offload {
            let needs_encode_offload = match &result {
                Ok(remote_storage::Response::Binary(bytes)) => {
                    chunks::should_offload_bytes(bytes.len())
                }
                Ok(remote_storage::Response::Json(value)) => chunks::is_large_json(value),
                Err(_) => false,
            };
            if needs_encode_offload {
                let conn_owned = conn.to_owned();
                let conn_err = conn.to_owned();
                offload.spawn_blocking_done(
                    move || OffloadDoneKind::OutboundReplyEncoded {
                        conn: conn_owned,
                        transcript: t,
                        result: chunks::encode_host_reply_outbound(id, result, caps),
                    },
                    move |err| OffloadDoneKind::OutboundReplyEncoded {
                        conn: conn_err,
                        transcript: t,
                        result: Err(err),
                    },
                );
                return Ok(());
            }

            let Ok(encoded) = chunks::encode_host_reply_outbound(id, result, caps) else {
                self.remove_peer(st, conn);
                st.notify("remote");
                return Ok(());
            };
            let mut needs_pump = false;
            let inline_err = {
                let Some(Peer {
                    phase: Phase::Active(active),
                    ..
                }) = self.peers.get_mut(conn)
                else {
                    return Ok(());
                };
                if let EncodedOutbound::Single(single) = &encoded
                    && !single.is_large()
                    && active.outbound.is_empty()
                    && let PeerCryptoState::Idle(crypto) = &mut active.crypto
                {
                    match chunks::encrypt_host_single(
                        &mut crypto.channel,
                        conn,
                        single,
                        HostTextFormat::Value,
                    ) {
                        Ok(frame) => {
                            self.out.push(frame);
                            false
                        }
                        Err(_) => true,
                    }
                } else {
                    active
                        .outbound
                        .push_encoded(PriorityClass::P1Interactive, encoded);
                    if matches!(active.crypto, PeerCryptoState::Idle(_)) {
                        needs_pump = true;
                    }
                    false
                }
            };
            if inline_err {
                self.remove_peer(st, conn);
                st.notify("remote");
            } else if needs_pump {
                let rpcs = self.pump_peer_crypto(st, conn, self.relay_backpressured);
                self.ready_rpcs.extend(rpcs);
            }
            return Ok(());
        }

        if let Some(Peer {
            phase: Phase::Active(active),
            caps,
            ..
        }) = self.peers.get_mut(conn)
            && active.identity.transcript == t
            && let PeerCryptoState::Idle(crypto) = &mut active.crypto
        {
            let ch = &mut crypto.channel;
            let caps = *caps;
            let reply = match result {
                Ok(remote_storage::Response::Binary(bytes)) => {
                    if caps.binary
                        && let Some(id_str) = id.as_str()
                    {
                        match chunks::binary_rpc_frames(ch, conn, id_str, &bytes) {
                            Ok(frames) => {
                                self.out.extend(frames.into_iter().map(Outbound::Binary));
                                return Ok(());
                            }
                            Err(e) => json!({"id": id, "error": e.to_string()}),
                        }
                    } else {
                        json!({"id": id, "result": avaloon_protocol::base64_encode(&bytes)})
                    }
                }
                Ok(remote_storage::Response::Json(value)) => json!({"id": id, "result": value}),
                Err(e) => json!({"id": id, "error": e.to_string()}),
            };
            if let Err(e) = push_json(&mut self.out, ch, conn, caps, &reply) {
                let err = json!({"id": id, "error": e.to_string()});
                if push_json(&mut self.out, ch, conn, caps, &err).is_err() {
                    self.remove_peer(st, conn);
                    st.notify("remote");
                }
            }
        }
        Ok(())
    }

    pub(super) fn event(&mut self, st: &State, topic: &str) -> Result<()> {
        if topic == "remote" || topic.starts_with("peer:") {
            return Ok(());
        }
        let event_msg = json!({"kind": "event", "topic": topic});
        self.retain_peers(st, |out, offload, conn, peer, needs_pump| {
            let caps = peer.caps;
            if let Phase::Active(active) = &mut peer.phase
                && crate::remote_storage::visible_topic(
                    st,
                    &Device {
                        id: &active.identity.device_id,
                        public_key: &active.identity.public_key,
                    },
                    topic,
                )?
            {
                if peer.background {
                    defer_topic(&mut peer.deferred_topics, topic);
                } else {
                    push_active_json(
                        out, offload, conn, caps, active, &event_msg, None, needs_pump,
                    )?;
                }
            }
            Ok(())
        });
        Ok(())
    }

    pub(super) fn terminal_event(&mut self, st: &State, event: &TerminalEvent) -> Result<()> {
        if event.peer_id().is_some() {
            return Ok(());
        }
        let root = event.root();
        let targets = match event {
            TerminalEvent::Closed {
                attached_connections,
                ..
            } => attached_connections,
            _ => &st.terminals.attached_connections(root),
        };
        if targets.is_empty() {
            return Ok(());
        }
        self.push_terminal_event_to_targets(st, root, targets, event)
    }

    pub(super) fn terminal_lagged(&mut self, st: &State) -> Result<()> {
        for snap in st.terminals.attached_sessions_snapshot() {
            if snap.connections.is_empty() {
                continue;
            }
            let event = TerminalEvent::Resync {
                root: snap.root.clone(),
                generation: snap.generation,
                peer_id: None,
            };
            self.push_terminal_event_to_targets(st, &snap.root, &snap.connections, &event)?;
        }
        Ok(())
    }

    fn push_terminal_event_to_targets(
        &mut self,
        st: &State,
        _root: &str,
        targets: &[String],
        event: &TerminalEvent,
    ) -> Result<()> {
        let payload = json!({
            "kind": "terminal",
            "event": event,
        });
        let (shared_large, inline_payload) =
            if self.offload.is_some() && chunks::is_large_json(&payload) {
                (Some(Arc::new(payload)), None)
            } else {
                (None, Some(payload))
            };
        let payload_ref = shared_large
            .as_deref()
            .or(inline_payload.as_ref())
            .expect("terminal payload present");
        self.retain_peers(st, |out, offload, conn, peer, needs_pump| {
            if peer.background
                || targets
                    .binary_search_by(|id| id.as_str().cmp(conn))
                    .is_err()
            {
                return Ok(());
            }
            let caps = peer.caps;
            if let Phase::Active(active) = &mut peer.phase {
                let grant = remote_storage::authorize_grant_cached(
                    st,
                    &Device {
                        id: &active.identity.device_id,
                        public_key: &active.identity.public_key,
                    },
                )?;
                let allowed = matches!(grant.kind, DeviceKind::Mobile | DeviceKind::OwnerPc);
                if allowed {
                    push_active_json(
                        out,
                        offload,
                        conn,
                        caps,
                        active,
                        payload_ref,
                        shared_large.as_ref(),
                        needs_pump,
                    )?;
                }
            }
            Ok(())
        });
        Ok(())
    }

    pub(super) fn stream_event(&mut self, st: &State, event: &StreamEvent) -> Result<()> {
        if event.peer_id().is_some() {
            return Ok(());
        }
        self.push_stream_event(st, event)
    }

    pub(super) fn stream_lagged(&mut self, st: &State) -> Result<()> {
        let event = StreamEvent::lag_clear();
        self.push_stream_event(st, &event)
    }

    fn push_stream_event(&mut self, st: &State, event: &StreamEvent) -> Result<()> {
        if !self
            .peers
            .values()
            .any(|peer| !peer.background && matches!(peer.phase, Phase::Active(..)))
        {
            return Ok(());
        }
        let payload = json!({
            "kind": "stream",
            "event": event,
        });
        let (shared_large, inline_payload) =
            if self.offload.is_some() && chunks::is_large_json(&payload) {
                (Some(Arc::new(payload)), None)
            } else {
                (None, Some(payload))
            };
        let payload_ref = shared_large
            .as_deref()
            .or(inline_payload.as_ref())
            .expect("stream payload present");
        let root = event.root();
        self.retain_peers(st, |out, offload, conn, peer, needs_pump| {
            if peer.background {
                return Ok(());
            }
            let caps = peer.caps;
            if let Phase::Active(active) = &mut peer.phase
                && remote_storage::visible_topic(
                    st,
                    &Device {
                        id: &active.identity.device_id,
                        public_key: &active.identity.public_key,
                    },
                    root,
                )?
            {
                push_active_json(
                    out,
                    offload,
                    conn,
                    caps,
                    active,
                    payload_ref,
                    shared_large.as_ref(),
                    needs_pump,
                )?;
            }
            Ok(())
        });
        Ok(())
    }

    pub(super) fn notice(&mut self, st: &State, pc: &str, notice: RepoNotice) -> usize {
        if !self.accepting() {
            return 0;
        }
        let next_id = self.next_notice_id.wrapping_add(1);
        let payload = json!({
            "kind": "notice",
            "id": format!("notice-{next_id}"),
            "pc": pc,
            "root": notice.root,
            "req": notice.req,
            "title": notice.title,
            "body": notice.body,
        });
        let (shared_large, inline_payload) =
            if self.offload.is_some() && chunks::is_large_json(&payload) {
                (Some(Arc::new(payload)), None)
            } else {
                (None, Some(payload))
            };
        let payload_ref = shared_large
            .as_deref()
            .or(inline_payload.as_ref())
            .expect("notice payload present");
        let mut delivered = 0;
        self.retain_peers(st, |out, offload, conn, peer, needs_pump| {
            let caps = peer.caps;
            if let Phase::Active(active) = &mut peer.phase {
                let visible = remote_storage::visible_topic(
                    st,
                    &Device {
                        id: &active.identity.device_id,
                        public_key: &active.identity.public_key,
                    },
                    &notice.root,
                )?;
                if visible && caps.notice {
                    push_active_json(
                        out,
                        offload,
                        conn,
                        caps,
                        active,
                        payload_ref,
                        shared_large.as_ref(),
                        needs_pump,
                    )?;
                    delivered += 1;
                }
            }
            Ok(())
        });
        if delivered > 0 {
            self.next_notice_id = next_id;
        }
        delivered
    }
}
