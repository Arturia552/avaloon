use super::{
    chunks::{FRAME, PriorityClass, PriorityQueue, classify_json_priority},
    config::{Config, IngressTickets},
    crypto::{decode, is_cgnat_ipv4, valid_id},
};
use crate::state::now;
use anyhow::{Context, Result};
use avaloon_protocol::AuthMode;
use futures_util::{Sink, SinkExt, StreamExt, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
    time::{self, Instant},
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{Callback, ErrorResponse, Request, Response},
        http::StatusCode,
        protocol::WebSocketConfig,
    },
};
use url::Url;

pub(crate) const MAX_DIRECT_PEERS: usize = 32;
pub(super) const DIRECT_OUTBOUND_QUEUE_LIMIT: usize = 512;
pub(super) const DIRECT_OUTBOUND_MAX_BYTES: usize = 64 * 1024 * 1024;
const PROBE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const DIRECT_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const DIRECT_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const PAIR_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) enum DirectInbound {
    Connected {
        conn: String,
        sender: DirectPeerSender,
        lan_pair_only: bool,
    },
    Disconnected {
        conn: String,
    },
    Text {
        value: Value,
    },
    Binary {
        bytes: Vec<u8>,
    },
}

enum DirectEnqueue {
    Enqueued,
    Overflowed,
    Closed,
}

pub(super) struct DirectPeerQueue {
    queue: PriorityQueue<(Message, usize)>,
    queued_bytes: usize,
    max_messages: usize,
    max_bytes: usize,
    write_timeout: Duration,
    closed: bool,
}

impl DirectPeerQueue {
    fn new(max_messages: usize, max_bytes: usize) -> Self {
        Self {
            queue: PriorityQueue::new(),
            queued_bytes: 0,
            max_messages,
            max_bytes,
            write_timeout: DIRECT_WRITE_TIMEOUT,
            closed: false,
        }
    }

    fn push(&mut self, priority: PriorityClass, msg: Message) -> DirectEnqueue {
        if self.closed {
            return DirectEnqueue::Closed;
        }
        if msg.is_close() {
            self.queue.push(priority, (msg, 0));
            return DirectEnqueue::Enqueued;
        }
        let bytes = msg.len();
        if self.queue.len() >= self.max_messages
            || self.queued_bytes.saturating_add(bytes) > self.max_bytes
        {
            self.close_and_clear();
            return DirectEnqueue::Overflowed;
        }
        self.queued_bytes = self.queued_bytes.saturating_add(bytes);
        self.queue.push(priority, (msg, bytes));
        DirectEnqueue::Enqueued
    }

    fn pop_next(&mut self) -> Option<Message> {
        if self.closed {
            return None;
        }
        let (msg, bytes) = self.queue.pop_next()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(bytes);
        Some(msg)
    }

    fn close_and_clear(&mut self) {
        self.closed = true;
        self.queue = PriorityQueue::new();
        self.queued_bytes = 0;
    }
}

struct QueueCloseGuard(Arc<Mutex<DirectPeerQueue>>);

impl Drop for QueueCloseGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.0.lock() {
            guard.close_and_clear();
        }
    }
}

#[derive(Clone)]
pub(super) struct DirectPeerSender {
    state: Arc<Mutex<DirectPeerQueue>>,
    notify: Arc<Notify>,
    close_tx: watch::Sender<bool>,
}

impl DirectPeerSender {
    fn new() -> (Self, watch::Receiver<bool>) {
        Self::with_limits(DIRECT_OUTBOUND_QUEUE_LIMIT, DIRECT_OUTBOUND_MAX_BYTES)
    }

    pub(super) fn with_limits(
        max_messages: usize,
        max_bytes: usize,
    ) -> (Self, watch::Receiver<bool>) {
        let (close_tx, close_rx) = watch::channel(false);
        (
            Self {
                state: Arc::new(Mutex::new(DirectPeerQueue::new(max_messages, max_bytes))),
                notify: Arc::new(Notify::new()),
                close_tx,
            },
            close_rx,
        )
    }

    fn use_pairing_timeout(&self) {
        self.state
            .lock()
            .expect("direct peer queue lock poisoned")
            .write_timeout = PAIR_WRITE_TIMEOUT;
    }

