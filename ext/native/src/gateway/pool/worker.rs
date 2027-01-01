use super::super::{
    EventCoalescer, InboundRpcWork,
    chunks::{
        self, AssembledDecodePolicy, BinaryInboundStage1, EncodedOutbound, SinglePlaintext,
        TextDecodeScope, TextInboundStage1, TrackedOutboundStream,
    },
    dispatch_inbound_rpc,
    room::{
        PENDING_INBOUND_MAX_BYTES, PENDING_INBOUND_MAX_FRAMES, PENDING_INBOUND_PAUSE_BYTES,
        PENDING_INBOUND_PAUSE_FRAMES,
    },
};
use super::{rpc::decode_binary_rpc_reply, *};
use crate::{
    remote_storage::{self, Device, DeviceKind},
    repo::stream::StreamEvent,
    terminal::TerminalEvent,
};
use tokio::sync::broadcast;

const MAX_STORED_DIRECT_ENDPOINTS: usize = 8;
const DEDUP_GRACE_PERIOD: Duration = Duration::from_millis(1500);
const DEDUP_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const ACTIVE_JOBS_SYNC_MIN_INTERVAL: Duration = Duration::from_millis(350);

struct TerminalDetachGuard {
    st: Arc<State>,
    conn: String,
}

impl Drop for TerminalDetachGuard {
    fn drop(&mut self) {
        self.st.terminals.detach_connection(&self.conn);
    }
}

fn inbound_mode_for(
    inbound_bidir: &Mutex<HashMap<String, InboundBidirEntry>>,
    pc_id: &str,
) -> PeerLinkMode {
    inbound_bidir
        .lock()
        .expect("inbound bidir lock poisoned")
        .get(pc_id)
        .map_or(PeerLinkMode::Offline, |e| e.link_mode)
}

fn should_yield_outbound(
    local_pc_id: &str,
    peer_pc_id: &str,
    outbound_mode: PeerLinkMode,
    inbound_mode: PeerLinkMode,
) -> bool {
    if inbound_mode == PeerLinkMode::Offline {
        return false;
    }
    if inbound_mode.rank() > outbound_mode.rank() {
        return true;
    }
    inbound_mode.rank() == outbound_mode.rank() && local_pc_id > peer_pc_id
}

fn try_forward_call_to_inbound(
    st: &Arc<State>,
    inbound_bidir: &Mutex<HashMap<String, InboundBidirEntry>>,
    pc_id: &str,
    call: WorkerCall,
) -> std::result::Result<(), WorkerCall> {
    let entry = inbound_bidir
        .lock()
        .expect("inbound bidir lock poisoned")
        .get(pc_id)
        .cloned();
    let Some(entry) = entry else {
        return Err(call);
    };
    match call {
        WorkerCall::Json {
            id,
            route,
            body,
            priority,
            reply,
        } => {
            let st_c = Arc::clone(st);
            let is_media = route == "/attachments/media";
            tokio::spawn(async move {
                let (rev_tx, rev_rx) = oneshot::channel();
                if entry
                    .tx
                    .send(ReverseCall::Json {
                        conn: entry.conn,
                        transcript: entry.transcript,
                        id,
                        route,
                        body,
                        priority,
                        reply: rev_tx,
                    })
                    .await
                    .is_err()
                {
                    let _ = reply.send(Err(anyhow!("远端 PC 当前离线")));
                    return;
                }
                let res = match rev_rx.await {
                    Ok(Ok(ReverseReply::Json(val))) => Ok(val),
                    Ok(Ok(ReverseReply::Binary(payload))) => {
                        decode_binary_rpc_reply(&st_c, is_media, payload).await
                    }
                    Ok(Err(err)) => Err(err),
                    Err(_) => Err(anyhow!("远端 PC 连接已关闭")),
                };
                let _ = reply.send(res);
            });
            Ok(())
        }
        WorkerCall::BinaryUpload {
            id,
            route,
            meta,
            bytes,
            reply,
        } => {
            let st_c = Arc::clone(st);
            tokio::spawn(async move {
                let (rev_tx, rev_rx) = oneshot::channel();
                if entry
                    .tx
                    .send(ReverseCall::BinaryUpload {
                        conn: entry.conn,
                        transcript: entry.transcript,
                        id,
                        route,
                        meta,
                        bytes,
                        reply: rev_tx,
                    })
                    .await
                    .is_err()
                {
                    let _ = reply.send(Err(anyhow!("远端 PC 当前离线")));
                    return;
                }
                let res = match rev_rx.await {
                    Ok(Ok(ReverseReply::Json(val))) => Ok(val),
                    Ok(Ok(ReverseReply::Binary(payload))) => {
                        decode_binary_rpc_reply(&st_c, false, payload).await
                    }
                    Ok(Err(err)) => Err(err),
                    Err(_) => Err(anyhow!("远端 PC 连接已关闭")),
                };
                let _ = reply.send(res);
            });
            Ok(())
        }
        other => Err(other),
    }
}

fn forward_or_fail_in_flight_to_inbound(
    st: &Arc<State>,
    inbound_bidir: &Mutex<HashMap<String, InboundBidirEntry>>,
    pc_id: &str,
    in_flight: &mut HashMap<String, InFlightEntry>,
) {
    for (id, entry) in in_flight.drain() {
        let can_forward = !entry.sent_on_wire
            || matches!(
                &entry.payload,
                PendingRequestPayload::Json { route, body, .. } if is_replayable_route(route, body)
            );
        if !can_forward {
            let msg = match &entry.payload {
                PendingRequestPayload::Json { route, .. } if route == "/terminal/input" => {
                    "远端终端连接已断开，输入未重放 (连接切换)"
                }
                _ => "远端连接中断，写操作未自动重放 (连接切换)",
            };
            let _ = entry.reply.send(Err(anyhow!("{msg}")));
            continue;
        }
        let call = match entry.payload {
            PendingRequestPayload::Json {
                route,
                body,
                priority,
            } => WorkerCall::Json {
                id,
                route,
                body: (*body).clone(),
                priority,
                reply: entry.reply,
            },
            PendingRequestPayload::BinaryUpload { route, meta, bytes } => {
                WorkerCall::BinaryUpload {
                    id,
                    route,
                    meta: (*meta).clone(),
                    bytes: (*bytes).clone(),
                    reply: entry.reply,
                }
            }
        };
        if let Err(unhandled) = try_forward_call_to_inbound(st, inbound_bidir, pc_id, call) {
            match unhandled {
                WorkerCall::Json { reply, .. } | WorkerCall::BinaryUpload { reply, .. } => {
                    let _ = reply.send(Err(anyhow!("远端 PC 当前离线")));
                }
                _ => {}
            }
        }
    }
}

struct EstablishedClientLink {
    socket: WsSocket,
    conn: String,
    channel: Option<ClientChannel>,
    caps: TransportCaps,
    bidir: bool,
    mode: PeerLinkMode,
    endpoint: String,
    rtt_ms: u64,
    advertised_direct: Vec<String>,
    updated_ticket: Option<String>,
}

enum ConnectError {
    AuthEnd,
    HttpUnauthorized,
    Transient,
}

impl From<anyhow::Error> for ConnectError {
    fn from(_: anyhow::Error) -> Self {
        Self::Transient
    }
}

impl From<tokio_tungstenite::tungstenite::Error> for ConnectError {
    fn from(_: tokio_tungstenite::tungstenite::Error) -> Self {
        Self::Transient
    }
}

enum DirectProbeOutcome {
    Connected(EstablishedClientLink),
    AuthEnd,
    HttpUnauthorized,
    Offline,
}

async fn establish_authenticated_link(
    local: &LocalPeerIdentity,
    local_device_ticket: &str,
    peer: &StoredPeer,
    endpoint: &str,
    mode: PeerLinkMode,
    timeout_dur: Duration,
) -> std::result::Result<EstablishedClientLink, ConnectError> {
    let started = Instant::now();
    let conn = random_hex(16)?;
    let ws_url = if mode == PeerLinkMode::Direct || endpoint.starts_with("ws://") {
        build_direct_client_ws_url(endpoint, &peer.pc_id, &conn)?
    } else {
        build_client_ws_url(endpoint, &peer.pc_id, &conn)?
    };

    time::timeout(timeout_dur, async {
        let (mut socket, server_binary) =
            match dial_ws_with_status(&ws_url, &peer.client_ticket, timeout_dur).await {
                Ok(pair) => pair,
                Err(DialWsError::Unauthorized) => return Err(ConnectError::HttpUnauthorized),
                Err(DialWsError::Other(_)) => return Err(ConnectError::Transient),
            };
        let handshake = ClientHandshake::start(
            &local.pc_id,
            &local.secret_key_hex,
            &peer.pc_id,
            &conn,
            "",
            Some(&peer.host_public_key),
        )?;
        let hello_wire = json!({
            "kind": "handshake",
            "conn": &conn,
            "data": handshake.hello(),
        })
        .to_string();
        socket.send(Message::Text(hello_wire.into())).await?;

        let ack_data = recv_handshake_ack(&mut socket, &conn).await?;
        let mut est = handshake.accept_ack(&ack_data)?;

        let open_wire = json!({
            "kind": "handshake",
            "conn": &conn,
            "data": est.open(),
        })
        .to_string();
        socket.send(Message::Text(open_wire.into())).await?;

        let local_caps = client_caps(server_binary);
        let cap_names = merge_cap_names(local_caps, PeerCaps::all());
        let proof = json!({
            "kind": "client_proof",
            "sig": est.client_sig(),
            "device_name": &local.name,
            "caps": cap_names,
            "peer_info": local.peer_info_json_with_ticket(local_device_ticket),
        });
        let proof_wire = est.channel_mut().seal_frame_wire(&conn, &proof)?;
        socket.send(Message::Text(proof_wire.into())).await?;

        let auth_reply = recv_encrypted_control(&mut socket, est.channel_mut()).await?;
        if auth_reply["kind"] == "auth_end" {
            return Err(ConnectError::AuthEnd);
        }
        if auth_reply["kind"] != "auth_ok" {
            return Err(ConnectError::Transient);
        }
        let negotiated = local_caps.intersect(TransportCaps::from_json(&auth_reply));
        let peer_caps = PeerCaps::all().intersect(PeerCaps::from_json(&auth_reply));
        let advertised_direct = auth_reply
            .get("direct_endpoints")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|ep| validate_direct_ws_url(ep).is_ok())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let updated_ticket = auth_reply
            .get("client_ticket")
            .and_then(Value::as_str)
            .filter(|tk| decode::<32>(tk).is_ok())
            .map(str::to_owned);

        let rtt_ms = started.elapsed().as_millis() as u64;
        Ok(EstablishedClientLink {
            socket,
            conn,
            channel: Some(est.into_channel()),
            caps: negotiated,
            bidir: peer_caps.bidir,
            mode,
            endpoint: endpoint.to_owned(),
            rtt_ms,
            advertised_direct,
            updated_ticket,
        })
    })
    .await
    .map_err(|_| ConnectError::Transient)?
}

async fn probe_best_direct_link(
    local: &LocalPeerIdentity,
    local_device_ticket: &str,
    peer: &StoredPeer,
    candidates: &[String],
) -> DirectProbeOutcome {
    if candidates.is_empty() {
        return DirectProbeOutcome::Offline;
    }
    let (tx, mut rx) =
        mpsc::channel::<std::result::Result<EstablishedClientLink, ConnectError>>(
            candidates.len().max(1),
        );
    let mut handles = Vec::with_capacity(candidates.len());
    for ep in candidates {
        let local_c = local.clone();
        let local_tk = local_device_ticket.to_owned();
        let peer_c = peer.clone();
        let ep_c = ep.clone();
        let tx_c = tx.clone();
        handles.push(tokio::spawn(async move {
            let res = establish_authenticated_link(
                &local_c,
                &local_tk,
                &peer_c,
                &ep_c,
                PeerLinkMode::Direct,
                DIRECT_PROBE_TIMEOUT,
            )
            .await;
            let _ = tx_c.send(res).await;
        }));
    }
    drop(tx);

    let deadline = Instant::now() + DIRECT_PROBE_TIMEOUT + Duration::from_millis(50);
    let mut saw_auth_end = false;
    let mut saw_unauthorized = false;
    let mut outcome = DirectProbeOutcome::Offline;
    while let Ok(Some(res)) = time::timeout_at(deadline, rx.recv()).await {
        match res {
            Ok(link) => {
                outcome = DirectProbeOutcome::Connected(link);
                break;
            }
            Err(ConnectError::AuthEnd) => saw_auth_end = true,
            Err(ConnectError::HttpUnauthorized) => saw_unauthorized = true,
            Err(ConnectError::Transient) => {}
        }
    }
    for h in handles {
        h.abort();
    }
    if matches!(outcome, DirectProbeOutcome::Connected(_)) {
        return outcome;
    }
    if saw_auth_end {
        DirectProbeOutcome::AuthEnd
    } else if saw_unauthorized {
        DirectProbeOutcome::HttpUnauthorized
    } else {
        DirectProbeOutcome::Offline
    }
}

