use super::{
    chunks::FRAME,
    crypto::{decode, valid_id},
    direct::{DirectInbound, MAX_DIRECT_PEERS, ct_eq, serve_direct_client_stream},
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinHandle,
    time,
};
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::{
        handshake::server::{Callback, ErrorResponse, Request, Response},
        http::{HeaderName, StatusCode, header},
        protocol::WebSocketConfig,
    },
};
use url::Url;

const MAX_PAIR_TTL: Duration = Duration::from_secs(workbench_protocol::PAIR_TTL_SECONDS);
const PAIR_RATE_WINDOW: Duration = Duration::from_secs(60);
const PAIR_RATE_MAX_ATTEMPTS: u8 = 10;
const PAIR_RATE_MAX_SOURCES: usize = 4096;
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_TUNNEL_CONNECTIONS: usize = 128;

/// Pairing payload returned by `GET /pair?code=...` on successful one-time redemption.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TunnelPairBundle {
    pub pc: String,
    pub tk: String,
    pub invite: String,
}

struct TunnelInvitation {
    code: String,
    bundle: TunnelPairBundle,
    expires: Instant,
}

#[derive(Default)]
struct PairRegistryState {
    invitation: Option<TunnelInvitation>,
    attempts: HashMap<IpAddr, (Instant, u8)>,
}

/// Shared one-time pairing short-code store and per-IP rate limiter for [`TunnelIngressHost`].
#[allow(dead_code)]
#[derive(Clone, Default)]
pub(super) struct TunnelPairRegistry {
    state: Arc<Mutex<PairRegistryState>>,
}

#[allow(dead_code)]
impl TunnelPairRegistry {
    /// Creates an empty pairing registry.
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Registers a 6-character pairing short code with a bounded TTL (`<= 300s`), replacing any
    /// previously active short code.
    pub(super) fn register(&self, code: &str, bundle: TunnelPairBundle, ttl: Duration) -> bool {
        self.register_at(code, bundle, ttl, Instant::now())
    }

    fn register_at(
        &self,
        code: &str,
        bundle: TunnelPairBundle,
        ttl: Duration,
        now: Instant,
    ) -> bool {
        if ttl.is_zero()
            || ttl > MAX_PAIR_TTL
            || !workbench_protocol::valid_short_code(code)
            || !valid_id(&bundle.pc)
            || decode::<32>(&bundle.tk).is_err()
            || decode::<16>(&bundle.invite).is_err()
        {
            return false;
        }
        let mut state = self
            .state
            .lock()
            .expect("tunnel pair registry lock poisoned");
        state.invitation = Some(TunnelInvitation {
            code: code.to_owned(),
            bundle,
            expires: now + ttl,
        });
        true
    }

    /// Removes the active pairing short code only if its invite token matches `invite`.
    pub(super) fn unregister(&self, invite: &str) -> bool {
        let mut state = self
            .state
            .lock()
            .expect("tunnel pair registry lock poisoned");
        state
            .invitation
            .take_if(|inv| ct_eq(&inv.bundle.invite, invite))
            .is_some()
    }

    /// Enforces per-IP rate limiting (10 attempts per 60s) and redeems `code` at most once.
    pub(super) fn redeem(
        &self,
        ip: IpAddr,
        code: &str,
    ) -> std::result::Result<TunnelPairBundle, StatusCode> {
        self.redeem_at(ip, code, Instant::now())
    }