    async fn write_to(&self, sink: &mut (impl Sink<Message> + Unpin)) -> &'static str {
        loop {
            let (next, timeout) = {
                let mut state = self.state.lock().expect("direct peer queue lock poisoned");
                (state.pop_next(), state.write_timeout)
            };
            let Some(msg) = next else {
                self.notify.notified().await;
                continue;
            };
            if msg.is_close() {
                return "主动关闭";
            }
            match time::timeout(timeout, sink.send(msg)).await {
                Ok(Ok(())) => tokio::task::yield_now().await,
                Ok(Err(_)) => return "发送失败",
                Err(_) => return "写入超时",
            }
        }
    }

    pub(super) fn send(&self, priority: PriorityClass, msg: Message) -> bool {
        let outcome = self
            .state
            .lock()
            .expect("direct peer queue lock poisoned")
            .push(priority, msg);
        match outcome {
            DirectEnqueue::Enqueued => {
                self.notify.notify_one();
                true
            }
            DirectEnqueue::Overflowed => {
                log::warn!("网关连接断开，出站队列溢出");
                let _ = self.close_tx.send_replace(true);
                self.notify.notify_one();
                false
            }
            DirectEnqueue::Closed => false,
        }
    }

    pub(super) fn send_json_value(&self, value: Value) -> bool {
        let priority = classify_json_priority(&value);
        self.send(priority, Message::Text(value.to_string().into()))
    }

    pub(super) fn send_binary(&self, priority: PriorityClass, bytes: Vec<u8>) -> bool {
        self.send(priority, Message::Binary(bytes.into()))
    }

    pub(super) fn is_closed(&self) -> bool {
        self.state
            .lock()
            .expect("direct peer queue lock poisoned")
            .closed
    }
}

struct DirectAuth {
    pc: String,
    tickets: IngressTickets,
    active_conns: HashSet<String>,
    lan_pair_conn: Option<String>,
}

impl DirectAuth {
    fn new(pc: String, tickets: IngressTickets) -> Self {
        Self {
            pc,
            tickets,
            active_conns: HashSet::new(),
            lan_pair_conn: None,
        }
    }

    fn valid_ticket(&self, role: &str, candidate: &str) -> bool {
        match role {
            "client" => self.tickets.valid_client_ticket(candidate),
            "host" => self.tickets.valid_host_ticket(candidate),
            _ => false,
        }
    }
}

pub(super) fn ct_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn http_error(status: StatusCode) -> ErrorResponse {
    let mut resp = ErrorResponse::new(None);
    *resp.status_mut() = status;
    resp
}

#[derive(Clone, Debug)]
enum AcceptedRole {
    Client {
        conn: String,
        mode: Option<AuthMode>,
    },
    Host,
}

struct DirectHandshakeCallback {
    auth: Arc<Mutex<DirectAuth>>,
    accepted: Arc<Mutex<Option<AcceptedRole>>>,
}

impl Callback for DirectHandshakeCallback {
    fn on_request(
        self,
        request: &Request,
        mut response: Response,
    ) -> std::result::Result<Response, ErrorResponse> {
        if request.uri().path() != "/ws" {
            return Err(http_error(StatusCode::NOT_FOUND));
        }
        let parsed = Url::parse(&format!("ws://localhost{}", request.uri()))
            .map_err(|_| http_error(StatusCode::BAD_REQUEST))?;
        let mut params = BTreeMap::<String, String>::new();
        for (k, v) in parsed.query_pairs() {
            if params.contains_key(k.as_ref()) {
                return Err(http_error(StatusCode::BAD_REQUEST));
            }
            params.insert(k.into_owned(), v.into_owned());
        }
        let role = params
            .remove("role")
            .ok_or_else(|| http_error(StatusCode::BAD_REQUEST))?;
        let pc = params
            .remove("pc")
            .ok_or_else(|| http_error(StatusCode::BAD_REQUEST))?;
        let conn_param = params.remove("conn");
        let mode = match (
            params.remove("pair").as_deref(),
            params.remove("auth").as_deref(),
        ) {
            (None, None) => None,
            (Some("1"), None) => Some(AuthMode::Pair),
            (None, Some("1")) => Some(AuthMode::Auth),
            _ => return Err(http_error(StatusCode::BAD_REQUEST)),
        };
        if !params.is_empty() || !valid_id(&pc) {
            return Err(http_error(StatusCode::BAD_REQUEST));
        }

        let ticket = request
            .headers()
            .get("Authorization")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .unwrap_or("");

        let mut guard = self.auth.lock().expect("direct auth lock poisoned");
        if pc != guard.pc {
            return Err(http_error(StatusCode::UNAUTHORIZED));
        }
        if mode.is_none() && !guard.valid_ticket(&role, ticket) {
            return Err(http_error(StatusCode::UNAUTHORIZED));
        }

        let accepted_role = match (role.as_str(), conn_param) {
            ("client", Some(conn)) if decode::<16>(&conn).is_ok() => {
                if guard.active_conns.contains(&conn) {
                    return Err(http_error(StatusCode::CONFLICT));
                }
                if guard.active_conns.len() >= MAX_DIRECT_PEERS {
                    return Err(http_error(StatusCode::TOO_MANY_REQUESTS));
                }
                if mode == Some(AuthMode::Pair) {
                    if guard.lan_pair_conn.is_some() {
                        return Err(http_error(StatusCode::TOO_MANY_REQUESTS));
                    }
                    guard.lan_pair_conn = Some(conn.clone());
                }
                guard.active_conns.insert(conn.clone());
                AcceptedRole::Client { conn, mode }
            }
            ("host", None) if mode.is_none() => AcceptedRole::Host,
            _ => return Err(http_error(StatusCode::BAD_REQUEST)),
        };
        drop(guard);

        *self.accepted.lock().expect("accepted role lock poisoned") = Some(accepted_role);
        response.headers_mut().insert(
            avaloon_protocol::RELAY_BINARY_HEADER,
            "1".parse().expect("static header value"),
        );
        Ok(response)
    }
}