struct ProbeFinishGuard(Option<mpsc::Sender<Option<EstablishedClientLink>>>);

impl Drop for ProbeFinishGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.try_send(None);
        }
    }
}

enum PendingRequestPayload {
    Json {
        route: String,
        body: Arc<Value>,
        priority: PriorityClass,
    },
    BinaryUpload {
        route: String,
        meta: Arc<Value>,
        bytes: Arc<Vec<u8>>,
    },
}

struct InFlightEntry {
    payload: PendingRequestPayload,
    reply: oneshot::Sender<Result<Value>>,
    sent_on_wire: bool,
}

enum ClientP1Entry {
    Ready(SinglePlaintext),
    PendingEncode(u64),
}

enum ClientBulkItem {
    Single(SinglePlaintext),
    Stream(TrackedOutboundStream),
}

enum NextClientPlaintext {
    Single(SinglePlaintext),
    Stream(TrackedOutboundStream),
}

#[derive(Default)]
struct OutboundClientScheduler {
    raw_control: VecDeque<Message>,
    p0: VecDeque<SinglePlaintext>,
    p1: VecDeque<ClientP1Entry>,
    p2: VecDeque<ClientBulkItem>,
    next_slot: u64,
}

impl OutboundClientScheduler {
    fn push_raw_ws(&mut self, msg: Message) {
        self.raw_control.push_back(msg);
    }

    fn pop_raw_ws(&mut self) -> Option<Message> {
        self.raw_control.pop_front()
    }

    fn reserve_p1_slot(&mut self) -> u64 {
        let slot = self.next_slot;
        self.next_slot = self.next_slot.wrapping_add(1);
        self.p1.push_back(ClientP1Entry::PendingEncode(slot));
        slot
    }

    fn fill_p1_slot(&mut self, slot_id: u64, encoded: EncodedOutbound) {
        let Some(pos) = self
            .p1
            .iter()
            .position(|entry| matches!(entry, ClientP1Entry::PendingEncode(id) if *id == slot_id))
        else {
            return;
        };
        match encoded {
            EncodedOutbound::Single(single) => {
                self.p1[pos] = ClientP1Entry::Ready(single);
            }
            EncodedOutbound::Stream(stream) => {
                self.p1.remove(pos);
                self.p2.push_back(ClientBulkItem::Stream(stream));
            }
        }
    }

    fn drop_p1_slot(&mut self, slot_id: u64) {
        if let Some(pos) = self
            .p1
            .iter()
            .position(|entry| matches!(entry, ClientP1Entry::PendingEncode(id) if *id == slot_id))
        {
            self.p1.remove(pos);
        }
    }

    fn push_encoded(&mut self, priority: PriorityClass, encoded: EncodedOutbound) {
        match encoded {
            EncodedOutbound::Single(single) => match priority {
                PriorityClass::P0Control => self.p0.push_back(single),
                PriorityClass::P1Interactive => self.p1.push_back(ClientP1Entry::Ready(single)),
                PriorityClass::P2Bulk => self.p2.push_back(ClientBulkItem::Single(single)),
            },
            EncodedOutbound::Stream(stream) => {
                self.p2.push_back(ClientBulkItem::Stream(stream));
            }
        }
    }

    fn queue_small_json(
        &mut self,
        caps: TransportCaps,
        priority: PriorityClass,
        value: &Value,
    ) -> Result<()> {
        let encoded = chunks::encode_json_outbound(value, caps)?;
        self.push_encoded(priority, encoded);
        Ok(())
    }

    fn pop_p0(&mut self) -> Option<SinglePlaintext> {
        self.p0.pop_front()
    }

    fn pop_p1_or_p2(&mut self) -> Option<NextClientPlaintext> {
        match self.p1.front() {
            Some(ClientP1Entry::Ready(_)) => {
                let Some(ClientP1Entry::Ready(single)) = self.p1.pop_front() else {
                    unreachable!();
                };
                return Some(NextClientPlaintext::Single(single));
            }
            Some(ClientP1Entry::PendingEncode(_)) => return None,
            None => {}
        }
        match self.p2.pop_front()? {
            ClientBulkItem::Single(single) => Some(NextClientPlaintext::Single(single)),
            ClientBulkItem::Stream(stream) => Some(NextClientPlaintext::Stream(stream)),
        }
    }

    fn requeue_stream_front(&mut self, stream: TrackedOutboundStream) {
        self.p2.push_front(ClientBulkItem::Stream(stream));
    }
}

struct ClientCryptoBox {
    channel: ClientChannel,
    receiver: Receiver,
}

enum ClientCryptoState {
    Idle(Box<ClientCryptoBox>),
    Busy,
}

fn take_client_crypto(state: &mut ClientCryptoState) -> Option<Box<ClientCryptoBox>> {
    match std::mem::replace(state, ClientCryptoState::Busy) {
        ClientCryptoState::Idle(crypto) => Some(crypto),
        ClientCryptoState::Busy => None,
    }
}

pub(in crate::gateway) enum QueuedClientInbound {
    TextRaw {
        raw: String,
        at: std::time::Instant,
    },
    TextData {
        data: String,
        at: std::time::Instant,
    },
    Binary {
        bytes: Vec<u8>,
        at: std::time::Instant,
    },
}

impl QueuedClientInbound {
    fn byte_len(&self) -> usize {
        match self {
            Self::TextRaw { raw, .. } => raw.len(),
            Self::TextData { data, .. } => data.len(),
            Self::Binary { bytes, .. } => bytes.len(),
        }
    }

    fn is_large(&self) -> bool {
        chunks::should_offload_bytes(self.byte_len())
    }
}

#[derive(Default)]
pub(in crate::gateway) struct ClientInboundQueue {
    items: VecDeque<QueuedClientInbound>,
    bytes: usize,
}

impl ClientInboundQueue {
    pub(in crate::gateway) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(in crate::gateway) fn is_backpressured(&self) -> bool {
        self.items.len() >= PENDING_INBOUND_PAUSE_FRAMES
            || self.bytes >= PENDING_INBOUND_PAUSE_BYTES
    }

    pub(in crate::gateway) fn push(&mut self, item: QueuedClientInbound) -> bool {
        let len = item.byte_len();
        if self.items.len() >= PENDING_INBOUND_MAX_FRAMES
            || self.bytes.saturating_add(len) > PENDING_INBOUND_MAX_BYTES
        {
            return false;
        }
        self.bytes = self.bytes.saturating_add(len);
        self.items.push_back(item);
        true
    }

    pub(in crate::gateway) fn pop_front(&mut self) -> Option<QueuedClientInbound> {
        let item = self.items.pop_front()?;
        self.bytes = self.bytes.saturating_sub(item.byte_len());
        Some(item)
    }
}

enum ClientDecodedInbound {
    Json(Value),
    BinaryRpcResponse {
        id: String,
        payload: Vec<u8>,
    },
    BinaryRpcRequest {
        id: String,
        meta: Value,
        payload: Vec<u8>,
    },
}

enum ClientInboundStage1 {
    None,
    Ping(u64),
    Decoded(ClientDecodedInbound),
    NeedsBinaryDecode(Vec<u8>),
    NeedsTextDecode(Vec<u8>),
}

enum ClientOffloadDone {
    OutboundEncoded {
        id: String,
        priority: PriorityClass,
        result: Result<EncodedOutbound>,
    },
    ReverseReplyEncoded {
        result: Result<EncodedOutbound>,
    },
    ReverseSlotEncoded {
        slot_id: u64,
        result: Result<EncodedOutbound>,
    },
    OutboundEncrypted {
        crypto: Option<Box<ClientCryptoBox>>,
        remainder: Option<TrackedOutboundStream>,
        result: Result<Option<Message>>,
    },
    InboundStage1 {
        crypto: Option<Box<ClientCryptoBox>>,
        result: Result<ClientInboundStage1>,
    },
    InboundStage2 {
        result: Result<ClientDecodedInbound>,
    },
}

struct ClientOffloadChannel {
    tx: mpsc::UnboundedSender<ClientOffloadDone>,
    rx: mpsc::UnboundedReceiver<ClientOffloadDone>,
    in_flight: usize,
}

impl ClientOffloadChannel {
    fn new() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            tx,
            rx,
            in_flight: 0,
        }
    }

    fn has_pending(&self) -> bool {
        self.in_flight > 0
    }

    fn spawn_blocking_done<F, E>(&mut self, work: F, on_join_err: E)
    where
        F: FnOnce() -> ClientOffloadDone + Send + 'static,
        E: FnOnce(anyhow::Error) -> ClientOffloadDone + Send + 'static,
    {
        let tx = self.tx.clone();
        self.in_flight += 1;
        tokio::spawn(async move {
            let done = match tokio::task::spawn_blocking(work).await {
                Ok(done) => done,
                Err(e) => on_join_err(anyhow!("节点编解码阻塞任务异常退出: {e}")),
            };
            let _ = tx.send(done);
        });
    }
}

fn run_client_inbound_stage1(
    crypto: &mut ClientCryptoBox,
    conn: &str,
    caps: TransportCaps,
    bidir: bool,
    queued: QueuedClientInbound,
    policy: AssembledDecodePolicy,
) -> Result<ClientInboundStage1> {
    match queued {
        QueuedClientInbound::TextRaw { raw, at } => {
            let val: Value = serde_json::from_str(&raw)?;
            match val.get("kind").and_then(Value::as_str) {
                Some("ping") => Ok(val["ts"]
                    .as_u64()
                    .map_or(ClientInboundStage1::None, ClientInboundStage1::Ping)),
                Some("pong") => Ok(ClientInboundStage1::None),
                Some("frame") => {
                    let data = val["data"].as_str().context("缺少密文数据")?;
                    let plain = crypto.channel.open_bytes(data)?;
                    match chunks::receive_text_stage1(
                        &mut crypto.receiver,
                        &plain,
                        caps,
                        at,
                        TextDecodeScope::Client,
                        policy,
                    )? {
                        TextInboundStage1::None => Ok(ClientInboundStage1::None),
                        TextInboundStage1::Decoded(msg) => Ok(ClientInboundStage1::Decoded(
                            ClientDecodedInbound::Json(msg),
                        )),
                        TextInboundStage1::NeedsDecode(assembled) => {
                            Ok(ClientInboundStage1::NeedsTextDecode(assembled))
                        }
                    }
                }
                _ => Ok(ClientInboundStage1::None),
            }
        }
        QueuedClientInbound::TextData { data, at } => {
            let plain = crypto.channel.open_bytes(&data)?;
            match chunks::receive_text_stage1(
                &mut crypto.receiver,
                &plain,
                caps,
                at,
                TextDecodeScope::Client,
                policy,
            )? {
                TextInboundStage1::None => Ok(ClientInboundStage1::None),
                TextInboundStage1::Decoded(msg) => Ok(ClientInboundStage1::Decoded(
                    ClientDecodedInbound::Json(msg),
                )),
                TextInboundStage1::NeedsDecode(assembled) => {
                    Ok(ClientInboundStage1::NeedsTextDecode(assembled))
                }
            }
        }
        QueuedClientInbound::Binary { bytes, at } => {
            let plain = crypto.channel.open_binary_frame(conn, &bytes)?;
            match chunks::receive_binary_stage1(&mut crypto.receiver, &plain, caps, at, policy)? {
                BinaryInboundStage1::None => Ok(ClientInboundStage1::None),
                BinaryInboundStage1::Decoded(BinaryPayload::Json(msg)) => Ok(
                    ClientInboundStage1::Decoded(ClientDecodedInbound::Json(msg)),
                ),
                BinaryInboundStage1::Decoded(BinaryPayload::RpcResponse { id, payload }) => Ok(
                    ClientInboundStage1::Decoded(ClientDecodedInbound::BinaryRpcResponse {
                        id,
                        payload,
                    }),
                ),
                BinaryInboundStage1::Decoded(BinaryPayload::RpcRequest { id, meta, payload }) => {
                    ensure!(bidir, "无效业务响应");
                    Ok(ClientInboundStage1::Decoded(
                        ClientDecodedInbound::BinaryRpcRequest { id, meta, payload },
                    ))
                }
                BinaryInboundStage1::NeedsDecode(assembled) => {
                    Ok(ClientInboundStage1::NeedsBinaryDecode(assembled))
                }
            }
        }
    }
}