    fn redeem_at(
        &self,
        ip: IpAddr,
        code: &str,
        now: Instant,
    ) -> std::result::Result<TunnelPairBundle, StatusCode> {
        let ip = ip.to_canonical();
        let mut state = self
            .state
            .lock()
            .expect("tunnel pair registry lock poisoned");
        if state.attempts.len() >= PAIR_RATE_MAX_SOURCES && !state.attempts.contains_key(&ip) {
            state.attempts.retain(|_, (deadline, _)| *deadline > now);
            if state.attempts.len() >= PAIR_RATE_MAX_SOURCES {
                return Err(StatusCode::TOO_MANY_REQUESTS);
            }
        }
        let window = state
            .attempts
            .entry(ip)
            .or_insert((now + PAIR_RATE_WINDOW, 0));
        if window.0 <= now {
            *window = (now + PAIR_RATE_WINDOW, 0);
        }
        if window.1 >= PAIR_RATE_MAX_ATTEMPTS {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        window.1 += 1;

        let Some(inv) = state.invitation.as_ref() else {
            return Err(StatusCode::NOT_FOUND);
        };
        if inv.expires <= now {
            state.invitation = None;
            return Err(StatusCode::NOT_FOUND);
        }
        if !ct_eq(&inv.code, code) {
            return Err(StatusCode::NOT_FOUND);
        }
        let inv = state.invitation.take().expect("invitation verified above");
        Ok(inv.bundle)
    }

    /// Clears the active pairing short code while keeping anti-brute-force rate-limit windows.
    pub(super) fn clear(&self) {
        let mut state = self
            .state
            .lock()
            .expect("tunnel pair registry lock poisoned");
        state.invitation = None;
    }
}

struct TunnelWsAuth {
    pc: String,
    client_ticket: String,
    active_conns: HashSet<String>,
}

impl TunnelWsAuth {
    fn new(pc: String, client_ticket: String) -> Self {
        Self {
            pc,
            client_ticket,
            active_conns: HashSet::new(),
        }
    }
}

fn http_error(status: StatusCode) -> ErrorResponse {
    let mut resp = ErrorResponse::new(None);
    *resp.status_mut() = status;
    resp
}

struct TunnelHandshakeCallback {
    auth: Arc<Mutex<TunnelWsAuth>>,
    accepted: Arc<Mutex<Option<String>>>,
}

impl Callback for TunnelHandshakeCallback {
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
        if parsed.path() != "/ws" {
            return Err(http_error(StatusCode::NOT_FOUND));
        }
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
        let conn = params
            .remove("conn")
            .ok_or_else(|| http_error(StatusCode::BAD_REQUEST))?;
        if role != "client"
            || !params.is_empty()
            || !valid_id(&pc)
            || decode::<16>(&conn).is_err()
        {
            return Err(http_error(StatusCode::BAD_REQUEST));
        }

        let mut auth_headers = request.headers().get_all(header::AUTHORIZATION).iter();
        let ticket = match (auth_headers.next(), auth_headers.next()) {
            (Some(val), None) => val
                .to_str()
                .ok()
                .and_then(|s| s.strip_prefix("Bearer "))
                .unwrap_or(""),
            _ => "",
        };

        let mut guard = self.auth.lock().expect("tunnel auth lock poisoned");
        if pc != guard.pc
            || guard.client_ticket.is_empty()
            || !ct_eq(&guard.client_ticket, ticket)
        {
            return Err(http_error(StatusCode::UNAUTHORIZED));
        }
        if guard.active_conns.contains(&conn) {
            return Err(http_error(StatusCode::CONFLICT));
        }
        if guard.active_conns.len() >= MAX_DIRECT_PEERS {
            return Err(http_error(StatusCode::TOO_MANY_REQUESTS));
        }
        guard.active_conns.insert(conn.clone());
        drop(guard);

        *self.accepted.lock().expect("accepted conn lock poisoned") = Some(conn);
        response.headers_mut().insert(
            workbench_protocol::RELAY_BINARY_HEADER,
            "1".parse().expect("static header value"),
        );
        Ok(response)
    }
}

struct HandshakeSlotGuard {
    auth: Arc<Mutex<TunnelWsAuth>>,
    accepted: Arc<Mutex<Option<String>>>,
}

impl Drop for HandshakeSlotGuard {
    fn drop(&mut self) {
        if let Some(conn) = self
            .accepted
            .lock()
            .expect("accepted conn lock poisoned")
            .take()
        {
            self.auth
                .lock()
                .expect("tunnel auth lock poisoned")
                .active_conns
                .remove(&conn);
        }
    }
}

struct TunnelConnGuard {
    auth: Arc<Mutex<TunnelWsAuth>>,
    conn: String,
    inbound_tx: mpsc::Sender<DirectInbound>,
}