struct ActiveConnGuard {
    auth: Arc<Mutex<DirectAuth>>,
    conn: String,
    inbound_tx: mpsc::Sender<DirectInbound>,
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        {
            let mut guard = self.auth.lock().expect("direct auth lock poisoned");
            guard.active_conns.remove(&self.conn);
            if guard.lan_pair_conn.as_deref() == Some(&self.conn) {
                guard.lan_pair_conn = None;
            }
        }
        let _ = self.inbound_tx.try_send(DirectInbound::Disconnected {
            conn: self.conn.clone(),
        });
    }
}

pub(super) struct DirectWsHost {
    listener: Arc<TcpListener>,
    local_addr: SocketAddr,
    endpoints: Vec<String>,
    accept_task: JoinHandle<()>,
}

impl Drop for DirectWsHost {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

impl DirectWsHost {
    pub(super) async fn bind(
        bind_addr: SocketAddr,
        cfg: &Config,
        tickets: IngressTickets,
        inbound_tx: mpsc::Sender<DirectInbound>,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr)
            .await
            .with_context(|| format!("无法绑定直连端口 {bind_addr}"))?;
        let local_addr = listener.local_addr()?;
        let allow_cgnat = cfg.allow_cgnat_direct;
        let endpoints = tokio::task::spawn_blocking(move || {
            advertise_endpoints_with_options(local_addr, allow_cgnat)
        })
        .await?;
        let listener = Arc::new(listener);
        let accept_task = Self::accept(listener.clone(), cfg.pc.clone(), tickets, inbound_tx);
        Ok(Self {
            listener,
            local_addr,
            endpoints,
            accept_task,
        })
    }

    pub(super) fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub(super) fn endpoints(&self) -> &[String] {
        &self.endpoints
    }

    fn accept(
        listener: Arc<TcpListener>,
        pc: String,
        tickets: IngressTickets,
        inbound_tx: mpsc::Sender<DirectInbound>,
    ) -> JoinHandle<()> {
        let auth = Arc::new(Mutex::new(DirectAuth::new(pc, tickets)));
        tokio::spawn(async move {
            // Keep handshakes and open sockets scoped to this listener task.
            let mut streams = FuturesUnordered::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            time::sleep(Duration::from_millis(100)).await;
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        streams.push(serve_direct_stream(stream, auth.clone(), inbound_tx.clone()));
                    }
                    _ = streams.next(), if !streams.is_empty() => {}
                }
            }
        })
    }

    pub(super) async fn stop(&mut self) {
        self.accept_task.abort();
        let _ = (&mut self.accept_task).await;
    }

    pub(super) async fn restart(
        &mut self,
        cfg: &Config,
        tickets: IngressTickets,
        tx: mpsc::Sender<DirectInbound>,
    ) {
        self.stop().await;
        let local_addr = self.local_addr;
        let allow_cgnat = cfg.allow_cgnat_direct;
        if let Ok(endpoints) = tokio::task::spawn_blocking(move || {
            advertise_endpoints_with_options(local_addr, allow_cgnat)
        })
        .await
        {
            self.endpoints = endpoints;
        }
        self.accept_task = Self::accept(self.listener.clone(), cfg.pc.clone(), tickets, tx);
    }
}

async fn wait_closed(close_rx: &mut watch::Receiver<bool>) {
    let _ = close_rx.wait_for(|&closed| closed).await;
}