fn classify_rpc_priority(route: &str, body: &Value, explicit: PriorityClass) -> PriorityClass {
    if explicit == PriorityClass::P0Control {
        return PriorityClass::P0Control;
    }
    let probe = match body.get("action").and_then(Value::as_str) {
        Some(action) => json!({ "route": route, "body": { "action": action } }),
        None => json!({ "route": route }),
    };
    classify_json_priority(&probe)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_peer_worker(
    st: Arc<State>,
    local: Arc<Mutex<LocalPeerIdentity>>,
    lan: Arc<LanDiscovery>,
    intros: Arc<Mutex<HashMap<String, PeerIntroduction>>>,
    inbound_bidir: Arc<Mutex<HashMap<String, InboundBidirEntry>>>,
    inbound_notify: Arc<Notify>,
    limits: RpcLimits,
    idempotency: RpcIdempotencyCache,
    pc_id: String,
    status: Arc<Mutex<WorkerStatus>>,
    mut rx: mpsc::Receiver<WorkerCall>,
) {
    let mut in_flight: HashMap<String, InFlightEntry> = HashMap::new();
    let mut path_generation = 0u64;
    let mut backoff_idx = 0usize;
    let mut skip_grace_once = false;
    let mut last_standby_probe: Option<Instant> = None;
    let backoff_delays = [
        Duration::from_millis(200),
        Duration::from_millis(600),
        Duration::from_secs(2),
        Duration::from_secs(5),
    ];

    loop {
        let Ok(Some(mut peer)) = load_single_peer_async(&st, &pc_id).await else {
            fail_all_in_flight(&mut in_flight, "远端节点已移除");
            set_worker_status(&st, &status, None);
            return;
        };

        let local_snap = local.lock().expect("local identity lock poisoned").clone();
        let in_mode = inbound_mode_for(&inbound_bidir, &peer.pc_id);
        let mut standby_upgraded: Option<EstablishedClientLink> = None;

        if in_mode != PeerLinkMode::Offline {
            set_worker_standby(&st, &status);
            backoff_idx = 0;
            forward_or_fail_in_flight_to_inbound(&st, &inbound_bidir, &peer.pc_id, &mut in_flight);

            if in_mode == PeerLinkMode::Relay {
                let direct_candidates =
                    gather_direct_candidates(&peer, &lan, local_snap.allow_cgnat_direct);
                if !direct_candidates.is_empty()
                    && last_standby_probe
                        .is_none_or(|at| at.elapsed() >= Duration::from_secs(10))
                {
                    let local_dev_ticket = load_local_device_ticket_async(&st, &peer.pc_id).await;
                    if let DirectProbeOutcome::Connected(direct_link) = probe_best_direct_link(
                        &local_snap,
                        &local_dev_ticket,
                        &peer,
                        &direct_candidates,
                    )
                    .await
                    {
                        last_standby_probe = None;
                        standby_upgraded = Some(direct_link);
                    } else {
                        last_standby_probe = Some(Instant::now());
                    }
                }
            } else {
                last_standby_probe = None;
            }

            if standby_upgraded.is_none() {
                let sleep_dur = if in_mode == PeerLinkMode::Relay {
                    Some(Duration::from_secs(10))
                } else {
                    None
                };
                tokio::select! {
                    biased;
                    _ = inbound_notify.notified() => {
                        if inbound_mode_for(&inbound_bidir, &peer.pc_id) == PeerLinkMode::Offline {
                            last_standby_probe = None;
                        }
                    }
                    call = rx.recv() => {
                        match call {
                            None | Some(WorkerCall::Shutdown) => {
                                fail_all_in_flight(&mut in_flight, "连接池已关闭");
                                set_worker_standby(&st, &status);
                                return;
                            }
                            Some(WorkerCall::RefreshConfig) => {
                                last_standby_probe = None;
                                skip_grace_once = true;
                            }
                            Some(WorkerCall::Notice { .. }) => {}
                            Some(other) => {
                                if let Err(unhandled) =
                                    try_forward_call_to_inbound(&st, &inbound_bidir, &peer.pc_id, other)
                                {
                                    skip_grace_once = true;
                                    match unhandled {
                                        WorkerCall::Json { id, route, body, priority, reply } => {
                                            in_flight.insert(id, InFlightEntry {
                                                payload: PendingRequestPayload::Json {
                                                    route,
                                                    body: Arc::new(body),
                                                    priority,
                                                },
                                                reply,
                                                sent_on_wire: false,
                                            });
                                        }
                                        WorkerCall::BinaryUpload { id, route, meta, bytes, reply } => {
                                            in_flight.insert(id, InFlightEntry {
                                                payload: PendingRequestPayload::BinaryUpload {
                                                    route,
                                                    meta: Arc::new(meta),
                                                    bytes: Arc::new(bytes),
                                                },
                                                reply,
                                                sent_on_wire: false,
                                            });
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    _ = async {
                        if let Some(dur) = sleep_dur {
                            time::sleep(dur).await;
                        }
                    }, if sleep_dur.is_some() => {}
                }
                continue;
            }
        } else {
            last_standby_probe = None;
            if peer.role == "owner" && local_snap.pc_id > peer.pc_id && !skip_grace_once {
                let mut woke_by_inbound = false;
                tokio::select! {
                    biased;
                    _ = inbound_notify.notified() => {
                        woke_by_inbound =
                            inbound_mode_for(&inbound_bidir, &peer.pc_id) != PeerLinkMode::Offline;
                    }
                    call = rx.recv() => {
                        match call {
                            None | Some(WorkerCall::Shutdown) => {
                                fail_all_in_flight(&mut in_flight, "连接池已关闭");
                                set_worker_status(&st, &status, None);
                                return;
                            }
                            Some(WorkerCall::RefreshConfig) => {}
                            Some(WorkerCall::Notice { .. }) => {}
                            Some(WorkerCall::Json { id, route, body, priority, reply }) => {
                                in_flight.insert(id, InFlightEntry {
                                    payload: PendingRequestPayload::Json {
                                        route,
                                        body: Arc::new(body),
                                        priority,
                                    },
                                    reply,
                                    sent_on_wire: false,
                                });
                            }
                            Some(WorkerCall::BinaryUpload { id, route, meta, bytes, reply }) => {
                                in_flight.insert(id, InFlightEntry {
                                    payload: PendingRequestPayload::BinaryUpload {
                                        route,
                                        meta: Arc::new(meta),
                                        bytes: Arc::new(bytes),
                                    },
                                    reply,
                                    sent_on_wire: false,
                                });
                            }
                        }
                    }
                    _ = time::sleep(DEDUP_GRACE_PERIOD) => {}
                }
                if woke_by_inbound
                    || inbound_mode_for(&inbound_bidir, &peer.pc_id) != PeerLinkMode::Offline
                {
                    continue;
                }
            }
            skip_grace_once = false;
        }

        let (established, revoked) = if let Some(upgraded) = standby_upgraded {
            (Some(upgraded), false)
        } else {
            let local_dev_ticket = load_local_device_ticket_async(&st, &peer.pc_id).await;
            let direct_candidates =
                gather_direct_candidates(&peer, &lan, local_snap.allow_cgnat_direct);

            let direct_outcome =
                probe_best_direct_link(&local_snap, &local_dev_ticket, &peer, &direct_candidates)
                    .await;
            let mut revoked = matches!(direct_outcome, DirectProbeOutcome::AuthEnd);
            let established = match direct_outcome {
                DirectProbeOutcome::Connected(direct_link) => Some(direct_link),
                other => {
                    if !peer.relay_url.is_empty()
                        && inbound_mode_for(&inbound_bidir, &peer.pc_id) == PeerLinkMode::Offline
                    {
                        match establish_authenticated_link(
                            &local_snap,
                            &local_dev_ticket,
                            &peer,
                            &peer.relay_url,
                            PeerLinkMode::Relay,
                            RELAY_CONNECT_TIMEOUT,
                        )
                        .await
                        {
                            Ok(relay_link) => {
                                revoked = false;
                                Some(relay_link)
                            }
                            Err(ConnectError::AuthEnd | ConnectError::HttpUnauthorized) => {
                                revoked = true;
                                None
                            }
                            Err(ConnectError::Transient) => None,
                        }
                    } else {
                        if matches!(other, DirectProbeOutcome::HttpUnauthorized) {
                            revoked = true;
                        }
                        None
                    }
                }
            };
            (established, revoked)
        };

        let Some(mut link) = established else {
            if inbound_mode_for(&inbound_bidir, &peer.pc_id) != PeerLinkMode::Offline {
                continue;
            }
            if revoked {
                fail_all_in_flight(&mut in_flight, "远端授权已失效，请重新配对");
                set_worker_revoked(&st, &status);
                loop {
                    tokio::select! {
                        biased;
                        _ = inbound_notify.notified() => {
                            if inbound_mode_for(&inbound_bidir, &peer.pc_id) != PeerLinkMode::Offline {
                                backoff_idx = 0;
                                clear_worker_revoked(&st, &status);
                                break;
                            }
                        }
                        call = rx.recv() => {
                            match call {
                                None | Some(WorkerCall::Shutdown) => {
                                    fail_all_in_flight(&mut in_flight, "连接池已关闭");
                                    return;
                                }
                                Some(WorkerCall::RefreshConfig) => {
                                    backoff_idx = 0;
                                    skip_grace_once = true;
                                    clear_worker_revoked(&st, &status);
                                    break;
                                }
                                Some(WorkerCall::Notice { .. }) => {}
                                Some(WorkerCall::Json { reply, .. })
                                | Some(WorkerCall::BinaryUpload { reply, .. }) => {
                                    let _ = reply.send(Err(anyhow!("远端授权已失效，请重新配对")));
                                }
                            }
                        }
                    }
                }
                continue;
            }

            fail_all_in_flight(&mut in_flight, "远端 PC 当前离线");
            set_worker_status(&st, &status, None);

            let wait = backoff_delays[backoff_idx.min(backoff_delays.len() - 1)];
            backoff_idx = (backoff_idx + 1).min(backoff_delays.len() - 1);
            let retry_sleep = time::sleep(wait);
            tokio::select! {
                biased;
                _ = inbound_notify.notified() => {
                    backoff_idx = 0;
                }
                _ = retry_sleep => {
                    skip_grace_once = true;
                }
                call = rx.recv() => {
                    match call {
                        None | Some(WorkerCall::Shutdown) => {
                            fail_all_in_flight(&mut in_flight, "连接池已关闭");
                            return;
                        }
                        Some(WorkerCall::RefreshConfig) => {
                            backoff_idx = 0;
                            skip_grace_once = true;
                        }
                        Some(WorkerCall::Notice { .. }) => {}
                        Some(WorkerCall::Json { id, route, body, priority, reply }) => {
                            if !is_replayable_route(&route, &body) {
                                let _ = reply.send(Err(anyhow!("远端 PC 当前离线")));
                            } else {
                                in_flight.insert(id, InFlightEntry {
                                    payload: PendingRequestPayload::Json {
                                        route,
                                        body: Arc::new(body),
                                        priority,
                                    },
                                    reply,
                                    sent_on_wire: false,
                                });
                            }
                            backoff_idx = 0;
                            skip_grace_once = true;
                        }
                        Some(WorkerCall::BinaryUpload { reply, .. }) => {
                            let _ = reply.send(Err(anyhow!("远端 PC 当前离线")));
                            backoff_idx = 0;
                            skip_grace_once = true;
                        }
                    }
                }
            }
            continue;
        };

        backoff_idx = 0;
        loop {
            let local_pc_now = local
                .lock()
                .expect("local identity lock poisoned")
                .pc_id
                .clone();
            if in_flight.is_empty()
                && should_yield_outbound(
                    &local_pc_now,
                    &peer.pc_id,
                    link.mode,
                    inbound_mode_for(&inbound_bidir, &peer.pc_id),
                )
            {
                let _ = time::timeout(Duration::from_millis(500), link.socket.close(None)).await;
                set_worker_standby(&st, &status);
                break;
            }

            path_generation = path_generation.wrapping_add(1);
            let current_gen = path_generation;
            if let Some(next_tk) = link.updated_ticket.take()
                && next_tk != peer.client_ticket
            {
                persist_peer_client_ticket(&st, &mut peer, next_tk).await;
            }
            merge_advertised_endpoints(&st, &mut peer, &link.advertised_direct).await;
            touch_peer_last_seen(&st, &peer.pc_id).await;
            set_worker_status(&st, &status, Some(&link));
            st.notify(&format!("peer:{}:*", peer.pc_id));
            {
                let st_rec = Arc::clone(&st);
                let pid_rec = peer.pc_id.clone();
                tokio::spawn(async move {
                    crate::handoff::reconcile_peer_transfers_async(&st_rec, &pid_rec).await;
                });
            }

            let mut switched_link: Option<EstablishedClientLink> = None;
            let exit = drive_active_link(
                &st,
                &local,
                &lan,
                &intros,
                &inbound_bidir,
                &inbound_notify,
                &limits,
                &idempotency,
                &status,
                &mut peer,
                &mut link,
                current_gen,
                &mut in_flight,
                &mut rx,
                &mut switched_link,
            )
            .await;

            let _ = time::timeout(Duration::from_millis(500), link.socket.close(None)).await;

            match exit {
                ActiveExit::Shutdown => {
                    fail_all_in_flight(&mut in_flight, "连接池已关闭");
                    set_worker_status(&st, &status, None);
                    return;
                }
                ActiveExit::Deduped => {
                    fail_non_replayable_in_flight(&mut in_flight, "连接去重切换");
                    let replayable_left: Vec<(String, InFlightEntry)> =
                        in_flight.drain().collect();
                    for (id, entry) in replayable_left {
                        let forwarded = match entry.payload {
                            PendingRequestPayload::Json {
                                route,
                                body,
                                priority,
                            } => try_forward_call_to_inbound(
                                &st,
                                &inbound_bidir,
                                &peer.pc_id,
                                WorkerCall::Json {
                                    id,
                                    route,
                                    body: (*body).clone(),
                                    priority,
                                    reply: entry.reply,
                                },
                            ),
                            PendingRequestPayload::BinaryUpload { .. } => {
                                let _ = entry
                                    .reply
                                    .send(Err(anyhow!("远端连接中断，写操作未自动重放 (连接去重切换)")));
                                Ok(())
                            }
                        };
                        if let Err(WorkerCall::Json { reply, .. }) = forwarded {
                            let _ = reply.send(Err(anyhow!("远端 PC 当前离线 (连接去重切换)")));
                        }
                    }
                    set_worker_standby(&st, &status);
                    break;
                }
                ActiveExit::PathSwitched => {
                    fail_non_replayable_in_flight(&mut in_flight, "链路已切换");
                    if let Some(next_link) = switched_link {
                        link = next_link;
                        continue;
                    }
                    break;
                }
                ActiveExit::Disconnected => {
                    fail_non_replayable_in_flight(&mut in_flight, "连接已断开");
                    if inbound_mode_for(&inbound_bidir, &peer.pc_id) != PeerLinkMode::Offline {
                        set_worker_standby(&st, &status);
                        break;
                    }
                    // Seamless multipath fallback: if Direct WS dropped and Relay is configured,
                    // immediately reconnect via Relay without dropping replayable in_flight RPCs.
                    if link.mode == PeerLinkMode::Direct && !peer.relay_url.is_empty() {
                        let local_now = local.lock().expect("local identity lock poisoned").clone();
                        let local_tk = load_local_device_ticket_async(&st, &peer.pc_id).await;
                        if let Ok(relay_link) = establish_authenticated_link(
                            &local_now,
                            &local_tk,
                            &peer,
                            &peer.relay_url,
                            PeerLinkMode::Relay,
                            RELAY_CONNECT_TIMEOUT,
                        )
                        .await
                        {
                            link = relay_link;
                            continue;
                        }
                    }
                    break;
                }
            }
        }
    }
}

enum ActiveExit {
    Shutdown,
    Deduped,
    PathSwitched,
    Disconnected,
}

struct ActiveLinkCtx<'a> {
    st: &'a Arc<State>,
    local: &'a Arc<Mutex<LocalPeerIdentity>>,
    intros: &'a Arc<Mutex<HashMap<String, PeerIntroduction>>>,
    status: &'a Arc<Mutex<WorkerStatus>>,
    limits: &'a RpcLimits,
    idempotency: &'a RpcIdempotencyCache,
    reverse_reply_tx: &'a mpsc::Sender<(Value, Result<remote_storage::Response>)>,
    conn: &'a str,
    mode: PeerLinkMode,
    caps: TransportCaps,
    bidir: bool,
}

fn queue_reverse_json(
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    caps: TransportCaps,
    value: Value,
) {
    if chunks::is_large_json(&value) {
        let slot_id = scheduler.reserve_p1_slot();
        offload.spawn_blocking_done(
            move || ClientOffloadDone::ReverseSlotEncoded {
                slot_id,
                result: chunks::encode_json_outbound(&value, caps),
            },
            move |err| ClientOffloadDone::ReverseSlotEncoded {
                slot_id,
                result: Err(err),
            },
        );
    } else {
        let _ = scheduler.queue_small_json(caps, PriorityClass::P1Interactive, &value);
    }
}

fn queue_reverse_reply(
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    caps: TransportCaps,
    id: Value,
    result: Result<remote_storage::Response>,
) {
    let needs_encode_offload = match &result {
        Ok(remote_storage::Response::Binary(bytes)) => chunks::should_offload_bytes(bytes.len()),
        Ok(remote_storage::Response::Json(value)) => chunks::is_large_json(value),
        Err(_) => false,
    };
    if needs_encode_offload {
        offload.spawn_blocking_done(
            move || ClientOffloadDone::ReverseReplyEncoded {
                result: chunks::encode_host_reply_outbound(id, result, caps),
            },
            |err| ClientOffloadDone::ReverseReplyEncoded { result: Err(err) },
        );
    } else if let Ok(encoded) = chunks::encode_host_reply_outbound(id, result, caps) {
        scheduler.push_encoded(PriorityClass::P1Interactive, encoded);
    }
}

fn sync_local_active_jobs_if_changed(
    st: &State,
    caps: TransportCaps,
    scheduler: &mut OutboundClientScheduler,
    last_sent: &mut usize,
    last_at: &mut Instant,
    force: bool,
) {
    let now_inst = Instant::now();
    if !force && now_inst.saturating_duration_since(*last_at) < ACTIVE_JOBS_SYNC_MIN_INTERVAL {
        return;
    }
    let cur = st.active();
    if cur != *last_sent {
        *last_sent = cur;
        *last_at = now_inst;
        let _ = scheduler.queue_small_json(
            caps,
            PriorityClass::P0Control,
            &json!({
                "kind": "peer_sync",
                "active_jobs": cur,
            }),
        );
    }
}

fn forward_local_event_topic(
    st: &State,
    peer: &StoredPeer,
    caps: TransportCaps,
    scheduler: &mut OutboundClientScheduler,
    topic: &str,
) {
    let dev = Device {
        id: &peer.pc_id,
        public_key: &peer.host_public_key,
    };
    if remote_storage::visible_topic(st, &dev, topic).unwrap_or(false) {
        let _ = scheduler.queue_small_json(
            caps,
            PriorityClass::P1Interactive,
            &json!({ "kind": "event", "topic": topic }),
        );
    }
}

fn forward_local_terminal_event(
    st: &State,
    peer: &StoredPeer,
    conn: &str,
    caps: TransportCaps,
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    event: &TerminalEvent,
) {
    if event.peer_id().is_some() {
        return;
    }
    let attached = match event {
        TerminalEvent::Closed {
            attached_connections,
            ..
        } => attached_connections.binary_search_by(|id| id.as_str().cmp(conn)).is_ok(),
        _ => st
            .terminals
            .attached_connections(event.root())
            .binary_search_by(|id| id.as_str().cmp(conn))
            .is_ok(),
    };
    if !attached {
        return;
    }
    let dev = Device {
        id: &peer.pc_id,
        public_key: &peer.host_public_key,
    };
    let allowed = remote_storage::authorize_grant_cached(st, &dev)
        .is_ok_and(|grant| grant.kind == DeviceKind::OwnerPc);
    if allowed {
        queue_reverse_json(
            scheduler,
            offload,
            caps,
            json!({ "kind": "terminal", "event": event }),
        );
    }
}

fn forward_local_stream_event(
    st: &State,
    peer: &StoredPeer,
    caps: TransportCaps,
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    event: &StreamEvent,
) {
    if event.peer_id().is_some() {
        return;
    }
    let dev = Device {
        id: &peer.pc_id,
        public_key: &peer.host_public_key,
    };
    if remote_storage::visible_topic(st, &dev, event.root()).unwrap_or(false) {
        queue_reverse_json(
            scheduler,
            offload,
            caps,
            json!({ "kind": "stream", "event": event }),
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn drive_active_link(
    st: &Arc<State>,
    local: &Arc<Mutex<LocalPeerIdentity>>,
    lan: &Arc<LanDiscovery>,
    intros: &Arc<Mutex<HashMap<String, PeerIntroduction>>>,
    inbound_bidir: &Arc<Mutex<HashMap<String, InboundBidirEntry>>>,
    inbound_notify: &Arc<Notify>,
    limits: &RpcLimits,
    idempotency: &RpcIdempotencyCache,
    status: &Arc<Mutex<WorkerStatus>>,
    peer: &mut StoredPeer,
    link: &mut EstablishedClientLink,
    generation: u64,
    in_flight: &mut HashMap<String, InFlightEntry>,
    rx: &mut mpsc::Receiver<WorkerCall>,
    switched_link: &mut Option<EstablishedClientLink>,
) -> ActiveExit {
    let Some(channel) = link.channel.take() else {
        return ActiveExit::Disconnected;
    };
    let _terminal_detach = link.bidir.then(|| TerminalDetachGuard {
        st: Arc::clone(st),
        conn: link.conn.clone(),
    });
    let mut crypto_state = ClientCryptoState::Idle(Box::new(ClientCryptoBox {
        channel,
        receiver: Receiver::new(),
    }));
    let mut scheduler = OutboundClientScheduler::default();
    let mut offload = ClientOffloadChannel::new();
    let mut pending_inbound = ClientInboundQueue::default();
    let mut inbound_decoding = false;
    let mut ready_encrypted_wire: Option<Message> = None;
    let (reverse_reply_tx, mut reverse_reply_rx) =
        mpsc::channel::<(Value, Result<remote_storage::Response>)>(32);

    let mut event_feed = link.bidir.then(|| st.events.subscribe());
    let mut terminal_feed = link.bidir.then(|| st.terminal_events.subscribe());
    let mut stream_feed = link.bidir.then(|| st.stream_events.subscribe());
    let mut coalescer = EventCoalescer::default();

    // Announce path_switch on Direct upgrade and sync our own owner_pc direct endpoints & active_jobs.
    if link.mode == PeerLinkMode::Direct {
        let mut switch = PathSwitchFrame::default();
        switch.generation = generation;
        switch.endpoints = peer
            .direct_endpoints
            .iter()
            .enumerate()
            .map(|(idx, u)| {
                let mut candidate = DirectEndpointCandidate::default();
                candidate.url = u.clone();
                candidate.priority = idx.min(255) as u8;
                candidate
            })
            .collect();
        if let Ok(switch_msg) = switch.to_message() {
            let _ = scheduler.queue_small_json(link.caps, PriorityClass::P0Control, &switch_msg);
        }
    }
    let mut last_synced_info: Option<Value> = None;
    let mut last_sent_active_jobs = st.active();
    let mut last_active_jobs_sync_at = Instant::now();
    if peer.role == "owner" {
        let local_tk = load_local_device_ticket_async(st, &peer.pc_id).await;
        let info = local
            .lock()
            .expect("local identity lock poisoned")
            .peer_info_json_with_ticket(&local_tk);
        let _ = scheduler.queue_small_json(
            link.caps,
            PriorityClass::P0Control,
            &json!({
                "kind": "peer_sync",
                "peer_info": &info,
                "active_jobs": last_sent_active_jobs,
            }),
        );
        last_synced_info = Some(info);
    }
    let _ = scheduler.queue_small_json(
        link.caps,
        PriorityClass::P0Control,
        &json!({"kind": "presence", "active": true}),
    );

    fail_sent_non_replayable_in_flight(in_flight, "链路已切换");
    let pending_ids: Vec<String> = in_flight.keys().cloned().collect();
    for id in pending_ids {
        if let Some(entry) = in_flight.get_mut(&id) {
            if entry.reply.is_closed() {
                in_flight.remove(&id);
                continue;
            }
            match queue_inflight_entry(&mut scheduler, &mut offload, link.caps, &id, &entry.payload)
            {
                Ok(()) => {
                    entry.sent_on_wire = true;
                }
                Err(err) => {
                    if let Some(failed) = in_flight.remove(&id) {
                        let _ = failed.reply.send(Err(err));
                    }
                }
            }
        }
    }

    let (upgrade_tx, mut upgrade_rx) = mpsc::channel::<Option<EstablishedClientLink>>(1);
    let upgrade_notify = Arc::new(Notify::new());
    let allow_cgnat_initial = local
        .lock()
        .expect("local identity lock poisoned")
        .allow_cgnat_direct;
    if link.mode == PeerLinkMode::Relay
        && !gather_direct_candidates(peer, lan, allow_cgnat_initial).is_empty()
    {
        upgrade_notify.notify_one();
    }
    let mut probing_upgrade = false;
    let local_pc_initial = local
        .lock()
        .expect("local identity lock poisoned")
        .pc_id
        .clone();
    let mut dedup_drain_deadline: Option<Instant> = if should_yield_outbound(
        &local_pc_initial,
        &peer.pc_id,
        link.mode,
        inbound_mode_for(inbound_bidir, &peer.pc_id),
    ) {
        Some(Instant::now() + DEDUP_DRAIN_TIMEOUT)
    } else {
        None
    };

    let mut last_recv = Instant::now();
    let mut heartbeat = time::interval_at(
        last_recv + Duration::from_secs(avaloon_protocol::HEARTBEAT_SECS),
        Duration::from_secs(avaloon_protocol::HEARTBEAT_SECS),
    );
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut upgrade_tick =
        time::interval_at(last_recv + Duration::from_secs(10), Duration::from_secs(10));
    upgrade_tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut active_jobs_tick =
        time::interval_at(last_recv + Duration::from_secs(1), Duration::from_secs(1));
    active_jobs_tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    let ctx = ActiveLinkCtx {
        st,
        local,
        intros,
        status,
        limits,
        idempotency,
        reverse_reply_tx: &reverse_reply_tx,
        conn: &link.conn,
        mode: link.mode,
        caps: link.caps,
        bidir: link.bidir,
    };

    loop {
        if dedup_drain_deadline.is_some() && in_flight.is_empty() {
            let local_pc_now = local
                .lock()
                .expect("local identity lock poisoned")
                .pc_id
                .clone();
            if should_yield_outbound(
                &local_pc_now,
                &peer.pc_id,
                link.mode,
                inbound_mode_for(inbound_bidir, &peer.pc_id),
            ) {
                return ActiveExit::Deduped;
            }
            dedup_drain_deadline = None;
        }

        if let Some(ctrl) = scheduler.pop_raw_ws() {
            if time::timeout(WRITE_TIMEOUT, link.socket.send(ctrl))
                .await
                .is_err()
            {
                return ActiveExit::Disconnected;
            }
            continue;
        }

        if let Some(wire) = ready_encrypted_wire.take() {
            if time::timeout(WRITE_TIMEOUT, link.socket.send(wire))
                .await
                .is_err()
            {
                return ActiveExit::Disconnected;
            }
            // Yield after each encrypted frame so newly arrived P0Control / P1Interactive calls
            // can preempt the next P2Bulk chunk without head-of-line blocking.
            tokio::task::yield_now().await;
            continue;
        }

        if matches!(crypto_state, ClientCryptoState::Idle(_)) {
            while let Ok(call) = rx.try_recv() {
                let call = if dedup_drain_deadline.is_some()
                    && matches!(call, WorkerCall::Json { .. } | WorkerCall::BinaryUpload { .. })
                {
                    match try_forward_call_to_inbound(st, inbound_bidir, &peer.pc_id, call) {
                        Ok(()) => continue,
                        Err(unhandled) => unhandled,
                    }
                } else {
                    call
                };
                if let Some(exit) = handle_worker_call(
                    call,
                    st,
                    local,
                    peer,
                    link.mode,
                    link.caps,
                    link.bidir,
                    &mut last_synced_info,
                    &mut last_sent_active_jobs,
                    &mut last_active_jobs_sync_at,
                    &mut scheduler,
                    &mut offload,
                    in_flight,
                    &upgrade_notify,
                )
                .await
                {
                    return exit;
                }
            }

            if let Some(p0) = scheduler.pop_p0() {
                if p0.is_large() {
                    let crypto = take_client_crypto(&mut crypto_state).expect("checked idle");
                    let conn = link.conn.clone();
                    offload.spawn_blocking_done(
                        move || {
                            let mut crypto = crypto;
                            let result =
                                chunks::seal_client_single(&mut crypto.channel, &conn, &p0)
                                    .map(Some);
                            ClientOffloadDone::OutboundEncrypted {
                                crypto: Some(crypto),
                                remainder: None,
                                result,
                            }
                        },
                        |err| ClientOffloadDone::OutboundEncrypted {
                            crypto: None,
                            remainder: None,
                            result: Err(err),
                        },
                    );
                } else {
                    let wire = {
                        let ClientCryptoState::Idle(crypto) = &mut crypto_state else {
                            unreachable!();
                        };
                        match chunks::seal_client_single(&mut crypto.channel, &link.conn, &p0) {
                            Ok(msg) => msg,
                            Err(_) => return ActiveExit::Disconnected,
                        }
                    };
                    if time::timeout(WRITE_TIMEOUT, link.socket.send(wire))
                        .await
                        .is_err()
                    {
                        return ActiveExit::Disconnected;
                    }
                    tokio::task::yield_now().await;
                }
                continue;
            }

            if !inbound_decoding && let Some(queued) = pending_inbound.pop_front() {
                if queued.is_large() {
                    let crypto = take_client_crypto(&mut crypto_state).expect("checked idle");
                    let conn = link.conn.clone();
                    let caps = link.caps;
                    let bidir = link.bidir;
                    offload.spawn_blocking_done(
                        move || {
                            let mut crypto = crypto;
                            let result = run_client_inbound_stage1(
                                &mut crypto,
                                &conn,
                                caps,
                                bidir,
                                queued,
                                AssembledDecodePolicy::DeferLarge,
                            );
                            ClientOffloadDone::InboundStage1 {
                                crypto: Some(crypto),
                                result,
                            }
                        },
                        |err| ClientOffloadDone::InboundStage1 {
                            crypto: None,
                            result: Err(err),
                        },
                    );
                } else {
                    let stage1 = {
                        let ClientCryptoState::Idle(crypto) = &mut crypto_state else {
                            unreachable!();
                        };
                        run_client_inbound_stage1(
                            crypto,
                            &link.conn,
                            link.caps,
                            link.bidir,
                            queued,
                            AssembledDecodePolicy::DeferLarge,
                        )
                    };
                    if apply_client_inbound_stage1(
                        &ctx,
                        peer,
                        &mut scheduler,
                        &mut offload,
                        in_flight,
                        &upgrade_notify,
                        &mut inbound_decoding,
                        stage1,
                    )
                    .await
                    .is_err()
                    {
                        return ActiveExit::Disconnected;
                    }
                }
                continue;
            }

            if let Some(next_out) = scheduler.pop_p1_or_p2() {
                match next_out {
                    NextClientPlaintext::Single(single) => {
                        if single.is_large() {
                            let crypto =
                                take_client_crypto(&mut crypto_state).expect("checked idle");
                            let conn = link.conn.clone();
                            offload.spawn_blocking_done(
                                move || {
                                    let mut crypto = crypto;
                                    let result = chunks::seal_client_single(
                                        &mut crypto.channel,
                                        &conn,
                                        &single,
                                    )
                                    .map(Some);
                                    ClientOffloadDone::OutboundEncrypted {
                                        crypto: Some(crypto),
                                        remainder: None,
                                        result,
                                    }
                                },
                                |err| ClientOffloadDone::OutboundEncrypted {
                                    crypto: None,
                                    remainder: None,
                                    result: Err(err),
                                },
                            );
                        } else {
                            let wire = {
                                let ClientCryptoState::Idle(crypto) = &mut crypto_state else {
                                    unreachable!();
                                };
                                match chunks::seal_client_single(
                                    &mut crypto.channel,
                                    &link.conn,
                                    &single,
                                ) {
                                    Ok(msg) => msg,
                                    Err(_) => return ActiveExit::Disconnected,
                                }
                            };
                            if time::timeout(WRITE_TIMEOUT, link.socket.send(wire))
                                .await
                                .is_err()
                            {
                                return ActiveExit::Disconnected;
                            }
                            tokio::task::yield_now().await;
                        }
                        continue;
                    }
                    NextClientPlaintext::Stream(mut stream) => {
                        if stream.next_chunk_is_large() {
                            let crypto =
                                take_client_crypto(&mut crypto_state).expect("checked idle");
                            let conn = link.conn.clone();
                            offload.spawn_blocking_done(
                                move || {
                                    let mut crypto = crypto;
                                    let result =
                                        stream.next_client_frame(&mut crypto.channel, &conn);
                                    let remainder = (!stream.is_finished()).then_some(stream);
                                    ClientOffloadDone::OutboundEncrypted {
                                        crypto: Some(crypto),
                                        remainder,
                                        result,
                                    }
                                },
                                |err| ClientOffloadDone::OutboundEncrypted {
                                    crypto: None,
                                    remainder: None,
                                    result: Err(err),
                                },
                            );
                        } else {
                            let maybe_wire = {
                                let ClientCryptoState::Idle(crypto) = &mut crypto_state else {
                                    unreachable!();
                                };
                                match stream.next_client_frame(&mut crypto.channel, &link.conn) {
                                    Ok(msg) => msg,
                                    Err(_) => return ActiveExit::Disconnected,
                                }
                            };
                            if !stream.is_finished() {
                                scheduler.requeue_stream_front(stream);
                            }
                            if let Some(wire) = maybe_wire {
                                if time::timeout(WRITE_TIMEOUT, link.socket.send(wire))
                                    .await
                                    .is_err()
                                {
                                    return ActiveExit::Disconnected;
                                }
                                tokio::task::yield_now().await;
                            }
                        }
                        continue;
                    }
                }
            }
        }

        let has_offload = offload.has_pending();
        let inbound_paused = has_offload && pending_inbound.is_backpressured();
        let flush_deadline = coalescer.deadline();
        tokio::select! {
            biased;
            _ = time::sleep_until(last_recv + Duration::from_secs(avaloon_protocol::DISCONNECT_SECS)) => {
                return ActiveExit::Disconnected;
            }
            _ = inbound_notify.notified() => {
                let local_pc_now = local
                    .lock()
                    .expect("local identity lock poisoned")
                    .pc_id
                    .clone();
                if should_yield_outbound(
                    &local_pc_now,
                    &peer.pc_id,
                    link.mode,
                    inbound_mode_for(inbound_bidir, &peer.pc_id),
                ) {
                    if in_flight.is_empty() {
                        return ActiveExit::Deduped;
                    }
                    dedup_drain_deadline.get_or_insert_with(|| Instant::now() + DEDUP_DRAIN_TIMEOUT);
                } else {
                    dedup_drain_deadline = None;
                }
            }
            _ = async {
                if let Some(deadline) = dedup_drain_deadline {
                    time::sleep_until(deadline).await;
                }
            }, if dedup_drain_deadline.is_some() => {
                let local_pc_now = local
                    .lock()
                    .expect("local identity lock poisoned")
                    .pc_id
                    .clone();
                if should_yield_outbound(
                    &local_pc_now,
                    &peer.pc_id,
                    link.mode,
                    inbound_mode_for(inbound_bidir, &peer.pc_id),
                ) {
                    return ActiveExit::Deduped;
                }
                dedup_drain_deadline = None;
            }
            Some(probe_result) = upgrade_rx.recv() => {
                probing_upgrade = false;
                if link.mode == PeerLinkMode::Relay
                    && let Some(upgraded) = probe_result
                {
                    *switched_link = Some(upgraded);
                    return ActiveExit::PathSwitched;
                }
            }
            _ = upgrade_notify.notified(), if link.mode == PeerLinkMode::Relay && !probing_upgrade => {
                let local_c = local.lock().expect("local identity lock poisoned").clone();
                let candidates = gather_direct_candidates(peer, lan, local_c.allow_cgnat_direct);
                if !candidates.is_empty() {
                    probing_upgrade = true;
                    let st_c = st.clone();
                    let peer_c = peer.clone();
                    let tx_c = upgrade_tx.clone();
                    tokio::spawn(async move {
                        let mut guard = ProbeFinishGuard(Some(tx_c));
                        let local_tk = load_local_device_ticket_async(&st_c, &peer_c.pc_id).await;
                        let direct_link = match probe_best_direct_link(
                            &local_c,
                            &local_tk,
                            &peer_c,
                            &candidates,
                        )
                        .await
                        {
                            DirectProbeOutcome::Connected(link) => Some(link),
                            _ => None,
                        };
                        if let Some(tx) = guard.0.take() {
                            let _ = tx.send(direct_link).await;
                        }
                    });
                }
            }
            _ = upgrade_tick.tick(), if link.mode == PeerLinkMode::Relay && !probing_upgrade => {
                upgrade_notify.notify_one();
            }
            _ = active_jobs_tick.tick(), if peer.role == "owner" => {
                sync_local_active_jobs_if_changed(
                    st,
                    link.caps,
                    &mut scheduler,
                    &mut last_sent_active_jobs,
                    &mut last_active_jobs_sync_at,
                    true,
                );
            }
            _ = heartbeat.tick() => {
                if let ClientCryptoState::Idle(crypto) = &mut crypto_state {
                    crypto.receiver.expire(std::time::Instant::now());
                }
                scheduler.push_raw_ws(
                    Message::Text(json!({"kind": "ping", "ts": now()}).to_string().into()),
                );
            }
            Some((id, result)) = reverse_reply_rx.recv() => {
                queue_reverse_reply(&mut scheduler, &mut offload, link.caps, id, result);
            }
            Some(done) = offload.rx.recv(), if has_offload => {
                offload.in_flight = offload.in_flight.saturating_sub(1);
                match done {
                    ClientOffloadDone::OutboundEncoded { id, priority, result } => {
                        match result {
                            Ok(encoded) => {
                                if in_flight.contains_key(&id) {
                                    scheduler.push_encoded(priority, encoded);
                                }
                            }
                            Err(err) => {
                                if let Some(failed) = in_flight.remove(&id) {
                                    let _ = failed.reply.send(Err(err));
                                }
                            }
                        }
                    }
                    ClientOffloadDone::ReverseReplyEncoded { result } => {
                        if let Ok(encoded) = result {
                            scheduler.push_encoded(PriorityClass::P1Interactive, encoded);
                        }
                    }
                    ClientOffloadDone::ReverseSlotEncoded { slot_id, result } => {
                        match result {
                            Ok(encoded) => scheduler.fill_p1_slot(slot_id, encoded),
                            Err(_) => scheduler.drop_p1_slot(slot_id),
                        }
                    }
                    ClientOffloadDone::OutboundEncrypted { crypto, remainder, result } => {
                        let (Some(crypto), Ok(maybe_wire)) = (crypto, result) else {
                            return ActiveExit::Disconnected;
                        };
                        crypto_state = ClientCryptoState::Idle(crypto);
                        if let Some(stream) = remainder {
                            scheduler.requeue_stream_front(stream);
                        }
                        if let Some(wire) = maybe_wire {
                            ready_encrypted_wire = Some(wire);
                        }
                    }
                    ClientOffloadDone::InboundStage1 { crypto, result } => {
                        let Some(crypto) = crypto else {
                            return ActiveExit::Disconnected;
                        };
                        crypto_state = ClientCryptoState::Idle(crypto);
                        if apply_client_inbound_stage1(
                            &ctx,
                            peer,
                            &mut scheduler,
                            &mut offload,
                            in_flight,
                            &upgrade_notify,
                            &mut inbound_decoding,
                            result,
                        )
                        .await
                        .is_err()
                        {
                            return ActiveExit::Disconnected;
                        }
                    }
                    ClientOffloadDone::InboundStage2 { result } => {
                        inbound_decoding = false;
                        let Ok(decoded) = result else {
                            return ActiveExit::Disconnected;
                        };
                        apply_client_decoded_inbound(
                            &ctx,
                            peer,
                            &mut scheduler,
                            &mut offload,
                            in_flight,
                            &upgrade_notify,
                            decoded,
                        )
                        .await;
                    }
                }
            }
            call = rx.recv() => {
                let Some(call) = call else {
                    return ActiveExit::Shutdown;
                };
                let call = if dedup_drain_deadline.is_some()
                    && matches!(call, WorkerCall::Json { .. } | WorkerCall::BinaryUpload { .. })
                {
                    match try_forward_call_to_inbound(st, inbound_bidir, &peer.pc_id, call) {
                        Ok(()) => continue,
                        Err(unhandled) => unhandled,
                    }
                } else {
                    call
                };
                if let Some(exit) = handle_worker_call(
                    call,
                    st,
                    local,
                    peer,
                    link.mode,
                    link.caps,
                    link.bidir,
                    &mut last_synced_info,
                    &mut last_sent_active_jobs,
                    &mut last_active_jobs_sync_at,
                    &mut scheduler,
                    &mut offload,
                    in_flight,
                    &upgrade_notify,
                )
                .await
                {
                    return exit;
                }
            }
            term = async {
                terminal_feed
                    .as_mut()
                    .expect("guarded terminal feed")
                    .recv()
                    .await
            }, if terminal_feed.is_some() => {
                match term {
                    Ok(evt) => {
                        forward_local_terminal_event(
                            st,
                            peer,
                            &link.conn,
                            link.caps,
                            &mut scheduler,
                            &mut offload,
                            &evt,
                        );
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for snap in st.terminals.attached_sessions_snapshot() {
                            if snap
                                .connections
                                .binary_search_by(|id| id.as_str().cmp(link.conn.as_str()))
                                .is_ok()
                            {
                                let resync = TerminalEvent::Resync {
                                    root: snap.root,
                                    generation: snap.generation,
                                    peer_id: None,
                                };
                                forward_local_terminal_event(
                                    st,
                                    peer,
                                    &link.conn,
                                    link.caps,
                                    &mut scheduler,
                                    &mut offload,
                                    &resync,
                                );
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        terminal_feed = None;
                    }
                }
            }
            stream = async {
                stream_feed
                    .as_mut()
                    .expect("guarded stream feed")
                    .recv()
                    .await
            }, if stream_feed.is_some() => {
                match stream {
                    Ok(evt) => {
                        forward_local_stream_event(
                            st,
                            peer,
                            link.caps,
                            &mut scheduler,
                            &mut offload,
                            &evt,
                        );
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let lag = StreamEvent::lag_clear();
                        forward_local_stream_event(
                            st,
                            peer,
                            link.caps,
                            &mut scheduler,
                            &mut offload,
                            &lag,
                        );
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        stream_feed = None;
                    }
                }
            }
            _ = async {
                if let Some(deadline) = flush_deadline {
                    time::sleep_until(deadline).await;
                }
            }, if flush_deadline.is_some() => {
                for topic in coalescer.flush(Instant::now()) {
                    forward_local_event_topic(st, peer, link.caps, &mut scheduler, &topic);
                }
                if peer.role == "owner" {
                    sync_local_active_jobs_if_changed(
                        st,
                        link.caps,
                        &mut scheduler,
                        &mut last_sent_active_jobs,
                        &mut last_active_jobs_sync_at,
                        false,
                    );
                }
            }
            evt = async {
                event_feed.as_mut().expect("guarded event feed").recv().await
            }, if event_feed.is_some() => {
                match evt {
                    Ok(topic) => {
                        if let Some(immediate) = coalescer.push(&topic, Instant::now()) {
                            forward_local_event_topic(
                                st,
                                peer,
                                link.caps,
                                &mut scheduler,
                                &immediate,
                            );
                        }
                        if peer.role == "owner" {
                            sync_local_active_jobs_if_changed(
                                st,
                                link.caps,
                                &mut scheduler,
                                &mut last_sent_active_jobs,
                                &mut last_active_jobs_sync_at,
                                false,
                            );
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(immediate) = coalescer.push("*", Instant::now()) {
                            forward_local_event_topic(
                                st,
                                peer,
                                link.caps,
                                &mut scheduler,
                                &immediate,
                            );
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        event_feed = None;
                    }
                }
            }
            incoming = link.socket.next(), if !inbound_paused => {
                let Some(Ok(message)) = incoming else {
                    return ActiveExit::Disconnected;
                };
                last_recv = Instant::now();
                let now_inst = std::time::Instant::now();
                match message {
                    Message::Text(text) => {
                        if chunks::should_offload_bytes(text.len()) {
                            if !pending_inbound.push(QueuedClientInbound::TextRaw {
                                raw: text.to_string(),
                                at: now_inst,
                            }) {
                                return ActiveExit::Disconnected;
                            }
                            continue;
                        }
                        let Ok(val) = serde_json::from_str::<Value>(&text) else {
                            return ActiveExit::Disconnected;
                        };
                        match val.get("kind").and_then(Value::as_str) {
                            Some("ping") => {
                                if let Some(ts) = val["ts"].as_u64() {
                                    scheduler.push_raw_ws(
                                        Message::Text(json!({"kind": "pong", "ts": ts}).to_string().into()),
                                    );
                                }
                            }
                            Some("pong") => {}
                            Some("frame") => {
                                let Some(data) = val["data"].as_str() else {
                                    return ActiveExit::Disconnected;
                                };
                                if !chunks::should_offload_bytes(data.len())
                                    && pending_inbound.is_empty()
                                    && !inbound_decoding
                                    && let ClientCryptoState::Idle(crypto) = &mut crypto_state
                                {
                                    let stage1 = (|| -> Result<ClientInboundStage1> {
                                        let plain = crypto.channel.open_bytes(data)?;
                                        match chunks::receive_text_stage1(
                                            &mut crypto.receiver,
                                            &plain,
                                            link.caps,
                                            now_inst,
                                            TextDecodeScope::Client,
                                            AssembledDecodePolicy::DeferLarge,
                                        )? {
                                            TextInboundStage1::None => Ok(ClientInboundStage1::None),
                                            TextInboundStage1::Decoded(msg) => Ok(
                                                ClientInboundStage1::Decoded(ClientDecodedInbound::Json(msg)),
                                            ),
                                            TextInboundStage1::NeedsDecode(assembled) => {
                                                Ok(ClientInboundStage1::NeedsTextDecode(assembled))
                                            }
                                        }
                                    })();
                                    if apply_client_inbound_stage1(
                                        &ctx,
                                        peer,
                                        &mut scheduler,
                                        &mut offload,
                                        in_flight,
                                        &upgrade_notify,
                                        &mut inbound_decoding,
                                        stage1,
                                    )
                                    .await
                                    .is_err()
                                    {
                                        return ActiveExit::Disconnected;
                                    }
                                } else if !pending_inbound.push(QueuedClientInbound::TextData {
                                    data: data.to_owned(),
                                    at: now_inst,
                                }) {
                                    return ActiveExit::Disconnected;
                                }
                            }
                            _ => {}
                        }
                    }
                    Message::Binary(bytes) => {
                        if !chunks::should_offload_bytes(bytes.len())
                            && pending_inbound.is_empty()
                            && !inbound_decoding
                            && let ClientCryptoState::Idle(crypto) = &mut crypto_state
                        {
                            let stage1 = (|| -> Result<ClientInboundStage1> {
                                let plain = crypto.channel.open_binary_frame(&link.conn, &bytes)?;
                                match chunks::receive_binary_stage1(
                                    &mut crypto.receiver,
                                    &plain,
                                    link.caps,
                                    now_inst,
                                    AssembledDecodePolicy::DeferLarge,
                                )? {
                                    BinaryInboundStage1::None => Ok(ClientInboundStage1::None),
                                    BinaryInboundStage1::Decoded(BinaryPayload::Json(msg)) => Ok(
                                        ClientInboundStage1::Decoded(ClientDecodedInbound::Json(msg)),
                                    ),
                                    BinaryInboundStage1::Decoded(BinaryPayload::RpcResponse {
                                        id,
                                        payload,
                                    }) => Ok(ClientInboundStage1::Decoded(
                                        ClientDecodedInbound::BinaryRpcResponse { id, payload },
                                    )),
                                    BinaryInboundStage1::Decoded(BinaryPayload::RpcRequest {
                                        id,
                                        meta,
                                        payload,
                                    }) => {
                                        ensure!(link.bidir, "无效业务响应");
                                        Ok(ClientInboundStage1::Decoded(
                                            ClientDecodedInbound::BinaryRpcRequest {
                                                id,
                                                meta,
                                                payload,
                                            },
                                        ))
                                    }
                                    BinaryInboundStage1::NeedsDecode(assembled) => {
                                        Ok(ClientInboundStage1::NeedsBinaryDecode(assembled))
                                    }
                                }
                            })();
                            if apply_client_inbound_stage1(
                                &ctx,
                                peer,
                                &mut scheduler,
                                &mut offload,
                                in_flight,
                                &upgrade_notify,
                                &mut inbound_decoding,
                                stage1,
                            )
                            .await
                            .is_err()
                            {
                                return ActiveExit::Disconnected;
                            }
                        } else if !pending_inbound.push(QueuedClientInbound::Binary {
                            bytes: bytes.into(),
                            at: now_inst,
                        }) {
                            return ActiveExit::Disconnected;
                        }
                    }
                    Message::Ping(d) => {
                        scheduler.push_raw_ws(Message::Pong(d));
                    }
                    Message::Pong(_) => {}
                    Message::Close(_) => return ActiveExit::Disconnected,
                    _ => return ActiveExit::Disconnected,
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_worker_call(
    call: WorkerCall,
    st: &Arc<State>,
    local: &Arc<Mutex<LocalPeerIdentity>>,
    peer: &mut StoredPeer,
    link_mode: PeerLinkMode,
    caps: TransportCaps,
    bidir: bool,
    last_synced_info: &mut Option<Value>,
    last_sent_active_jobs: &mut usize,
    last_active_jobs_sync_at: &mut Instant,
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    in_flight: &mut HashMap<String, InFlightEntry>,
    upgrade_notify: &Notify,
) -> Option<ActiveExit> {
    match call {
        WorkerCall::Shutdown => return Some(ActiveExit::Shutdown),
        WorkerCall::Notice {
            notice_id,
            pc,
            notice,
        } => {
            if bidir && caps.notice {
                let dev = Device {
                    id: &peer.pc_id,
                    public_key: &peer.host_public_key,
                };
                if remote_storage::visible_topic(st, &dev, &notice.root).unwrap_or(false) {
                    queue_reverse_json(
                        scheduler,
                        offload,
                        caps,
                        json!({
                            "kind": "notice",
                            "id": notice_id,
                            "pc": pc,
                            "root": notice.root,
                            "req": notice.req,
                            "title": notice.title,
                            "body": notice.body,
                        }),
                    );
                }
            }
        }
        WorkerCall::RefreshConfig => {
            if let Ok(Some(fresh)) = load_single_peer_async(st, &peer.pc_id).await {
                *peer = fresh;
            } else {
                return Some(ActiveExit::Shutdown);
            }
            if peer.role == "owner" {
                let local_tk = load_local_device_ticket_async(st, &peer.pc_id).await;
                let info = local
                    .lock()
                    .expect("local identity lock poisoned")
                    .peer_info_json_with_ticket(&local_tk);
                let cur_active = st.active();
                if last_synced_info.as_ref() != Some(&info) || cur_active != *last_sent_active_jobs
                {
                    let _ = scheduler.queue_small_json(
                        caps,
                        PriorityClass::P0Control,
                        &json!({
                            "kind": "peer_sync",
                            "peer_info": &info,
                            "active_jobs": cur_active,
                        }),
                    );
                    *last_synced_info = Some(info);
                    *last_sent_active_jobs = cur_active;
                    *last_active_jobs_sync_at = Instant::now();
                }
            }
            if link_mode == PeerLinkMode::Relay {
                upgrade_notify.notify_one();
            }
        }
        WorkerCall::Json {
            id,
            route,
            body,
            priority,
            reply,
        } => {
            let payload = PendingRequestPayload::Json {
                route,
                body: Arc::new(body),
                priority,
            };
            match queue_inflight_entry(scheduler, offload, caps, &id, &payload) {
                Ok(()) => {
                    in_flight.insert(
                        id,
                        InFlightEntry {
                            payload,
                            reply,
                            sent_on_wire: true,
                        },
                    );
                }
                Err(err) => {
                    let _ = reply.send(Err(err));
                }
            }
        }
        WorkerCall::BinaryUpload {
            id,
            route,
            meta,
            bytes,
            reply,
        } => {
            let payload = PendingRequestPayload::BinaryUpload {
                route,
                meta: Arc::new(meta),
                bytes: Arc::new(bytes),
            };
            match queue_inflight_entry(scheduler, offload, caps, &id, &payload) {
                Ok(()) => {
                    in_flight.insert(
                        id,
                        InFlightEntry {
                            payload,
                            reply,
                            sent_on_wire: true,
                        },
                    );
                }
                Err(err) => {
                    let _ = reply.send(Err(err));
                }
            }
        }
    }
    None
}

fn queue_inflight_entry(
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    caps: TransportCaps,
    id: &str,
    payload: &PendingRequestPayload,
) -> Result<()> {
    match payload {
        PendingRequestPayload::Json {
            route,
            body,
            priority,
        } => {
            let prio = classify_rpc_priority(route, body, *priority);
            if chunks::is_large_json(body) {
                let id_owned = id.to_owned();
                let id_err = id.to_owned();
                let route_owned = route.clone();
                let body_shared = Arc::clone(body);
                offload.spawn_blocking_done(
                    move || {
                        let rpc = json!({
                            "id": &id_owned,
                            "route": &route_owned,
                            "body": body_shared.as_ref(),
                        });
                        ClientOffloadDone::OutboundEncoded {
                            id: id_owned,
                            priority: prio,
                            result: chunks::encode_json_outbound(&rpc, caps),
                        }
                    },
                    move |err| ClientOffloadDone::OutboundEncoded {
                        id: id_err,
                        priority: prio,
                        result: Err(err),
                    },
                );
                Ok(())
            } else {
                let rpc = json!({
                    "id": id,
                    "route": route,
                    "body": body.as_ref(),
                });
                scheduler.queue_small_json(caps, prio, &rpc)
            }
        }
        PendingRequestPayload::BinaryUpload { route, meta, bytes } => {
            if chunks::should_offload_bytes(bytes.len()) || chunks::is_large_json(meta) {
                let id_owned = id.to_owned();
                let id_err = id.to_owned();
                let route_owned = route.clone();
                let meta_shared = Arc::clone(meta);
                let bytes_shared = Arc::clone(bytes);
                offload.spawn_blocking_done(
                    move || {
                        let result = chunks::encode_client_binary_upload_outbound(
                            &id_owned,
                            &route_owned,
                            &meta_shared,
                            &bytes_shared,
                            caps,
                        );
                        ClientOffloadDone::OutboundEncoded {
                            id: id_owned,
                            priority: PriorityClass::P1Interactive,
                            result,
                        }
                    },
                    move |err| ClientOffloadDone::OutboundEncoded {
                        id: id_err,
                        priority: PriorityClass::P1Interactive,
                        result: Err(err),
                    },
                );
                Ok(())
            } else {
                let encoded =
                    chunks::encode_client_binary_upload_outbound(id, route, meta, bytes, caps)?;
                scheduler.push_encoded(PriorityClass::P1Interactive, encoded);
                Ok(())
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_client_inbound_stage1(
    ctx: &ActiveLinkCtx<'_>,
    peer: &mut StoredPeer,
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    in_flight: &mut HashMap<String, InFlightEntry>,
    upgrade_notify: &Notify,
    inbound_decoding: &mut bool,
    stage1: Result<ClientInboundStage1>,
) -> Result<()> {
    let caps = ctx.caps;
    let bidir = ctx.bidir;
    match stage1? {
        ClientInboundStage1::None => {}
        ClientInboundStage1::Ping(ts) => {
            scheduler.push_raw_ws(Message::Text(
                json!({"kind": "pong", "ts": ts}).to_string().into(),
            ));
        }
        ClientInboundStage1::Decoded(decoded) => {
            apply_client_decoded_inbound(
                ctx,
                peer,
                scheduler,
                offload,
                in_flight,
                upgrade_notify,
                decoded,
            )
            .await;
        }
        ClientInboundStage1::NeedsBinaryDecode(assembled) => {
            *inbound_decoding = true;
            offload.spawn_blocking_done(
                move || {
                    let result =
                        chunks::decode_binary_payload(&assembled, caps).and_then(|payload| {
                            match payload {
                                BinaryPayload::Json(msg) => Ok(ClientDecodedInbound::Json(msg)),
                                BinaryPayload::RpcResponse { id, payload } => {
                                    Ok(ClientDecodedInbound::BinaryRpcResponse { id, payload })
                                }
                                BinaryPayload::RpcRequest { id, meta, payload } => {
                                    ensure!(bidir, "无效业务响应");
                                    Ok(ClientDecodedInbound::BinaryRpcRequest { id, meta, payload })
                                }
                            }
                        });
                    ClientOffloadDone::InboundStage2 { result }
                },
                |err| ClientOffloadDone::InboundStage2 { result: Err(err) },
            );
        }
        ClientInboundStage1::NeedsTextDecode(assembled) => {
            *inbound_decoding = true;
            offload.spawn_blocking_done(
                move || {
                    let result =
                        chunks::decode_assembled_text(&assembled, caps, TextDecodeScope::Client)
                            .map(ClientDecodedInbound::Json);
                    ClientOffloadDone::InboundStage2 { result }
                },
                |err| ClientOffloadDone::InboundStage2 { result: Err(err) },
            );
        }
    }
    Ok(())
}

fn dispatch_worker_reverse_rpc(
    ctx: &ActiveLinkCtx<'_>,
    peer: &StoredPeer,
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    id: Value,
    route: String,
    body: Value,
    binary_payload: Option<Vec<u8>>,
) {
    let tx = ctx.reverse_reply_tx.clone();
    let immediate = dispatch_inbound_rpc(
        InboundRpcWork {
            device: peer.pc_id.clone(),
            key: peer.host_public_key.clone(),
            conn: ctx.conn.to_owned(),
            id,
            route,
            body,
            binary_payload,
            binary: ctx.caps.binary,
        },
        ctx.st,
        ctx.limits,
        ctx.idempotency,
        move |reply_id, result| async move {
            let _ = tx.send((reply_id, result)).await;
        },
    );
    if let Some((reply_id, result)) = immediate {
        queue_reverse_reply(scheduler, offload, ctx.caps, reply_id, result);
    }
}

async fn apply_client_decoded_inbound(
    ctx: &ActiveLinkCtx<'_>,
    peer: &mut StoredPeer,
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    in_flight: &mut HashMap<String, InFlightEntry>,
    upgrade_notify: &Notify,
    decoded: ClientDecodedInbound,
) {
    match decoded {
        ClientDecodedInbound::Json(msg) => {
            handle_inbound_json(ctx, peer, scheduler, offload, in_flight, upgrade_notify, msg)
                .await;
        }
        ClientDecodedInbound::BinaryRpcRequest { id, meta, payload } => {
            if !ctx.bidir {
                return;
            }
            match field(&meta, "route").map(str::to_owned) {
                Ok(route) => {
                    dispatch_worker_reverse_rpc(
                        ctx,
                        peer,
                        scheduler,
                        offload,
                        Value::String(id),
                        route,
                        meta,
                        Some(payload),
                    );
                }
                Err(err) => {
                    queue_reverse_reply(scheduler, offload, ctx.caps, Value::String(id), Err(err));
                }
            }
        }
        ClientDecodedInbound::BinaryRpcResponse { id, payload } => {
            if let Some(done) = in_flight.remove(&id) {
                let is_media = matches!(
                    &done.payload,
                    PendingRequestPayload::Json { route, .. } if route == "/attachments/media"
                );
                let st = Arc::clone(ctx.st);
                let reply = done.reply;
                tokio::spawn(async move {
                    let res = decode_binary_rpc_reply(&st, is_media, payload).await;
                    let _ = reply.send(res);
                });
            }
        }
    }
}

async fn handle_inbound_json(
    ctx: &ActiveLinkCtx<'_>,
    peer: &mut StoredPeer,
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    in_flight: &mut HashMap<String, InFlightEntry>,
    upgrade_notify: &Notify,
    mut msg: Value,
) {
    match msg.get("kind").and_then(Value::as_str) {
        Some("event") => {
            if let Some(topic) = msg["topic"].as_str().filter(|t| !t.is_empty()) {
                ctx.st.notify(&format!("peer:{}:{topic}", peer.pc_id));
                if !ctx.bidir && topic != "*" {
                    ctx.st.notify("*");
                }
            }
            return;
        }
        Some("notice") => {
            if let Some(nid) = msg["id"].as_str().filter(|s| !s.is_empty()) {
                let _ = scheduler.queue_small_json(
                    ctx.caps,
                    PriorityClass::P0Control,
                    &json!({"kind": "notice_ack", "id": nid, "handled": true}),
                );
            }
            ctx.st.notify(&format!("peer:{}:attention", peer.pc_id));
            if !ctx.bidir {
                ctx.st.notify("*");
            }
            return;
        }
        Some("terminal") => {
            if peer.role == "owner"
                && let Some(raw_event) = msg.get("event")
                && let Ok(event) =
                    serde_json::from_value::<crate::terminal::TerminalEvent>(raw_event.clone())
            {
                let _ = ctx
                    .st
                    .terminal_events
                    .send(event.with_peer_id(Some(peer.pc_id.clone())));
            }
            return;
        }
        Some("stream") => {
            if peer.role == "owner"
                && let Some(raw_event) = msg.get_mut("event").map(Value::take)
                && let Ok(event) =
                    serde_json::from_value::<crate::repo::stream::StreamEvent>(raw_event)
                && !event.root().is_empty()
                && !event.requirement().is_empty()
            {
                let _ = ctx
                    .st
                    .stream_events
                    .send(event.with_peer_id(Some(peer.pc_id.clone())));
            }
            return;
        }
        Some("peer_sync") => {
            if let Some(jobs_u64) = msg.get("active_jobs").and_then(Value::as_u64) {
                let jobs = usize::try_from(jobs_u64).unwrap_or(usize::MAX);
                let changed = {
                    let mut guard = ctx.status.lock().expect("worker status lock poisoned");
                    let diff = guard.active_jobs != jobs;
                    guard.active_jobs = jobs;
                    diff
                };
                if changed {
                    ctx.st.notify("remote");
                }
            }
            return;
        }
        Some("peer_intro_ack") => {
            if ctx.bidir
                && let Some(intro_peer_pc) = msg
                    .get("peer_pc")
                    .or_else(|| msg.get("peerPc"))
                    .and_then(Value::as_str)
                    .filter(|s| valid_id(s))
                    .map(str::to_owned)
            {
                let st_db = Arc::clone(ctx.st);
                let target_pc_id = peer.pc_id.clone();
                tokio::task::spawn_blocking(move || {
                    let _ = st_db.write_silent(|db| {
                        db.execute(
                            "DELETE FROM pending_outbound_intros
                             WHERE target_pc_id=? AND intro_peer_pc=?",
                            params![target_pc_id, intro_peer_pc],
                        )?;
                        Ok(())
                    });
                });
            }
            return;
        }
        Some("notice_ack" | "path_switch" | "presence") => {
            return;
        }
        Some("direct_endpoints") => {
            let urls: Vec<String> = msg["endpoints"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            item.as_str()
                                .or_else(|| item.get("url").and_then(Value::as_str))
                        })
                        .filter(|ep| validate_direct_ws_url(ep).is_ok())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if !urls.is_empty() {
                merge_advertised_endpoints(ctx.st, peer, &urls).await;
                if ctx.mode == PeerLinkMode::Relay {
                    upgrade_notify.notify_one();
                }
            }
            return;
        }
        Some("peer_intro") => {
            if peer.role == "owner"
                && let Ok(intro) =
                    serde_json::from_value::<PeerIntroduction>(msg["introduction"].clone())
                && intro.introducer_pc == peer.pc_id
                && verify_peer_introduction(&peer.host_public_key, &intro).is_ok()
            {
                let intro_peer_pc = intro.peer_pc.clone();
                let local_pc = ctx
                    .local
                    .lock()
                    .expect("local identity lock poisoned")
                    .pc_id
                    .clone();
                if insert_verified_introduction_async(ctx.st, ctx.intros, local_pc, intro)
                    .await
                    .is_ok()
                {
                    let _ = scheduler.queue_small_json(
                        ctx.caps,
                        PriorityClass::P0Control,
                        &json!({
                            "kind": "peer_intro_ack",
                            "peer_pc": intro_peer_pc,
                        }),
                    );
                }
            }
            return;
        }
        None | Some("rpc") => {
            if ctx.bidir && msg.get("route").is_some() {
                let valid_rpc_id = msg["id"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.len() <= 128)
                    || msg["id"].is_u64();
                if !valid_rpc_id {
                    return;
                }
                let rpc_id = msg["id"].take();
                match field(&msg, "route").map(str::to_owned) {
                    Ok(route) => {
                        let body = msg["body"].take();
                        dispatch_worker_reverse_rpc(
                            ctx, peer, scheduler, offload, rpc_id, route, body, None,
                        );
                    }
                    Err(err) => {
                        queue_reverse_reply(scheduler, offload, ctx.caps, rpc_id, Err(err));
                    }
                }
                return;
            }
        }
        _ => {}
    }

    if let Some(id_str) = msg.get("id").and_then(Value::as_str)
        && let Some(done) = in_flight.remove(id_str)
    {
        if let Some(err) = msg.get("error").and_then(Value::as_str) {
            let _ = done.reply.send(Err(anyhow!("{err}")));
        } else {
            let _ = done
                .reply
                .send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
        }
    }
}

fn gather_direct_candidates(
    peer: &StoredPeer,
    lan: &LanDiscovery,
    allow_cgnat_direct: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(lan_ep) = lan.endpoint_for(&peer.pc_id, &peer.host_public_key)
        && (allow_cgnat_direct || !is_cgnat_direct_url(&lan_ep))
    {
        out.push(lan_ep);
    }
    for ep in &peer.direct_endpoints {
        if !out.contains(ep)
            && validate_direct_ws_url(ep).is_ok()
            && (allow_cgnat_direct || !is_cgnat_direct_url(ep))
        {
            out.push(ep.clone());
        }
    }
    out
}

async fn load_single_peer_async(st: &Arc<State>, pc_id: &str) -> Result<Option<StoredPeer>> {
    let st = st.clone();
    let pc_id = pc_id.to_owned();
    tokio::task::spawn_blocking(move || load_single_peer(&st, &pc_id))
        .await
        .context("读取远端节点配置任务异常")?
}

async fn load_local_device_ticket_async(st: &Arc<State>, peer_pc_id: &str) -> String {
    let st = st.clone();
    let peer_pc_id = peer_pc_id.to_owned();
    tokio::task::spawn_blocking(move || load_local_device_ticket(&st, &peer_pc_id))
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

async fn persist_peer_client_ticket(st: &Arc<State>, peer: &mut StoredPeer, ticket: String) {
    if decode::<32>(&ticket).is_err() || peer.client_ticket == ticket {
        return;
    }
    peer.client_ticket = ticket.clone();
    let st = st.clone();
    let pc_id = peer.pc_id.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = st.write_silent(|db| {
            db.execute(
                "UPDATE remote_peers SET client_ticket=? WHERE pc_id=?",
                params![ticket, pc_id],
            )?;
            Ok(())
        });
    })
    .await;
}

async fn insert_verified_introduction_async(
    st: &Arc<State>,
    intros: &Arc<Mutex<HashMap<String, PeerIntroduction>>>,
    local_pc: String,
    intro: PeerIntroduction,
) -> Result<()> {
    let st = st.clone();
    let intros = intros.clone();
    tokio::task::spawn_blocking(move || insert_verified_introduction(&st, &intros, &local_pc, intro))
        .await
        .context("保存节点引荐记录任务异常")?
}

async fn merge_advertised_endpoints(st: &Arc<State>, peer: &mut StoredPeer, advertised: &[String]) {
    if advertised.is_empty() {
        return;
    }
    let mut next = Vec::with_capacity(advertised.len().min(MAX_STORED_DIRECT_ENDPOINTS));
    for ep in advertised {
        if validate_direct_ws_url(ep).is_ok() && !next.contains(ep) {
            next.push(ep.clone());
            if next.len() >= MAX_STORED_DIRECT_ENDPOINTS {
                break;
            }
        }
    }
    if next.is_empty() {
        return;
    }
    if next != peer.direct_endpoints {
        peer.direct_endpoints = next;
        if let Ok(eps_json) = serde_json::to_string(&peer.direct_endpoints) {
            let st = st.clone();
            let pc_id = peer.pc_id.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = st.write_silent(|db| {
                    db.execute(
                        "UPDATE remote_peers SET direct_endpoints=? WHERE pc_id=?",
                        params![eps_json, pc_id],
                    )?;
                    Ok(())
                });
            })
            .await;
        }
    }
}

async fn touch_peer_last_seen(st: &Arc<State>, pc_id: &str) {
    let st = st.clone();
    let pc_id = pc_id.to_owned();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = st.write_silent(|db| {
            db.execute(
                "UPDATE remote_peers SET last_seen_at=? WHERE pc_id=?",
                params![now(), pc_id],
            )?;
            Ok(())
        });
    })
    .await;
}

fn set_worker_status(
    st: &State,
    status: &Mutex<WorkerStatus>,
    link: Option<&EstablishedClientLink>,
) {
    let changed = {
        let mut guard = status.lock().expect("worker status lock poisoned");
        let connection_id = link.map(|link| link.conn.clone());
        let diff = guard.connection_id != connection_id || guard.revoked;
        if guard.connection_id != connection_id {
            guard.active_jobs = 0;
        }
        guard.connection_id = connection_id;
        guard.link_mode = link.map_or(PeerLinkMode::Offline, |link| link.mode);
        guard.active_endpoint = link.map(|link| link.endpoint.clone());
        guard.rtt_ms = link.map(|link| link.rtt_ms);
        guard.attempted = true;
        guard.revoked = false;
        diff
    };
    if changed {
        st.notify("remote");
        if link.is_none() {
            st.notify("*");
        }
    }
}

fn set_worker_standby(st: &State, status: &Mutex<WorkerStatus>) {
    let changed = {
        let mut guard = status.lock().expect("worker status lock poisoned");
        let diff = guard.connection_id.is_some()
            || guard.link_mode != PeerLinkMode::Offline
            || guard.revoked;
        guard.connection_id = None;
        guard.link_mode = PeerLinkMode::Offline;
        guard.active_endpoint = None;
        guard.rtt_ms = None;
        guard.attempted = true;
        guard.revoked = false;
        guard.active_jobs = 0;
        diff
    };
    if changed {
        st.notify("remote");
    }
}

fn set_worker_revoked(st: &State, status: &Mutex<WorkerStatus>) {
    let changed = {
        let mut guard = status.lock().expect("worker status lock poisoned");
        let diff = !guard.revoked || guard.link_mode != PeerLinkMode::Offline;
        guard.connection_id = None;
        guard.link_mode = PeerLinkMode::Offline;
        guard.active_endpoint = None;
        guard.rtt_ms = None;
        guard.attempted = true;
        guard.revoked = true;
        guard.active_jobs = 0;
        diff
    };
    if changed {
        st.notify("remote");
        st.notify("*");
    }
}

fn clear_worker_revoked(st: &State, status: &Mutex<WorkerStatus>) {
    let changed = {
        let mut guard = status.lock().expect("worker status lock poisoned");
        let diff = guard.revoked;
        guard.revoked = false;
        diff
    };
    if changed {
        st.notify("remote");
    }
}

pub(crate) fn is_replayable_route(route: &str, body: &Value) -> bool {
    match route {
        "/projects"
        | "/open"
        | "/snapshot"
        | "/skills"
        | "/system"
        | "/quota"
        | "/agent-options"
        | "/peers/overview"
        | "/sessions/search"
        | "/retrospective"
        | "/attachments/preview"
        | "/attachments/media"
        | "/handoff/negotiate"
        | "/handoff/status"
        | crate::repo::memory_routes::LIST_ROUTE
        | crate::repo::memory_routes::EXPORT_MARKDOWN_ROUTE
        | crate::repo::canvas::LIST_ROUTE
        | crate::repo::canvas::GET_ROUTE => true,
        r if crate::github::is_replayable_route(r) => true,
        route if crate::repo::git::is_replayable_route(route) => true,
        crate::repo::canvas::STATE_ROUTE => body.get("state").is_none(),
        "/coordinator" => body.get("action").and_then(Value::as_str) == Some("diff"),
        _ => false,
    }
}

fn fail_sent_non_replayable_in_flight(
    in_flight: &mut HashMap<String, InFlightEntry>,
    reason: &str,
) {
    let stale_ids: Vec<(String, bool)> = in_flight
        .iter()
        .filter_map(|(id, entry)| {
            if !entry.sent_on_wire {
                return None;
            }
            match &entry.payload {
                PendingRequestPayload::Json { route, body, .. }
                    if is_replayable_route(route, body) =>
                {
                    None
                }
                PendingRequestPayload::Json { route, .. } => {
                    Some((id.clone(), route == "/terminal/input"))
                }
                PendingRequestPayload::BinaryUpload { .. } => Some((id.clone(), false)),
            }
        })
        .collect();
    for (id, is_terminal_input) in stale_ids {
        if let Some(entry) = in_flight.remove(&id) {
            let msg = if is_terminal_input {
                format!("远端终端连接已断开，输入未重放 ({reason})")
            } else {
                format!("远端连接中断，写操作未自动重放 ({reason})")
            };
            let _ = entry.reply.send(Err(anyhow!("{msg}")));
        }
    }
}

fn fail_non_replayable_in_flight(in_flight: &mut HashMap<String, InFlightEntry>, reason: &str) {
    let stale_ids: Vec<(String, bool)> = in_flight
        .iter()
        .filter_map(|(id, entry)| match &entry.payload {
            PendingRequestPayload::Json { route, body, .. }
                if is_replayable_route(route, body) =>
            {
                None
            }
            PendingRequestPayload::Json { route, .. } => {
                Some((id.clone(), route == "/terminal/input"))
            }
            PendingRequestPayload::BinaryUpload { .. } => Some((id.clone(), false)),
        })
        .collect();
    for (id, is_terminal_input) in stale_ids {
        if let Some(entry) = in_flight.remove(&id) {
            let msg = if is_terminal_input {
                format!("远端终端连接已断开，输入未重放 ({reason})")
            } else {
                format!("远端连接中断，写操作未自动重放 ({reason})")
            };
            let _ = entry.reply.send(Err(anyhow!("{msg}")));
        }
    }
}

fn fail_all_in_flight(in_flight: &mut HashMap<String, InFlightEntry>, reason: &str) {
    for (_, entry) in in_flight.drain() {
        let _ = entry
            .reply
            .send(Err(anyhow!("远端 PC 当前离线 ({reason})")));
    }
}