impl Drop for TunnelConnGuard {
    fn drop(&mut self) {
        {
            let mut guard = self.auth.lock().expect("tunnel auth lock poisoned");
            guard.active_conns.remove(&self.conn);
        }
        let _ = self.inbound_tx.try_send(DirectInbound::Disconnected {
            conn: self.conn.clone(),
        });
    }
}

/// Loopback-only (`127.0.0.1:<port>`) Tunnel ingress multiplexing `GET /pair` and `GET /ws`.
#[allow(dead_code)]
pub(super) struct TunnelIngressHost {
    listener: Arc<TcpListener>,
    local_addr: SocketAddr,
    pair_registry: TunnelPairRegistry,
    accept_task: JoinHandle<()>,
}

impl Drop for TunnelIngressHost {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

#[allow(dead_code)]
impl TunnelIngressHost {
    /// Binds to loopback `127.0.0.1:<port>` and serves both `/pair` and authenticated `/ws`.
    pub(super) async fn bind(
        port: u16,
        pc: String,
        client_ticket: String,
        pair_registry: TunnelPairRegistry,
        inbound_tx: mpsc::Sender<DirectInbound>,
    ) -> Result<Self> {
        ensure!(valid_id(&pc), "无效的 PC 标识");
        ensure!(!client_ticket.is_empty(), "缺少 Tunnel 客户端票据");
        let bind_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = TcpListener::bind(bind_addr)
            .await
            .with_context(|| format!("无法绑定 Tunnel 回环端口 {bind_addr}"))?;
        let local_addr = listener.local_addr()?;
        let listener = Arc::new(listener);
        let accept_task = Self::accept(
            listener.clone(),
            pc,
            client_ticket,
            pair_registry.clone(),
            inbound_tx,
        );
        Ok(Self {
            listener,
            local_addr,
            pair_registry,
            accept_task,
        })
    }

    /// Returns the bound loopback socket address (`127.0.0.1:<port>`).
    pub(super) fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stops accepting new connections and drops all active Tunnel streams.
    pub(super) async fn stop(&mut self) {
        self.accept_task.abort();
        let _ = (&mut self.accept_task).await;
    }

    /// Restarts the accept loop on the same loopback listener with updated credentials and sink.
    pub(super) async fn restart(
        &mut self,
        pc: String,
        client_ticket: String,
        inbound_tx: mpsc::Sender<DirectInbound>,
    ) {
        self.stop().await;
        self.accept_task = Self::accept(
            self.listener.clone(),
            pc,
            client_ticket,
            self.pair_registry.clone(),
            inbound_tx,
        );
    }