async fn serve_direct_stream(
    stream: TcpStream,
    auth: Arc<Mutex<DirectAuth>>,
    inbound_tx: mpsc::Sender<DirectInbound>,
) -> Result<()> {
    let accepted = Arc::new(Mutex::new(None));
    let ws_cfg = WebSocketConfig::default()
        .max_frame_size(Some(FRAME))
        .max_message_size(Some(FRAME));
    let mut ws = time::timeout(
        Duration::from_secs(10),
        accept_hdr_async_with_config(
            stream,
            DirectHandshakeCallback {
                auth: auth.clone(),
                accepted: accepted.clone(),
            },
            Some(ws_cfg),
        ),
    )
    .await??;

    let role = accepted
        .lock()
        .expect("accepted role lock poisoned")
        .take()
        .context("直连握手未协商角色")?;

    match role {
        AcceptedRole::Host => {
            // Host self-probe connection: respond to pings until closed.
            while let Some(Ok(msg)) = time::timeout(
                Duration::from_secs(avaloon_protocol::DISCONNECT_SECS),
                ws.next(),
            )
            .await
            .ok()
            .flatten()
            {
                match msg {
                    Message::Text(t) => {
                        if let Ok(v) = serde_json::from_str::<Value>(&t)
                            && v["kind"] == "ping"
                            && let Some(ts) = v["ts"].as_u64()
                        {
                            let reply = json!({"kind": "pong", "ts": ts}).to_string();
                            let _ = time::timeout(
                                PROBE_WRITE_TIMEOUT,
                                ws.send(Message::Text(reply.into())),
                            )
                            .await;
                        }
                    }
                    Message::Ping(d) => {
                        let _ = time::timeout(PROBE_WRITE_TIMEOUT, ws.send(Message::Pong(d))).await;
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            let _ = time::timeout(DIRECT_CLOSE_TIMEOUT, ws.close(None)).await;
            Ok(())
        }
        AcceptedRole::Client { conn, mode } => {
            let _guard = ActiveConnGuard {
                auth,
                conn: conn.clone(),
                inbound_tx: inbound_tx.clone(),
            };
            serve_direct_client_stream(ws, conn, mode, inbound_tx).await
        }
    }
}

pub(super) async fn serve_direct_client_stream<S>(
    ws: WebSocketStream<S>,
    conn: String,
    mode: Option<AuthMode>,
    inbound_tx: mpsc::Sender<DirectInbound>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let Ok(conn_bytes) = decode::<16>(&conn) else {
        return Ok(());
    };
    let (sender, mut close_rx) = DirectPeerSender::new();
    let _queue_guard = QueueCloseGuard(sender.state.clone());
    let mut pairing = mode == Some(AuthMode::Pair);
    if pairing {
        sender.use_pairing_timeout();
    }
    if inbound_tx
        .send(DirectInbound::Connected {
            conn: conn.clone(),
            sender: sender.clone(),
            lan_pair_only: pairing,
        })
        .await
        .is_err()
    {
        return Ok(());
    }

    let (mut sink, mut stream) = ws.split();
    let mut last = Instant::now();
    let mut last_ping = last;
    let mut pending_inbound = None;

    // Keep one send and its deadline alive across reads and heartbeat ticks.
    let reason = {
        let writer = sender.write_to(&mut sink);
        tokio::pin!(writer);
        loop {
            let (heartbeat, idle) = if pairing {
                (
                    avaloon_protocol::HEARTBEAT_SECS,
                    avaloon_protocol::DISCONNECT_SECS,
                )
            } else {
                (
                    avaloon_protocol::WORKSPACE_HEARTBEAT_SECS,
                    avaloon_protocol::WORKSPACE_DISCONNECT_SECS,
                )
            };
            tokio::select! {
                biased;
                _ = wait_closed(&mut close_rx) => return Ok(()),
                _ = inbound_tx.closed() => break "网关关闭",
                _ = time::sleep_until(last + Duration::from_secs(idle)) => break "静默超时",
                _ = time::sleep_until(last_ping + Duration::from_secs(heartbeat)) => {
                    last_ping = Instant::now();
                    if !sender.send(
                        PriorityClass::P0Control,
                        Message::Text(json!({"kind": "ping", "ts": now()}).to_string().into()),
                    ) {
                        return Ok(());
                    }
                }
                permit = inbound_tx.reserve(), if pending_inbound.is_some() => {
                    let Ok(permit) = permit else {
                        break "网关关闭";
                    };
                    permit.send(pending_inbound.take().expect("pending inbound frame"));
                }
                reason = &mut writer => break reason,
                incoming = stream.next(), if pending_inbound.is_none() => {
                    let message = match incoming {
                        Some(Ok(message)) => message,
                        Some(Err(_)) => break "接收失败",
                        None => break "对端断开",
                    };
                    last = Instant::now();
                    match message {
                        Message::Text(text) => {
                            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                                break "无效消息";
                            };
                            match val.get("kind").and_then(Value::as_str) {
                                Some("ping") => {
                                    let Some(ts) = val["ts"].as_u64() else {
                                        break "无效心跳";
                                    };
                                    if !sender.send(
                                        PriorityClass::P0Control,
                                        Message::Text(json!({"kind": "pong", "ts": ts}).to_string().into()),
                                    ) {
                                        return Ok(());
                                    }
                                }
                                Some("pong") => {}
                                Some("handshake" | "frame") => {
                                    if val.get("conn").and_then(Value::as_str) != Some(conn.as_str()) {
                                        break "连接标识不匹配";
                                    }
                                    if val["data"]["kind"] == "hello" {
                                        if mode == Some(AuthMode::Auth) && val["data"]["mode"] != "auth" {
                                            break "认证模式不匹配";
                                        }
                                        if mode.is_none() && val["kind"] == "handshake"
                                            && val["data"]["mode"] == "pair"
                                        {
                                            pairing = true;
                                            sender.use_pairing_timeout();
                                        }
                                    }
                                    pending_inbound = Some(DirectInbound::Text { value: val });
                                }
                                _ => break "无效消息",
                            }
                        }
                        Message::Binary(bytes) => {
                            if bytes.get(..16) != Some(conn_bytes.as_slice()) {
                                break "连接标识不匹配";
                            }
                            pending_inbound = Some(DirectInbound::Binary { bytes: Vec::from(bytes) });
                        }
                        // Tungstenite flushes its automatic pong on the next read or write.
                        Message::Ping(_) | Message::Pong(_) => {}
                        Message::Close(_) => break "对端关闭",
                        _ => break "无效消息",
                    }
                }
            }
        }
    };
    log::info!("网关连接断开，{reason}");
    let _ = time::timeout(DIRECT_CLOSE_TIMEOUT, sink.close()).await;
    Ok(())
}

pub(crate) fn ipv4_tier(ip: Ipv4Addr) -> Option<u8> {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
        return None;
    }
    let octets = ip.octets();
    // Exclude IPv4 link-local 169.254.0.0/16.
    if octets[0] == 169 && octets[1] == 254 {
        return None;
    }
    // RFC1918 private LAN ranges get top priority (0).
    if ip.is_private() {
        return Some(0);
    }
    // CGNAT / mesh VPN 100.64.0.0/10 gets tier 1.
    if is_cgnat_ipv4(ip) {
        return Some(1);
    }
    Some(2)
}

/// Enumerates local non-loopback LAN IPv4 `ws://<ip>:<port>/ws` endpoints.
#[allow(dead_code)]
pub(crate) fn advertise_endpoints(local_addr: SocketAddr) -> Vec<String> {
    advertise_endpoints_with_options(local_addr, true)
}

pub(crate) fn advertise_endpoints_with_options(
    local_addr: SocketAddr,
    allow_cgnat_direct: bool,
) -> Vec<String> {
    let port = local_addr.port();
    if local_addr.ip().is_loopback() {
        return vec![format!("ws://127.0.0.1:{port}/ws")];
    }

    let mut candidates = Vec::<(u8, Ipv4Addr)>::new();
    let mut push_ip = |ip: IpAddr| {
        if let IpAddr::V4(v4) = ip
            && let Some(tier) = ipv4_tier(v4)
            && (allow_cgnat_direct || !is_cgnat_ipv4(v4))
        {
            candidates.push((tier, v4));
        }
    };

    push_ip(local_addr.ip());

    let mut probe_targets = vec![
        "192.168.1.1:80",
        "10.0.0.1:80",
        "172.16.0.1:80",
        "8.8.8.8:80",
    ];
    if allow_cgnat_direct {
        probe_targets.push("100.64.0.1:80");
    }
    for probe_dst in probe_targets {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(probe_dst).is_ok()
            && let Ok(addr) = sock.local_addr()
        {
            push_ip(addr.ip());
        }
    }

    if let Ok(host) = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME"))
        && !host.trim().is_empty()
        && let Ok(addrs) = (host.trim(), 0u16).to_socket_addrs()
    {
        for addr in addrs {
            push_ip(addr.ip());
        }
    }

    candidates.sort_unstable();
    candidates.dedup_by(|a, b| a.1 == b.1);

    if candidates.is_empty() {
        return vec![format!("ws://127.0.0.1:{port}/ws")];
    }

    candidates
        .into_iter()
        .map(|(_, ip)| format!("ws://{ip}:{port}/ws"))
        .collect()
}
