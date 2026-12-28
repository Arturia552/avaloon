use super::super::{
    chunks::{
        self, AssembledDecodePolicy, BinaryInboundStage1, EncodedOutbound, SinglePlaintext,
        TextDecodeScope, TextInboundStage1, TrackedOutboundStream,
    },
    room::{
        PENDING_INBOUND_MAX_BYTES, PENDING_INBOUND_MAX_FRAMES, PENDING_INBOUND_PAUSE_BYTES,
        PENDING_INBOUND_PAUSE_FRAMES,
    },
};
use super::*;

struct EstablishedClientLink {
    socket: WsSocket,
    conn: String,
    channel: Option<ClientChannel>,
    caps: TransportCaps,
    mode: PeerLinkMode,
    endpoint: String,
    rtt_ms: u64,
    advertised_direct: Vec<String>,
}

async fn establish_authenticated_link(
    local: &LocalPeerIdentity,
    peer: &StoredPeer,
    endpoint: &str,
    mode: PeerLinkMode,
    timeout_dur: Duration,
) -> Result<EstablishedClientLink> {
    let started = Instant::now();
    let conn = random_hex(16)?;
    let ws_url = if mode == PeerLinkMode::Direct || endpoint.starts_with("ws://") {
        build_direct_client_ws_url(endpoint, &peer.pc_id, &conn)?
    } else {
        build_client_ws_url(endpoint, &peer.pc_id, &conn)?
    };

    time::timeout(timeout_dur, async {
        let (mut socket, server_binary) =
            dial_ws(&ws_url, &peer.client_ticket, timeout_dur).await?;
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
            "peer_info": local.peer_info_json(),
        });
        let proof_wire = est.channel_mut().seal_frame_wire(&conn, &proof)?;
        socket.send(Message::Text(proof_wire.into())).await?;

        let auth_reply = recv_encrypted_control(&mut socket, est.channel_mut()).await?;
        ensure!(auth_reply["kind"] == "auth_ok", "远端主机未授权此连接");
        let negotiated = local_caps.intersect(TransportCaps::from_json(&auth_reply));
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

        let rtt_ms = started.elapsed().as_millis() as u64;
        Ok(EstablishedClientLink {
            socket,
            conn,
            channel: Some(est.into_channel()),
            caps: negotiated,
            mode,
            endpoint: endpoint.to_owned(),
            rtt_ms,
            advertised_direct,
        })
    })
    .await
    .map_err(|_| anyhow!("连接节点超时: {endpoint}"))?
}

async fn probe_best_direct_link(
    local: &LocalPeerIdentity,
    peer: &StoredPeer,
    candidates: &[String],
) -> Option<EstablishedClientLink> {
    if candidates.is_empty() {
        return None;
    }
    let (tx, mut rx) = mpsc::channel::<EstablishedClientLink>(candidates.len().max(1));
    let mut handles = Vec::with_capacity(candidates.len());
    for ep in candidates {
        let local_c = local.clone();
        let peer_c = peer.clone();
        let ep_c = ep.clone();
        let tx_c = tx.clone();
        handles.push(tokio::spawn(async move {
            if let Ok(link) = establish_authenticated_link(
                &local_c,
                &peer_c,
                &ep_c,
                PeerLinkMode::Direct,
                DIRECT_PROBE_TIMEOUT,
            )
            .await
            {
                let _ = tx_c.send(link).await;
            }
        }));
    }
    drop(tx);
    let winner = time::timeout(DIRECT_PROBE_TIMEOUT + Duration::from_millis(50), rx.recv())
        .await
        .ok()
        .flatten();
    for h in handles {
        h.abort();
    }
    winner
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
    p1: VecDeque<SinglePlaintext>,
    p2: VecDeque<ClientBulkItem>,
}

impl OutboundClientScheduler {
    fn push_raw_ws(&mut self, msg: Message) {
        self.raw_control.push_back(msg);
    }

    fn pop_raw_ws(&mut self) -> Option<Message> {
        self.raw_control.pop_front()
    }