    fn accept(
        listener: Arc<TcpListener>,
        pc: String,
        client_ticket: String,
        pair_registry: TunnelPairRegistry,
        inbound_tx: mpsc::Sender<DirectInbound>,
    ) -> JoinHandle<()> {
        let auth = Arc::new(Mutex::new(TunnelWsAuth::new(pc, client_ticket)));
        tokio::spawn(async move {
            // Keep HTTP /pair requests and active WS streams scoped to this listener task.
            let mut streams = FuturesUnordered::new();
            loop {
                tokio::select! {
                    accepted = listener.accept(), if streams.len() < MAX_TUNNEL_CONNECTIONS => {
                        let Ok((stream, peer)) = accepted else {
                            time::sleep(Duration::from_millis(100)).await;
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        streams.push(serve_tunnel_stream(
                            stream,
                            peer,
                            auth.clone(),
                            pair_registry.clone(),
                            inbound_tx.clone(),
                        ));
                    }
                    _ = streams.next(), if !streams.is_empty() => {}
                }
            }
        })
    }
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<TunnelPairRegistry>();
    assert_send::<TunnelIngressHost>();
};

struct PrefixedStream<S> {
    prefix: Vec<u8>,
    offset: usize,
    inner: S,
}

impl<S> PrefixedStream<S> {
    fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            offset: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.offset < self.prefix.len() {
            let available = &self.prefix[self.offset..];
            let to_copy = available.len().min(buf.remaining());
            buf.put_slice(&available[..to_copy]);
            self.offset += to_copy;
            if self.offset == self.prefix.len() {
                self.prefix = Vec::new();
                self.offset = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct ParsedHttpHead {
    method: String,
    target: String,
    path: String,
    http_11: bool,
    has_connection_upgrade: bool,
    has_upgrade_websocket: bool,
    has_ws_version_13: bool,
    has_ws_key: bool,
    cf_connecting_ips: Vec<String>,
    invalid_cf_header: bool,
}

impl ParsedHttpHead {
    fn is_valid_ws_upgrade(&self) -> bool {
        self.http_11
            && self.has_connection_upgrade
            && self.has_upgrade_websocket
            && self.has_ws_version_13
            && self.has_ws_key
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

async fn read_http_head(stream: &mut TcpStream) -> std::result::Result<Option<(Vec<u8>, usize)>, StatusCode> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    loop {
        if let Some(end) = find_header_end(&buf) {
            return Ok(Some((buf, end)));
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            return Err(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE);
        }
        let remaining = MAX_HTTP_HEADER_BYTES - buf.len();
        let to_read = remaining.min(tmp.len());
        let n = stream
            .read(&mut tmp[..to_read])
            .await
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(StatusCode::BAD_REQUEST);
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn split_crlf(mut bytes: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    while let Some(pos) = bytes.windows(2).position(|w| w == b"\r\n") {
        lines.push(&bytes[..pos]);
        bytes = &bytes[pos + 2..];
    }
    lines.push(bytes);
    lines
}

fn trim_http_ows(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if matches!(first, b' ' | b'\t') {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if matches!(last, b' ' | b'\t') {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn parse_http_head(head_bytes: &[u8]) -> std::result::Result<ParsedHttpHead, StatusCode> {
    let lines = split_crlf(head_bytes);
    let Some((&first_line, header_lines)) = lines.split_first() else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let request_line = std::str::from_utf8(first_line).map_err(|_| StatusCode::BAD_REQUEST)?;
    if request_line.contains(['\r', '\n']) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if method.is_empty()
        || !method.bytes().all(is_http_token_byte)
        || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
        || !target.starts_with('/')
        || target.starts_with("//")
        || target.contains('#')
        || target.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let path = target.split_once('?').map_or(target, |(p, _)| p).to_owned();
    let http_11 = version == "HTTP/1.1";
    let mut has_connection_upgrade = false;
    let mut has_upgrade_websocket = false;
    let mut has_ws_version_13 = false;
    let mut has_ws_key = false;

    let mut cf_connecting_ips = Vec::new();
    let mut invalid_cf_header = false;
    for &line in header_lines {
        if line.contains(&b'\r') || line.contains(&b'\n') {
            return Err(StatusCode::BAD_REQUEST);
        }
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            return Err(StatusCode::BAD_REQUEST);
        };
        let name = HeaderName::from_bytes(&line[..colon]).map_err(|_| StatusCode::BAD_REQUEST)?;
        let value_bytes = trim_http_ows(&line[colon + 1..]);
        match name.as_str() {
            "cf-connecting-ip" => match std::str::from_utf8(value_bytes) {
                Ok(val) => cf_connecting_ips.push(val.to_owned()),
                Err(_) => invalid_cf_header = true,
            },
            "connection" => {
                if let Ok(val) = std::str::from_utf8(value_bytes)
                    && val
                        .split([' ', ','])
                        .any(|part| part.eq_ignore_ascii_case("upgrade"))
                {
                    has_connection_upgrade = true;
                }
            }
            "upgrade" => {
                if let Ok(val) = std::str::from_utf8(value_bytes)
                    && val.eq_ignore_ascii_case("websocket")
                {
                    has_upgrade_websocket = true;
                }
            }
            "sec-websocket-version" => {
                if value_bytes == b"13" {
                    has_ws_version_13 = true;
                }
            }
            "sec-websocket-key" => {
                if !value_bytes.is_empty() {
                    has_ws_key = true;
                }
            }
            _ => {}
        }
    }

    Ok(ParsedHttpHead {
        method: method.to_owned(),
        target: target.to_owned(),
        path,
        http_11,
        has_connection_upgrade,
        has_upgrade_websocket,
        has_ws_version_13,
        has_ws_key,
        cf_connecting_ips,
        invalid_cf_header,
    })
}

fn extract_pair_source_ip(
    peer: SocketAddr,
    parsed: &ParsedHttpHead,
) -> std::result::Result<IpAddr, StatusCode> {
    if parsed.invalid_cf_header {
        return Err(StatusCode::BAD_REQUEST);
    }
    match parsed.cf_connecting_ips.as_slice() {
        [] => Ok(peer.ip().to_canonical()),
        [raw] => raw
            .parse::<IpAddr>()
            .map(|ip| ip.to_canonical())
            .map_err(|_| StatusCode::BAD_REQUEST),
        _ => Err(StatusCode::BAD_REQUEST),
    }
}

fn extract_pair_code(target: &str) -> Option<String> {
    let url = Url::parse(&format!("http://localhost{target}")).ok()?;
    if url.path() != "/pair" {
        return None;
    }
    let mut code = None;
    for (k, v) in url.query_pairs() {
        if k != "code" || code.is_some() {
            return None;
        }
        code = Some(v.into_owned());
    }
    code
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: StatusCode,
    content_type: Option<&str>,
    cache_no_store: bool,
    body: &[u8],
) -> Result<()> {
    let reason = status.canonical_reason().unwrap_or("Unknown");
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        status.as_u16(),
        reason,
        body.len(),
    );
    if let Some(ct) = content_type {
        head.push_str("Content-Type: ");
        head.push_str(ct);
        head.push_str("\r\n");
    }
    if cache_no_store {
        head.push_str("Cache-Control: no-store\r\n");
    }
    head.push_str("\r\n");
    time::timeout(HTTP_WRITE_TIMEOUT, async {
        stream.write_all(head.as_bytes()).await?;
        if !body.is_empty() {
            stream.write_all(body).await?;
        }
        stream.flush().await?;
        let _ = stream.shutdown().await;
        Ok::<(), io::Error>(())
    })
    .await
    .context("写入 Tunnel HTTP 响应超时")??;
    Ok(())
}

async fn handle_pair_request(
    stream: &mut TcpStream,
    peer: SocketAddr,
    parsed: &ParsedHttpHead,
    pair_registry: &TunnelPairRegistry,
) -> Result<()> {
    if parsed.method != "GET" {
        return write_http_response(stream, StatusCode::METHOD_NOT_ALLOWED, None, true, b"").await;
    }
    let ip = match extract_pair_source_ip(peer, parsed) {
        Ok(ip) => ip,
        Err(status) => {
            return write_http_response(stream, status, None, true, b"").await;
        }
    };
    let code = extract_pair_code(&parsed.target).unwrap_or_default();
    match pair_registry.redeem(ip, &code) {
        Ok(bundle) => {
            let body = serde_json::to_vec(&bundle).context("序列化配对载荷失败")?;
            write_http_response(
                stream,
                StatusCode::OK,
                Some("application/json"),
                true,
                &body,
            )
            .await
        }
        Err(status) => write_http_response(stream, status, None, true, b"").await,
    }
}

async fn handle_ws_request(
    stream: TcpStream,
    raw_head: Vec<u8>,
    auth: Arc<Mutex<TunnelWsAuth>>,
    inbound_tx: mpsc::Sender<DirectInbound>,
) -> Result<()> {
    let accepted = Arc::new(Mutex::new(None::<String>));
    let _slot_guard = HandshakeSlotGuard {
        auth: auth.clone(),
        accepted: accepted.clone(),
    };
    let ws_cfg = WebSocketConfig::default()
        .max_frame_size(Some(FRAME))
        .max_message_size(Some(FRAME));
    let ws = time::timeout(
        HTTP_READ_TIMEOUT,
        accept_hdr_async_with_config(
            PrefixedStream::new(raw_head, stream),
            TunnelHandshakeCallback {
                auth: auth.clone(),
                accepted: accepted.clone(),
            },
            Some(ws_cfg),
        ),
    )
    .await??;

    let Some(conn) = accepted.lock().expect("accepted conn lock poisoned").take() else {
        return Ok(());
    };
    let _guard = TunnelConnGuard {
        auth,
        conn: conn.clone(),
        inbound_tx: inbound_tx.clone(),
    };
    serve_direct_client_stream(ws, conn, None, inbound_tx).await
}

async fn serve_tunnel_stream(
    mut stream: TcpStream,
    peer: SocketAddr,
    auth: Arc<Mutex<TunnelWsAuth>>,
    pair_registry: TunnelPairRegistry,
    inbound_tx: mpsc::Sender<DirectInbound>,
) -> Result<()> {
    let (buf, header_end) = match time::timeout(HTTP_READ_TIMEOUT, read_http_head(&mut stream)).await
    {
        Ok(Ok(Some(raw))) => raw,
        Ok(Ok(None)) | Err(_) => return Ok(()),
        Ok(Err(status)) => {
            let _ = write_http_response(&mut stream, status, None, false, b"").await;
            return Ok(());
        }
    };
    let parsed = match parse_http_head(&buf[..header_end - 4]) {
        Ok(parsed) => parsed,
        Err(status) => {
            let _ = write_http_response(&mut stream, status, None, false, b"").await;
            return Ok(());
        }
    };
    match parsed.path.as_str() {
        "/pair" => handle_pair_request(&mut stream, peer, &parsed, &pair_registry).await,
        "/ws" => {
            if parsed.method != "GET" {
                return write_http_response(
                    &mut stream,
                    StatusCode::METHOD_NOT_ALLOWED,
                    None,
                    false,
                    b"",
                )
                .await;
            }
            if !parsed.is_valid_ws_upgrade() {
                return write_http_response(
                    &mut stream,
                    StatusCode::BAD_REQUEST,
                    None,
                    false,
                    b"",
                )
                .await;
            }
            handle_ws_request(stream, buf, auth, inbound_tx).await
        }
        _ => write_http_response(&mut stream, StatusCode::NOT_FOUND, None, false, b"").await,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_PAIR_TTL, PAIR_RATE_MAX_ATTEMPTS, PAIR_RATE_WINDOW, TunnelIngressHost,
        TunnelPairBundle, TunnelPairRegistry,
    };
    use anyhow::{Context, Result};
    use std::{
        net::{IpAddr, Ipv4Addr, SocketAddr},
        time::{Duration, Instant},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        sync::mpsc,
        time,
    };
    use tokio_tungstenite::{
        MaybeTlsStream, WebSocketStream, connect_async,
        tungstenite::{
            Error as WsError,
            client::IntoClientRequest,
            handshake::client::Response as WsResponse,
            http::{StatusCode, header},
        },
    };

    const PC_ID: &str = "pc-tunnel-test";
    const TICKET_1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const TICKET_2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const INVITE_1: &str = "11111111111111111111111111111111";
    const INVITE_2: &str = "22222222222222222222222222222222";
    const CONN_1: &str = "33333333333333333333333333333333";
    const CODE_1: &str = "A7K9M2";
    const CODE_2: &str = "B8N4P6";

    type TestSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

    fn test_bundle(invite: &str) -> TunnelPairBundle {
        TunnelPairBundle {
            pc: PC_ID.to_owned(),
            tk: TICKET_1.to_owned(),
            invite: invite.to_owned(),
        }
    }

    async fn http_request(
        addr: SocketAddr,
        verb: &str,
        target: &str,
        extra_headers: &str,
    ) -> Result<(u16, String, String)> {
        let mut conn = TcpStream::connect(addr).await?;
        let req = format!(
            "{verb} {target} HTTP/1.1\r\nHost: localhost\r\n{extra_headers}Connection: close\r\n\r\n"
        );
        conn.write_all(req.as_bytes()).await?;
        let mut response = String::new();
        time::timeout(Duration::from_secs(2), conn.read_to_string(&mut response)).await??;
        let (headers, body) = response
            .split_once("\r\n\r\n")
            .context("malformed HTTP response")?;
        let status: u16 = headers
            .split_ascii_whitespace()
            .nth(1)
            .context("missing HTTP status")?
            .parse()?;
        Ok((status, headers.to_ascii_lowercase(), body.to_owned()))
    }

    async fn ws_connect(
        addr: SocketAddr,
        target: &str,
        auth_headers: &[&str],
    ) -> std::result::Result<(TestSocket, WsResponse), StatusCode> {
        let mut req = format!("ws://{addr}{target}")
            .into_client_request()
            .expect("valid ws url");
        for auth in auth_headers {
            req.headers_mut().append(
                header::AUTHORIZATION,
                auth.parse().expect("valid authorization header"),
            );
        }
        match connect_async(req).await {
            Ok(pair) => Ok(pair),
            Err(WsError::Http(resp)) => Err(resp.status()),
            Err(err) => panic!("unexpected ws connect error for {target}: {err}"),
        }
    }

    #[test]
    fn pair_registry_enforces_validation_expiry_rate_limit_and_cleanup() {
        let reg = TunnelPairRegistry::new();
        let t0 = Instant::now();
        let ip_a = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10));
        let ip_a_mapped = IpAddr::V6(Ipv4Addr::new(203, 0, 113, 10).to_ipv6_mapped());
        let ip_b = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 20));

        // Reject invalid codes, TTLs, and bundle fields.
        assert!(!reg.register_at("123456", test_bundle(INVITE_1), MAX_PAIR_TTL, t0));
        assert!(!reg.register_at("a7k9m2", test_bundle(INVITE_1), MAX_PAIR_TTL, t0));
        assert!(!reg.register_at(CODE_1, test_bundle(INVITE_1), Duration::ZERO, t0));
        assert!(!reg.register_at(
            CODE_1,
            test_bundle(INVITE_1),
            MAX_PAIR_TTL + Duration::from_secs(1),
            t0,
        ));
        assert!(!reg.register_at(
            CODE_1,
            TunnelPairBundle {
                pc: "bad pc".into(),
                tk: TICKET_1.into(),
                invite: INVITE_1.into(),
            },
            MAX_PAIR_TTL,
            t0,
        ));

        // Register, replace, and selective unregister.
        assert!(reg.register_at(CODE_1, test_bundle(INVITE_1), MAX_PAIR_TTL, t0));
        assert!(reg.register_at(CODE_2, test_bundle(INVITE_2), MAX_PAIR_TTL, t0));
        assert!(!reg.unregister(INVITE_1));
        assert_eq!(reg.redeem_at(ip_b, CODE_1, t0), Err(StatusCode::NOT_FOUND));
        assert!(reg.unregister(INVITE_2));
        assert_eq!(reg.redeem_at(ip_b, CODE_2, t0), Err(StatusCode::NOT_FOUND));

        // Exact 300-second expiry boundary.
        assert!(reg.register_at(CODE_1, test_bundle(INVITE_1), MAX_PAIR_TTL, t0));
        assert_eq!(
            reg.redeem_at(ip_b, CODE_1, t0 + MAX_PAIR_TTL),
            Err(StatusCode::NOT_FOUND)
        );
        assert!(reg.register_at(CODE_1, test_bundle(INVITE_1), MAX_PAIR_TTL, t0));
        assert_eq!(
            reg.redeem_at(ip_b, CODE_1, t0 + MAX_PAIR_TTL - Duration::from_secs(1)),
            Ok(test_bundle(INVITE_1))
        );
        // One-time redemption: second attempt immediately fails.
        assert_eq!(
            reg.redeem_at(ip_b, CODE_1, t0 + MAX_PAIR_TTL - Duration::from_secs(1)),
            Err(StatusCode::NOT_FOUND)
        );

        // Per-IP 60s / 10-attempt rate limit, including IPv4-mapped IPv6 canonicalization.
        assert!(reg.register_at(CODE_1, test_bundle(INVITE_1), MAX_PAIR_TTL, t0));
        for _ in 0..PAIR_RATE_MAX_ATTEMPTS {
            assert_eq!(
                reg.redeem_at(ip_a, "ZZZZZZ", t0),
                Err(StatusCode::NOT_FOUND)
            );
        }
        assert_eq!(
            reg.redeem_at(ip_a, CODE_1, t0 + Duration::from_secs(59)),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(
            reg.redeem_at(ip_a_mapped, CODE_1, t0 + Duration::from_secs(59)),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
        // clear() drops the active code without resetting rate-limit buckets.
        reg.clear();
        assert_eq!(
            reg.redeem_at(ip_a, CODE_1, t0 + Duration::from_secs(59)),
            Err(StatusCode::TOO_MANY_REQUESTS)
        );

        // After 60 seconds, ip_a's window resets and can redeem a fresh code.
        let t_reset = t0 + PAIR_RATE_WINDOW;
        assert!(reg.register_at(CODE_2, test_bundle(INVITE_2), MAX_PAIR_TTL, t_reset));
        assert_eq!(
            reg.redeem_at(ip_a, CODE_2, t_reset),
            Ok(test_bundle(INVITE_2))
        );
    }

    #[tokio::test]
    async fn ws_endpoint_enforces_bearer_auth_and_rejects_unauthenticated_modes() -> Result<()> {
        let reg = TunnelPairRegistry::new();
        let (tx, _rx) = mpsc::channel(8);
        let mut host =
            TunnelIngressHost::bind(0, PC_ID.into(), TICKET_1.into(), reg, tx).await?;
        let addr = host.local_addr();
        let valid_auth = format!("Bearer {TICKET_1}");
        let wrong_auth = format!("Bearer {TICKET_2}");
        let valid_target = format!("/ws?role=client&pc={PC_ID}&conn={CONN_1}");

        // Auth failures return 401.
        assert_eq!(
            ws_connect(addr, &valid_target, &[]).await.unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            ws_connect(addr, &valid_target, &[&wrong_auth]).await.unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            ws_connect(addr, &valid_target, &[&format!("Basic {TICKET_1}")])
                .await
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            ws_connect(addr, &valid_target, &[&valid_auth, &valid_auth])
                .await
                .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            ws_connect(
                addr,
                &format!("/ws?role=client&pc=other-pc&conn={CONN_1}"),
                &[&valid_auth],
            )
            .await
            .unwrap_err(),
            StatusCode::UNAUTHORIZED
        );

        // Unauthenticated LAN modes (pair=1, auth=1), role=host, and unknown/bad params return 400.
        for bad_target in [
            format!("/ws?role=client&pc={PC_ID}&conn={CONN_1}&pair=1"),
            format!("/ws?role=client&pc={PC_ID}&conn={CONN_1}&auth=1"),
            format!("/ws?role=host&pc={PC_ID}"),
            format!("/ws?role=host&pc={PC_ID}&conn={CONN_1}"),
            format!("/ws?role=client&pc={PC_ID}&conn={CONN_1}&extra=1"),
            format!("/ws?role=client&pc={PC_ID}&conn={CONN_1}&conn={CONN_1}"),
            format!("/ws?role=client&pc={PC_ID}&conn=invalid"),
            format!("/ws?role=client&pc={PC_ID}"),
        ] {
            assert_eq!(
                ws_connect(addr, &bad_target, &[]).await.unwrap_err(),
                StatusCode::BAD_REQUEST,
                "unauthenticated target should return 400: {bad_target}"
            );
            assert_eq!(
                ws_connect(addr, &bad_target, &[&valid_auth])
                    .await
                    .unwrap_err(),
                StatusCode::BAD_REQUEST,
                "authenticated target should return 400: {bad_target}"
            );
        }

        // Non-GET method on /ws returns 405; plain HTTP GET without Upgrade returns 400.
        let (post_status, _, _) = http_request(addr, "POST", &valid_target, "").await?;
        assert_eq!(post_status, 405);
        let (plain_get_status, _, _) = http_request(addr, "GET", &valid_target, "").await?;
        assert_eq!(plain_get_status, 400);

        host.stop().await;
        Ok(())
    }
}