    fn push_encoded(&mut self, priority: PriorityClass, encoded: EncodedOutbound) {
        match encoded {
            EncodedOutbound::Single(single) => match priority {
                PriorityClass::P0Control => self.p0.push_back(single),
                PriorityClass::P1Interactive => self.p1.push_back(single),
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
        if let Some(single) = self.p1.pop_front() {
            return Some(NextClientPlaintext::Single(single));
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
    BinaryRpcResponse { id: String, payload: Vec<u8> },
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
                BinaryInboundStage1::Decoded(BinaryPayload::RpcRequest { .. }) => {
                    bail!("无效业务响应")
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

pub(super) async fn run_peer_worker(
    st: Arc<State>,
    local: Arc<Mutex<LocalPeerIdentity>>,
    lan: Arc<LanDiscovery>,
    intros: Arc<Mutex<HashMap<String, PeerIntroduction>>>,
    pc_id: String,
    status: Arc<Mutex<WorkerStatus>>,
    mut rx: mpsc::Receiver<WorkerCall>,
) {
    let mut in_flight: HashMap<String, InFlightEntry> = HashMap::new();
    let mut path_generation = 0u64;
    let mut backoff_idx = 0usize;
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
        let direct_candidates = gather_direct_candidates(&peer, &lan);

        let established = if let Some(direct_link) =
            probe_best_direct_link(&local_snap, &peer, &direct_candidates).await
        {
            Some(direct_link)
        } else if !peer.relay_url.is_empty() {
            establish_authenticated_link(
                &local_snap,
                &peer,
                &peer.relay_url,
                PeerLinkMode::Relay,
                RELAY_CONNECT_TIMEOUT,
            )
            .await
            .ok()
        } else {
            None
        };

        let Some(mut link) = established else {
            fail_all_in_flight(&mut in_flight, "远端 PC 当前离线");
            set_worker_status(&st, &status, None);

            let wait = backoff_delays[backoff_idx.min(backoff_delays.len() - 1)];
            backoff_idx = (backoff_idx + 1).min(backoff_delays.len() - 1);
            let retry_sleep = time::sleep(wait);
            tokio::select! {
                _ = retry_sleep => {}
                call = rx.recv() => {
                    match call {
                        None | Some(WorkerCall::Shutdown) => {
                            fail_all_in_flight(&mut in_flight, "连接池已关闭");
                            return;
                        }
                        Some(WorkerCall::RefreshConfig) => {
                            backoff_idx = 0;
                        }
                        Some(WorkerCall::Json { id, route, body, priority, reply }) => {
                            if is_non_replayable_route(&route) {
                                let _ = reply.send(Err(anyhow!("远端 PC 当前离线")));
                            } else {
                                in_flight.insert(id, InFlightEntry {
                                    payload: PendingRequestPayload::Json {
                                        route,
                                        body: Arc::new(body),
                                        priority,
                                    },
                                    reply,
                                });
                            }
                            backoff_idx = 0;
                        }
                        Some(WorkerCall::BinaryUpload { id, route, meta, bytes, reply }) => {
                            in_flight.insert(id, InFlightEntry {
                                payload: PendingRequestPayload::BinaryUpload {
                                    route,
                                    meta: Arc::new(meta),
                                    bytes: Arc::new(bytes),
                                },
                                reply,
                            });
                            backoff_idx = 0;
                        }
                    }
                }
            }
            continue;
        };

        backoff_idx = 0;
        loop {
            path_generation = path_generation.wrapping_add(1);
            let current_gen = path_generation;
            merge_advertised_endpoints(&st, &mut peer, &link.advertised_direct).await;
            touch_peer_last_seen(&st, &peer.pc_id).await;
            set_worker_status(&st, &status, Some(&link));
            st.notify(&format!("peer:{}:*", peer.pc_id));

            let mut switched_link: Option<EstablishedClientLink> = None;
            let exit = drive_active_link(
                &st,
                &local,
                &lan,
                &intros,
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
                    // Seamless multipath fallback: if Direct WS dropped and Relay is configured,
                    // immediately reconnect via Relay without dropping in_flight RPCs!
                    if link.mode == PeerLinkMode::Direct && !peer.relay_url.is_empty() {
                        let local_now = local.lock().expect("local identity lock poisoned").clone();
                        if let Ok(relay_link) = establish_authenticated_link(
                            &local_now,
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
    PathSwitched,
    Disconnected,
}

#[allow(clippy::too_many_arguments)]
async fn drive_active_link(
    st: &Arc<State>,
    local: &Arc<Mutex<LocalPeerIdentity>>,
    lan: &Arc<LanDiscovery>,
    intros: &Arc<Mutex<HashMap<String, PeerIntroduction>>>,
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
    let mut crypto_state = ClientCryptoState::Idle(Box::new(ClientCryptoBox {
        channel,
        receiver: Receiver::new(),
    }));
    let mut scheduler = OutboundClientScheduler::default();
    let mut offload = ClientOffloadChannel::new();
    let mut pending_inbound = ClientInboundQueue::default();
    let mut inbound_decoding = false;
    let mut ready_encrypted_wire: Option<Message> = None;

    // Announce path_switch on Direct upgrade and sync our own owner_pc direct endpoints.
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
    if peer.role == "owner" {
        let info = local
            .lock()
            .expect("local identity lock poisoned")
            .peer_info_json();
        let _ = scheduler.queue_small_json(
            link.caps,
            PriorityClass::P0Control,
            &json!({
                "kind": "peer_sync",
                "peer_info": &info,
            }),
        );
        last_synced_info = Some(info);
    }
    let _ = scheduler.queue_small_json(
        link.caps,
        PriorityClass::P0Control,
        &json!({"kind": "presence", "active": true}),
    );

    fail_non_replayable_in_flight(in_flight, "链路已切换");
    let pending_ids: Vec<String> = in_flight.keys().cloned().collect();
    for id in pending_ids {
        if let Some(entry) = in_flight.get_mut(&id) {
            if entry.reply.is_closed() {
                in_flight.remove(&id);
                continue;
            }
            if let Err(err) =
                queue_inflight_entry(&mut scheduler, &mut offload, link.caps, &id, &entry.payload)
                && let Some(failed) = in_flight.remove(&id)
            {
                let _ = failed.reply.send(Err(err));
            }
        }
    }

    let (upgrade_tx, mut upgrade_rx) = mpsc::channel::<EstablishedClientLink>(1);
    let upgrade_notify = Arc::new(Notify::new());
    if link.mode == PeerLinkMode::Relay && !gather_direct_candidates(peer, lan).is_empty() {
        upgrade_notify.notify_one();
    }
    let mut probing_upgrade = false;

    let mut last_recv = Instant::now();
    let mut heartbeat = time::interval_at(
        last_recv + Duration::from_secs(workbench_protocol::HEARTBEAT_SECS),
        Duration::from_secs(workbench_protocol::HEARTBEAT_SECS),
    );
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    let mut upgrade_tick =
        time::interval_at(last_recv + Duration::from_secs(10), Duration::from_secs(10));
    upgrade_tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);

    loop {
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
                if let Some(exit) = handle_worker_call(
                    call,
                    st,
                    local,
                    peer,
                    link.mode,
                    link.caps,
                    &mut last_synced_info,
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
                    offload.spawn_blocking_done(
                        move || {
                            let mut crypto = crypto;
                            let result = run_client_inbound_stage1(
                                &mut crypto,
                                &conn,
                                caps,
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
                            queued,
                            AssembledDecodePolicy::DeferLarge,
                        )
                    };
                    if apply_client_inbound_stage1(
                        st,
                        intros,
                        peer,
                        link.mode,
                        link.caps,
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
        tokio::select! {
            biased;
            _ = time::sleep_until(last_recv + Duration::from_secs(workbench_protocol::DISCONNECT_SECS)) => {
                return ActiveExit::Disconnected;
            }
            Some(upgraded) = upgrade_rx.recv() => {
                probing_upgrade = false;
                if link.mode == PeerLinkMode::Relay {
                    *switched_link = Some(upgraded);
                    return ActiveExit::PathSwitched;
                }
            }
            _ = upgrade_notify.notified(), if link.mode == PeerLinkMode::Relay && !probing_upgrade => {
                let candidates = gather_direct_candidates(peer, lan);
                if !candidates.is_empty() {
                    probing_upgrade = true;
                    let local_c = local.lock().expect("local identity lock poisoned").clone();
                    let peer_c = peer.clone();
                    let tx_c = upgrade_tx.clone();
                    tokio::spawn(async move {
                        if let Some(direct_link) = probe_best_direct_link(&local_c, &peer_c, &candidates).await {
                            let _ = tx_c.send(direct_link).await;
                        }
                    });
                }
            }
            _ = upgrade_tick.tick(), if link.mode == PeerLinkMode::Relay && !probing_upgrade => {
                upgrade_notify.notify_one();
            }
            _ = heartbeat.tick() => {
                if let ClientCryptoState::Idle(crypto) = &mut crypto_state {
                    crypto.receiver.expire(std::time::Instant::now());
                }
                scheduler.push_raw_ws(
                    Message::Text(json!({"kind": "ping", "ts": now()}).to_string().into()),
                );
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
                            st,
                            intros,
                            peer,
                            link.mode,
                            link.caps,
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
                            st,
                            intros,
                            peer,
                            link.mode,
                            link.caps,
                            &mut scheduler,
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
                if let Some(exit) = handle_worker_call(
                    call,
                    st,
                    local,
                    peer,
                    link.mode,
                    link.caps,
                    &mut last_synced_info,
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
                                        st,
                                        intros,
                                        peer,
                                        link.mode,
                                        link.caps,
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
                                    BinaryInboundStage1::Decoded(BinaryPayload::RpcRequest { .. }) => {
                                        bail!("无效业务响应")
                                    }
                                    BinaryInboundStage1::NeedsDecode(assembled) => {
                                        Ok(ClientInboundStage1::NeedsBinaryDecode(assembled))
                                    }
                                }
                            })();
                            if apply_client_inbound_stage1(
                                st,
                                intros,
                                peer,
                                link.mode,
                                link.caps,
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
    last_synced_info: &mut Option<Value>,
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    in_flight: &mut HashMap<String, InFlightEntry>,
    upgrade_notify: &Notify,
) -> Option<ActiveExit> {
    match call {
        WorkerCall::Shutdown => return Some(ActiveExit::Shutdown),
        WorkerCall::RefreshConfig => {
            if let Ok(Some(fresh)) = load_single_peer_async(st, &peer.pc_id).await {
                *peer = fresh;
            } else {
                return Some(ActiveExit::Shutdown);
            }
            if peer.role == "owner" {
                let info = local
                    .lock()
                    .expect("local identity lock poisoned")
                    .peer_info_json();
                if last_synced_info.as_ref() != Some(&info) {
                    let _ = scheduler.queue_small_json(
                        caps,
                        PriorityClass::P0Control,
                        &json!({
                            "kind": "peer_sync",
                            "peer_info": &info,
                        }),
                    );
                    *last_synced_info = Some(info);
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
                    in_flight.insert(id, InFlightEntry { payload, reply });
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
                    in_flight.insert(id, InFlightEntry { payload, reply });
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
    st: &Arc<State>,
    intros: &Arc<Mutex<HashMap<String, PeerIntroduction>>>,
    peer: &mut StoredPeer,
    link_mode: PeerLinkMode,
    caps: TransportCaps,
    scheduler: &mut OutboundClientScheduler,
    offload: &mut ClientOffloadChannel,
    in_flight: &mut HashMap<String, InFlightEntry>,
    upgrade_notify: &Notify,
    inbound_decoding: &mut bool,
    stage1: Result<ClientInboundStage1>,
) -> Result<()> {
    match stage1? {
        ClientInboundStage1::None => {}
        ClientInboundStage1::Ping(ts) => {
            scheduler.push_raw_ws(Message::Text(
                json!({"kind": "pong", "ts": ts}).to_string().into(),
            ));
        }
        ClientInboundStage1::Decoded(decoded) => {
            apply_client_decoded_inbound(
                st,
                intros,
                peer,
                link_mode,
                caps,
                scheduler,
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
                                BinaryPayload::RpcRequest { .. } => bail!("无效业务响应"),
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

#[allow(clippy::too_many_arguments)]
async fn apply_client_decoded_inbound(
    st: &Arc<State>,
    intros: &Arc<Mutex<HashMap<String, PeerIntroduction>>>,
    peer: &mut StoredPeer,
    link_mode: PeerLinkMode,
    caps: TransportCaps,
    scheduler: &mut OutboundClientScheduler,
    in_flight: &mut HashMap<String, InFlightEntry>,
    upgrade_notify: &Notify,
    decoded: ClientDecodedInbound,
) {
    match decoded {
        ClientDecodedInbound::Json(msg) => {
            handle_inbound_json(
                st,
                intros,
                peer,
                link_mode,
                caps,
                scheduler,
                in_flight,
                upgrade_notify,
                msg,
            )
            .await;
        }
        ClientDecodedInbound::BinaryRpcResponse { id, payload } => {
            if let Some(done) = in_flight.remove(&id) {
                let is_media = matches!(
                    &done.payload,
                    PendingRequestPayload::Json { route, .. } if route == "/attachments/media"
                );
                if is_media {
                    let st = Arc::clone(st);
                    let reply = done.reply;
                    tokio::spawn(async move {
                        let res = tokio::task::spawn_blocking(move || -> Result<Value> {
                            let (mime, raw_bytes) = crate::files::unpack_binary_media(&payload)?;
                            let (_, url) =
                                crate::files::cache_media_preview_bytes(&st, mime, raw_bytes)?;
                            Ok(json!({
                                "mime": mime,
                                "bytes": i64::try_from(raw_bytes.len())?,
                                "url": url,
                            }))
                        })
                        .await
                        .map_err(|e| anyhow!("写入媒体预览缓存任务异常: {e}"))
                        .and_then(|inner| inner);
                        let _ = reply.send(res);
                    });
                } else {
                    let reply = done.reply;
                    if chunks::should_offload_bytes(payload.len()) {
                        tokio::spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                json!({ "binaryBase64": base64_encode(&payload) })
                            })
                            .await
                            .map_err(|e| anyhow!("编码二进制响应任务异常: {e}"));
                            let _ = reply.send(res);
                        });
                    } else {
                        let _ = reply.send(Ok(json!({
                            "binaryBase64": base64_encode(&payload),
                        })));
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_inbound_json(
    st: &Arc<State>,
    intros: &Arc<Mutex<HashMap<String, PeerIntroduction>>>,
    peer: &mut StoredPeer,
    link_mode: PeerLinkMode,
    caps: TransportCaps,
    scheduler: &mut OutboundClientScheduler,
    in_flight: &mut HashMap<String, InFlightEntry>,
    upgrade_notify: &Notify,
    mut msg: Value,
) {
    match msg.get("kind").and_then(Value::as_str) {
        Some("event") => {
            if let Some(topic) = msg["topic"].as_str().filter(|t| !t.is_empty()) {
                st.notify(&format!("peer:{}:{topic}", peer.pc_id));
                if topic != "*" {
                    st.notify("*");
                }
            }
            return;
        }
        Some("notice") => {
            if let Some(nid) = msg["id"].as_str().filter(|s| !s.is_empty()) {
                let _ = scheduler.queue_small_json(
                    caps,
                    PriorityClass::P0Control,
                    &json!({"kind": "notice_ack", "id": nid, "handled": true}),
                );
            }
            st.notify(&format!("peer:{}:attention", peer.pc_id));
            st.notify("*");
            return;
        }
        Some("terminal") => {
            if peer.role == "owner"
                && let Some(raw_event) = msg.get("event")
                && let Ok(event) =
                    serde_json::from_value::<crate::terminal::TerminalEvent>(raw_event.clone())
            {
                let _ = st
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
                let _ = st
                    .stream_events
                    .send(event.with_peer_id(Some(peer.pc_id.clone())));
            }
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
                merge_advertised_endpoints(st, peer, &urls).await;
                if link_mode == PeerLinkMode::Relay {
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
                insert_verified_introduction_async(st, intros, intro).await;
            }
            return;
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

fn gather_direct_candidates(peer: &StoredPeer, lan: &LanDiscovery) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(lan_ep) = lan.endpoint_for(&peer.pc_id, &peer.host_public_key) {
        out.push(lan_ep);
    }
    for ep in &peer.direct_endpoints {
        if !out.contains(ep) && validate_direct_ws_url(ep).is_ok() {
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

async fn insert_verified_introduction_async(
    st: &Arc<State>,
    intros: &Arc<Mutex<HashMap<String, PeerIntroduction>>>,
    intro: PeerIntroduction,
) {
    let st = st.clone();
    let intros = intros.clone();
    let _ = tokio::task::spawn_blocking(move || {
        insert_verified_introduction(&st, &intros, intro);
    })
    .await;
}

async fn merge_advertised_endpoints(st: &Arc<State>, peer: &mut StoredPeer, advertised: &[String]) {
    if advertised.is_empty() {
        return;
    }
    let mut merged = Vec::new();
    for ep in advertised.iter().chain(peer.direct_endpoints.iter()) {
        if validate_direct_ws_url(ep).is_ok() && !merged.contains(ep) {
            merged.push(ep.clone());
        }
    }
    if merged != peer.direct_endpoints {
        peer.direct_endpoints = merged;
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
        let diff = guard.connection_id != connection_id;
        guard.connection_id = connection_id;
        guard.link_mode = link.map_or(PeerLinkMode::Offline, |link| link.mode);
        guard.active_endpoint = link.map(|link| link.endpoint.clone());
        guard.rtt_ms = link.map(|link| link.rtt_ms);
        guard.attempted = true;
        diff
    };
    if changed {
        st.notify("remote");
        if link.is_none() {
            st.notify("*");
        }
    }
}

fn is_non_replayable_route(route: &str) -> bool {
    route == "/terminal/input"
}

fn fail_non_replayable_in_flight(in_flight: &mut HashMap<String, InFlightEntry>, reason: &str) {
    let stale_ids: Vec<String> = in_flight
        .iter()
        .filter_map(|(id, entry)| match &entry.payload {
            PendingRequestPayload::Json { route, .. } if is_non_replayable_route(route) => {
                Some(id.clone())
            }
            _ => None,
        })
        .collect();
    for id in stale_ids {
        if let Some(entry) = in_flight.remove(&id) {
            let _ = entry
                .reply
                .send(Err(anyhow!("远端终端连接已断开，输入未重放 ({reason})")));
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
