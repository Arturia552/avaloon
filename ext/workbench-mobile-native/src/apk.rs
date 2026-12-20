use crate::{
    resolve_cache_roots,
    session::{SessionAbortSignal, io_err_code, io_js_err, js_err, js_err_code},
    shared_runtime_handle, shared_tls_config,
};
use nsh_core::{access::Access, element::RefuseConnections, prelude::*};
use std::{
    collections::HashSet,
    fs,
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    net::TcpStream,
    sync::watch,
    time::{self, Instant},
};
use url::Url;
use workbench_protocol::update::{
    ANDROID_UPDATE_MANIFEST_URL, MAX_RELEASE_REDIRECTS, ReleasePlatform, parse_stable_version,
    validate_android_apk_url, validate_android_tag, validate_release_redirect_url,
};

const RELEASE_DIR: &str = "android-release";
const APK_FILE: &str = "Avalonz.apk";

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_CHUNK_LINE_BYTES: usize = 8 * 1024;
const MAX_TRAILER_BYTES: usize = 16 * 1024;
const DOWNLOAD_BUF_BYTES: usize = 64 * 1024;
const PROGRESS_MIN_STEP_BYTES: u32 = 64 * 1024;
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(50);

/// Validated Android release descriptor returned by [`crate::MobileNative::check_apk_update`].
#[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
#[non_exhaustive]
pub struct ApkRelease {
    /// Canonical SemVer version string declared in the release manifest.
    pub version: String,
    /// Validated GitHub Releases HTTPS APK download URL.
    pub url: String,
    /// Android `versionCode` build number declared in the release manifest.
    #[prop(skip_none)]
    pub build: Option<u32>,
    /// User-facing release notes declared in the release manifest.
    #[prop(skip_none)]
    pub notes: Option<String>,
}

/// Incremental transfer progress emitted by [`crate::MobileNative::download_apk`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsObject)]
#[non_exhaustive]
pub struct ApkDownloadProgress {
    /// Total bytes written to the staging file so far.
    pub received: u32,
    /// Declared `Content-Length` in bytes when supplied by the server.
    #[prop(skip_none)]
    pub total: Option<u32>,
}

fn path_in(root: &Path) -> PathBuf {
    root.join(RELEASE_DIR).join(APK_FILE)
}

pub(super) fn path(sys: &System) -> Result<PathBuf, JsError> {
    let roots = resolve_cache_roots(sys)?;
    Ok(path_in(&roots.primary))
}

fn abort_error() -> JsError {
    js_err_code("ABORT_ERR", "请求已取消").with("name", "AbortError")
}

#[derive(Clone)]
struct HttpAccessPolicy {
    access: Arc<Access>,
    refuse_connections: Option<RefuseConnections>,
}

impl HttpAccessPolicy {
    fn from_system(sys: &System) -> Self {
        Self {
            access: sys.access.clone(),
            refuse_connections: sys.refuse_connections.clone(),
        }
    }

    fn check(&self, url: &str) -> Result<(), JsError> {
        if !self.access.allows_http("GET", url) {
            return Err(JsError::access_denied(
                format!("an HTTP GET to `{url}` is not granted"),
                "network",
                url,
            ));
        }
        if let Some(refuse) = &self.refuse_connections {
            return Err(refuse(url));
        }
        Ok(())
    }
}

struct CancelGuard(watch::Sender<bool>);

impl Drop for CancelGuard {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

async fn wait_optional_abort(rx: &mut Option<watch::Receiver<bool>>) {
    let Some(rx) = rx.as_mut() else {
        std::future::pending::<()>().await;
        return;
    };
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

async fn wait_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

fn flatten_worker_result<T>(
    outcome: Result<Result<T, JsError>, tokio::task::JoinError>,
) -> Result<T, JsError> {
    match outcome {
        Ok(inner) => inner,
        Err(err) => Err(js_err(format!("APK 更新任务异常终止: {err}"))),
    }
}

async fn run_blocking<T, F>(handle: &tokio::runtime::Handle, op: F) -> Result<T, JsError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    handle
        .spawn_blocking(op)
        .await
        .map_err(|err| js_err(format!("APK 文件任务中断: {err}")))
}

fn parse_release_manifest(body: &[u8]) -> Result<ApkRelease, JsError> {
    #[derive(serde::Deserialize)]
    struct ManifestRecord {
        platform: Option<serde_json::Value>,
        version: Option<serde_json::Value>,
        build: Option<serde_json::Value>,
        tag: Option<serde_json::Value>,
        url: Option<serde_json::Value>,
        notes: Option<serde_json::Value>,
    }

    let invalid = || js_err_code("ERR_INVALID_ARGUMENT", "Android 更新清单无效");
    let record: ManifestRecord = serde_json::from_slice(body).map_err(|_| invalid())?;
    let platform = record
        .platform
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .ok_or_else(invalid)?;
    if platform != ReleasePlatform::Android.as_str() {
        return Err(invalid());
    }
    let version = record
        .version
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .filter(|raw| parse_stable_version(raw).is_some())
        .ok_or_else(invalid)?
        .to_owned();
    let build = record
        .build
        .as_ref()
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(invalid)?;
    let tag = record
        .tag
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .ok_or_else(invalid)?;
    validate_android_tag(tag, &version, build)
        .map_err(|err| js_err_code("ERR_INVALID_ARGUMENT", err))?;
    let notes = record
        .notes
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(invalid)?
        .to_owned();
    let raw_url = record
        .url
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .ok_or_else(invalid)?;
    let (url, _, _) = validate_android_apk_url(raw_url, Some(&version), Some(build), Some(tag))
        .map_err(|err| js_err_code("ERR_INVALID_ARGUMENT", err))?;
    Ok(ApkRelease {
        version,
        url: url.into(),
        build: Some(build),
        notes: Some(notes),
    })
}

struct ApkReceiverInner {
    target: PathBuf,
    file: Option<NamedTempFile>,
    size: Option<u32>,
    written: u32,
}

impl ApkReceiverInner {
    fn at(target: PathBuf, size: Option<u32>) -> Result<Self, JsError> {
        if size == Some(0) {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "APK 大小无效"));
        }
        let parent = target
            .parent()
            .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "APK 目标目录无效"))?;
        fs::create_dir_all(parent).map_err(io_js_err)?;
        let file = NamedTempFile::new_in(parent).map_err(io_js_err)?;
        Ok(Self {
            target,
            file: Some(file),
            size,
            written: 0,
        })
    }

    fn append_bytes(&mut self, bytes: &[u8]) -> Result<u32, JsError> {
        if bytes.len() > (self.size.unwrap_or(u32::MAX) - self.written) as usize {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "APK 数据长度无效"));
        }
        self.file
            .as_mut()
            .ok_or_else(|| js_err_code("ERR_SESSION_CLOSED", "接收已结束"))?
            .write_all(bytes)
            .map_err(io_js_err)?;
        self.written += bytes.len() as u32;
        Ok(self.written)
    }

    fn finish(&mut self) -> Result<(), JsError> {
        let file = self
            .file
            .take()
            .ok_or_else(|| js_err_code("ERR_SESSION_CLOSED", "接收已结束"))?;
        if self.written == 0 || self.size.is_some_and(|size| size != self.written) {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "APK 校验失败"));
        }
        file.as_file().sync_all().map_err(io_js_err)?;
        file.persist(&self.target).map_err(|err| {
            let code = io_err_code(&err.error).unwrap_or("ERR_STORAGE_UNAVAILABLE");
            js_err_code(code, err)
        })?;
        Ok(())
    }

    fn close(&mut self) {
        self.file.take();
    }
}

struct TlsStream {
    tcp: TcpStream,
    conn: rustls::ClientConnection,
    write_buf: Vec<u8>,
    write_pos: usize,
    read_buf: Vec<u8>,
    read_pos: usize,
    peer_eof: bool,
}

impl TlsStream {
    async fn connect(
        tcp: TcpStream,
        host: &str,
        tls_config: Arc<rustls::ClientConfig>,
    ) -> io::Result<Self> {
        let server_name = rustls::pki_types::ServerName::try_from(host.to_owned())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "无效的 TLS 主机名"))?;
        let conn = rustls::ClientConnection::new(tls_config, server_name)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
        let mut stream = Self {
            tcp,
            conn,
            write_buf: Vec::new(),
            write_pos: 0,
            read_buf: Vec::new(),
            read_pos: 0,
            peer_eof: false,
        };
        while stream.conn.is_handshaking() {
            stream.flush_tls_write().await?;
            if stream.conn.is_handshaking() {
                if stream.peer_eof || !stream.conn.wants_read() {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "TLS 握手期间连接意外关闭",
                    ));
                }
                stream.read_tls_once().await?;
            }
        }
        stream.flush_tls_write().await?;
        Ok(stream)
    }

    async fn flush_tls_write(&mut self) -> io::Result<()> {
        loop {
            while self.write_pos < self.write_buf.len() {
                self.tcp.writable().await?;
                match self.tcp.try_write(&self.write_buf[self.write_pos..]) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "TLS 写入连接已关闭",
                        ));
                    }
                    Ok(n) => self.write_pos += n,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(err) => return Err(err),
                }
            }
            self.write_buf.clear();
            self.write_pos = 0;
            if self.conn.wants_write() {
                self.conn.write_tls(&mut self.write_buf)?;
                if !self.write_buf.is_empty() {
                    continue;
                }
            }
            return Ok(());
        }
    }

    fn drain_plaintext(&mut self) -> io::Result<()> {
        let mut tmp = [0u8; 16 * 1024];
        loop {
            match self.conn.reader().read(&mut tmp) {
                Ok(0) => {
                    self.peer_eof = true;
                    break;
                }
                Ok(n) => self.read_buf.extend_from_slice(&tmp[..n]),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    async fn read_tls_once(&mut self) -> io::Result<()> {
        let mut raw = [0u8; 16 * 1024];
        let n = loop {
            self.tcp.readable().await?;
            match self.tcp.try_read(&mut raw) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "TLS 连接在收到 close_notify 前意外关闭",
                    ));
                }
                Ok(n) => break n,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Err(err),
            }
        };
        let mut cursor = Cursor::new(&raw[..n]);
        while (cursor.position() as usize) < n {
            let consumed = self.conn.read_tls(&mut cursor)?;
            self.conn
                .process_new_packets()
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
            self.drain_plaintext()?;
            if self.peer_eof {
                break;
            }
            if consumed == 0 && (cursor.position() as usize) < n {
                // Retry after process_new_packets drained the incoming buffer.
                let retry = self.conn.read_tls(&mut cursor)?;
                if retry == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "TLS 接收缓冲停滞",
                    ));
                }
                self.conn
                    .process_new_packets()
                    .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
                self.drain_plaintext()?;
                if self.peer_eof {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.conn.writer().write_all(data)?;
        self.flush_tls_write().await
    }

    async fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.read_pos < self.read_buf.len() {
                let avail = self.read_buf.len() - self.read_pos;
                let n = out.len().min(avail);
                out[..n].copy_from_slice(&self.read_buf[self.read_pos..self.read_pos + n]);
                self.read_pos += n;
                if self.read_pos == self.read_buf.len() {
                    self.read_buf.clear();
                    self.read_pos = 0;
                }
                return Ok(n);
            }
            if self.peer_eof {
                return Ok(0);
            }
            if self.conn.wants_write() {
                self.flush_tls_write().await?;
            }
            self.read_tls_once().await?;
        }
    }
}

enum HttpStream {
    Tls(Box<TlsStream>),
}

impl HttpStream {
    async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        match self {
            Self::Tls(tls) => tls.write_all(data).await,
        }
    }

    async fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tls(tls) => tls.read(out).await,
        }
    }
}

#[derive(Clone, Default)]
struct HttpTestHooks {
    #[cfg(test)]
    connect_addr: Option<std::net::SocketAddr>,
    #[cfg(test)]
    tls_config: Option<Arc<rustls::ClientConfig>>,
}

async fn connect_http(url: &Url, hooks: &HttpTestHooks) -> Result<HttpStream, JsError> {
    if url.scheme() != "https" {
        return Err(js_err_code("ERR_INVALID_ARGUMENT", "仅支持 HTTPS 更新请求"));
    }
    #[cfg(test)]
    if let Some((addr, tls_config)) = hooks.connect_addr.zip(hooks.tls_config.clone()) {
        let tcp = TcpStream::connect(addr).await.map_err(io_js_err)?;
        let _ = tcp.set_nodelay(true);
        let host = url
            .host_str()
            .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "缺少更新主机名"))?;
        let tls = TlsStream::connect(tcp, host, tls_config)
            .await
            .map_err(io_js_err)?;
        return Ok(HttpStream::Tls(Box::new(tls)));
    }
    let _ = hooks;
    let host = url
        .host_str()
        .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "缺少更新主机名"))?;
    let port = url.port_or_known_default().unwrap_or(443);
    let tcp = TcpStream::connect((host, port)).await.map_err(io_js_err)?;
    let _ = tcp.set_nodelay(true);
    let tls = TlsStream::connect(tcp, host, shared_tls_config())
        .await
        .map_err(io_js_err)?;
    Ok(HttpStream::Tls(Box::new(tls)))
}

fn format_get_request(url: &Url) -> Result<Vec<u8>, JsError> {
    let host = url
        .host_str()
        .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "缺少更新主机名"))?;
    let host_header = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    Ok(format!(
        "GET {target} HTTP/1.1\r\nHost: {host_header}\r\nAccept-Encoding: identity\r\nConnection: close\r\nUser-Agent: Avalonz-Mobile\r\n\r\n"
    )
    .into_bytes())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyFraming {
    ContentLength(u64),
    Chunked,
    CloseDelimited,
}

struct ParsedHeaders {
    status: u16,
    location: Result<Option<String>, JsError>,
    framing: Result<BodyFraming, JsError>,
    unsupported_encoding: bool,
}

fn parse_http_headers(raw: &[u8], invalid_msg: &str) -> Result<ParsedHeaders, JsError> {
    let invalid = || js_err_code("ERR_INVALID_ARGUMENT", invalid_msg);
    let trimmed = raw.strip_suffix(b"\n").ok_or_else(invalid)?;
    let mut lines = trimmed.split(|&b| b == b'\n');
    let first = lines.next().ok_or_else(invalid)?;
    let status_line = first.strip_suffix(b"\r").ok_or_else(invalid)?;
    if status_line.contains(&b'\r') {
        return Err(invalid());
    }
    let rest = status_line
        .strip_prefix(b"HTTP/1.1 ")
        .or_else(|| status_line.strip_prefix(b"HTTP/1.0 "))
        .ok_or_else(invalid)?;
    if rest.len() < 3 || !rest[..3].iter().all(u8::is_ascii_digit) {
        return Err(invalid());
    }
    if rest.len() > 3 && rest[3] != b' ' {
        return Err(invalid());
    }
    let status_str = std::str::from_utf8(&rest[..3]).map_err(|_| invalid())?;
    let status: u16 = status_str.parse().map_err(|_| invalid())?;

    let mut location: Option<String> = None;
    let mut location_error = false;
    let mut content_length: Option<u64> = None;
    let mut has_transfer_encoding = false;
    let mut is_chunked = false;
    let mut framing_error = false;
    let mut unsupported_encoding = false;

    for raw_line in lines {
        let line = raw_line.strip_suffix(b"\r").ok_or_else(invalid)?;
        if line.is_empty() || line.contains(&b'\r') || matches!(line.first(), Some(b' ' | b'\t')) {
            return Err(invalid());
        }
        let colon = line.iter().position(|&b| b == b':').ok_or_else(invalid)?;
        let name = std::str::from_utf8(&line[..colon])
            .map_err(|_| invalid())?
            .trim();
        if name.is_empty() {
            return Err(invalid());
        }
        let raw_value = &line[colon + 1..];

        if name.eq_ignore_ascii_case("location") {
            match std::str::from_utf8(raw_value).ok().map(str::trim) {
                Some(trimmed) if !trimmed.is_empty() && location.is_none() => {
                    location = Some(trimmed.to_owned());
                }
                _ => {
                    location_error = true;
                }
            }
            continue;
        }

        let value = std::str::from_utf8(raw_value).unwrap_or("").trim();

        if name.eq_ignore_ascii_case("content-length") {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                framing_error = true;
            } else if let Ok(parsed) = value.parse::<u64>() {
                if content_length.is_some_and(|prev| prev != parsed) {
                    framing_error = true;
                } else {
                    content_length = Some(parsed);
                }
            } else {
                framing_error = true;
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            let tokens: Vec<&str> = value
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .collect();
            has_transfer_encoding = true;
            if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("chunked") {
                is_chunked = true;
            } else {
                framing_error = true;
            }
        } else if name.eq_ignore_ascii_case("content-encoding")
            && !value.is_empty()
            && !value.eq_ignore_ascii_case("identity")
        {
            unsupported_encoding = true;
        }
    }

    let location = if location_error {
        Err(js_err_code("ERR_REDIRECT_BLOCKED", "重定向 Location 响应头无效"))
    } else {
        Ok(location)
    };

    let framing = if framing_error || (has_transfer_encoding && content_length.is_some()) {
        Err(invalid())
    } else if is_chunked {
        Ok(BodyFraming::Chunked)
    } else if let Some(len) = content_length {
        Ok(BodyFraming::ContentLength(len))
    } else {
        Ok(BodyFraming::CloseDelimited)
    };

    Ok(ParsedHeaders {
        status,
        location,
        framing,
        unsupported_encoding,
    })
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn resolve_redirect_target(
    current: &Url,
    headers: &ParsedHeaders,
    redirects: usize,
    visited: &mut HashSet<String>,
    action: &str,
) -> Result<Url, JsError> {
    if redirects >= MAX_RELEASE_REDIRECTS {
        return Err(js_err_code(
            "ERR_REDIRECT_BLOCKED",
            format!("{action}失败：重定向次数超过上限 ({MAX_RELEASE_REDIRECTS})"),
        ));
    }
    let raw_location = match &headers.location {
        Ok(Some(value)) => value.as_str(),
        Ok(None) => {
            return Err(js_err_code(
                "ERR_REDIRECT_BLOCKED",
                format!(
                    "{action}失败：重定向缺少 Location 响应头 (HTTP {})",
                    headers.status
                ),
            ));
        }
        Err(_) => {
            return Err(js_err_code(
                "ERR_REDIRECT_BLOCKED",
                format!(
                    "{action}失败：重定向 Location 响应头无效 (HTTP {})",
                    headers.status
                ),
            ));
        }
    };
    if raw_location.contains('\\')
        || raw_location
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(js_err_code(
            "ERR_REDIRECT_BLOCKED",
            format!("{action}失败：重定向地址包含非法字符"),
        ));
    }
    let next = current.join(raw_location).map_err(|_| {
        js_err_code(
            "ERR_REDIRECT_BLOCKED",
            format!("{action}失败：重定向地址无效"),
        )
    })?;
    if let Err(err) = validate_release_redirect_url(&next) {
        return Err(js_err_code(
            "ERR_REDIRECT_BLOCKED",
            format!("{action}失败：{err}"),
        ));
    }
    if !visited.insert(next.as_str().to_owned()) {
        return Err(js_err_code(
            "ERR_REDIRECT_BLOCKED",
            format!("{action}失败：检测到重定向循环"),
        ));
    }
    Ok(next)
}

async fn open_get_with_redirects(
    initial_url: Url,
    policy: &HttpAccessPolicy,
    invalid_msg: &str,
    action: &str,
    cancel_rx: &watch::Receiver<bool>,
    hooks: &HttpTestHooks,
) -> Result<(HttpStream, ParsedHeaders, Vec<u8>), JsError> {
    let mut current_url = initial_url;
    let mut visited = HashSet::from([current_url.as_str().to_owned()]);
    let mut redirects = 0usize;

    loop {
        if *cancel_rx.borrow() {
            return Err(abort_error());
        }
        let mut stream = connect_http(&current_url, hooks).await?;
        let req = format_get_request(&current_url)?;
        stream.write_all(&req).await.map_err(io_js_err)?;
        let (headers, initial_body) = read_response_head(&mut stream, invalid_msg).await?;
        if is_redirect_status(headers.status) {
            let next =
                resolve_redirect_target(&current_url, &headers, redirects, &mut visited, action)?;
            policy.check(next.as_str())?;
            current_url = next;
            redirects += 1;
            drop(stream);
            continue;
        }
        return Ok((stream, headers, initial_body));
    }
}

async fn read_response_head(
    stream: &mut HttpStream,
    invalid_msg: &str,
) -> Result<(ParsedHeaders, Vec<u8>), JsError> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", invalid_msg));
        }
        let n = stream.read(&mut tmp).await.map_err(io_js_err)?;
        if n == 0 {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", invalid_msg));
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).position(|w| w == b"\r\n\r\n").is_none() && buf.len() > MAX_HEADER_BYTES {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", invalid_msg));
        }
    };
    let parsed = parse_http_headers(&buf[..header_end + 2], invalid_msg)?;
    let initial_body = buf[header_end + 4..].to_vec();
    Ok((parsed, initial_body))
}

async fn read_stream_with_cancel(
    stream: &mut HttpStream,
    buf: &mut [u8],
    timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<usize, JsError> {
    if *cancel_rx.borrow() {
        return Err(abort_error());
    }
    tokio::select! {
        biased;
        _ = wait_cancel(cancel_rx) => Err(abort_error()),
        res = time::timeout(timeout, stream.read(buf)) => {
            res.map_err(|_| js_err_code("ETIMEDOUT", "更新下载超时"))?
                .map_err(io_js_err)
        }
    }
}

struct BufferedHttpReader<'a> {
    stream: &'a mut HttpStream,
    buf: Vec<u8>,
    pos: usize,
    read_timeout: Duration,
    cancel_rx: &'a mut watch::Receiver<bool>,
}

impl<'a> BufferedHttpReader<'a> {
    fn new(
        stream: &'a mut HttpStream,
        initial: Vec<u8>,
        read_timeout: Duration,
        cancel_rx: &'a mut watch::Receiver<bool>,
    ) -> Self {
        Self {
            stream,
            buf: initial,
            pos: 0,
            read_timeout,
            cancel_rx,
        }
    }

    fn compact_if_empty(&mut self) {
        if self.pos >= self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos > 4096 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
    }

    async fn fill(&mut self) -> Result<usize, JsError> {
        self.compact_if_empty();
        let mut tmp = [0u8; DOWNLOAD_BUF_BYTES];
        let n = read_stream_with_cancel(self.stream, &mut tmp, self.read_timeout, self.cancel_rx)
            .await?;
        if n > 0 {
            self.buf.extend_from_slice(&tmp[..n]);
        }
        Ok(n)
    }

    async fn read_line_crlf(&mut self, max_len: usize, invalid_msg: &str) -> Result<Vec<u8>, JsError> {
        loop {
            let slice = &self.buf[self.pos..];
            if let Some(rel) = slice.windows(2).position(|w| w == b"\r\n") {
                if rel > max_len {
                    return Err(js_err_code("ERR_INVALID_ARGUMENT", invalid_msg));
                }
                let line = slice[..rel].to_vec();
                self.pos += rel + 2;
                self.compact_if_empty();
                return Ok(line);
            }
            if slice.len() > max_len + 1 {
                return Err(js_err_code("ERR_INVALID_ARGUMENT", invalid_msg));
            }
            if self.fill().await? == 0 {
                return Err(js_err_code("ERR_INVALID_ARGUMENT", invalid_msg));
            }
        }
    }

    async fn read_chunk_slice(&mut self, max_bytes: usize) -> Result<Option<Vec<u8>>, JsError> {
        if self.pos >= self.buf.len() && self.fill().await? == 0 {
            return Ok(None);
        }
        let avail = self.buf.len() - self.pos;
        let take = avail.min(max_bytes);
        let chunk = self.buf[self.pos..self.pos + take].to_vec();
        self.pos += take;
        self.compact_if_empty();
        Ok(Some(chunk))
    }

    async fn expect_crlf(&mut self, invalid_msg: &str) -> Result<(), JsError> {
        while self.buf.len() - self.pos < 2 {
            if self.fill().await? == 0 {
                return Err(js_err_code("ERR_INVALID_ARGUMENT", invalid_msg));
            }
        }
        if &self.buf[self.pos..self.pos + 2] != b"\r\n" {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", invalid_msg));
        }
        self.pos += 2;
        self.compact_if_empty();
        Ok(())
    }
}

async fn read_manifest_body(
    stream: &mut HttpStream,
    framing: BodyFraming,
    initial_body: Vec<u8>,
    timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<u8>, JsError> {
    let invalid = || js_err_code("ERR_INVALID_ARGUMENT", "Android 更新清单无效");
    let mut out = Vec::new();
    match framing {
        BodyFraming::ContentLength(expected) => {
            if expected > MAX_MANIFEST_BYTES as u64 {
                return Err(invalid());
            }
            let expected_usize = expected as usize;
            if initial_body.len() > expected_usize {
                return Err(invalid());
            }
            out.extend_from_slice(&initial_body);
            let mut tmp = [0u8; 8192];
            while out.len() < expected_usize {
                let n = read_stream_with_cancel(stream, &mut tmp, timeout, cancel_rx).await?;
                if n == 0 {
                    return Err(invalid());
                }
                if out.len() + n > expected_usize {
                    return Err(invalid());
                }
                out.extend_from_slice(&tmp[..n]);
            }
        }
        BodyFraming::Chunked => {
            let mut reader = BufferedHttpReader::new(stream, initial_body, timeout, cancel_rx);
            loop {
                let line = reader
                    .read_line_crlf(MAX_CHUNK_LINE_BYTES, "Android 更新清单无效")
                    .await?;
                let size_part = line.split(|&b| b == b';').next().unwrap_or(&[]);
                let size_str = std::str::from_utf8(size_part).map_err(|_| invalid())?.trim();
                if size_str.is_empty() || !size_str.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(invalid());
                }
                let mut remaining = usize::from_str_radix(size_str, 16).map_err(|_| invalid())?;
                if remaining == 0 {
                    let mut trailer_bytes = 0usize;
                    loop {
                        let trailer = reader
                            .read_line_crlf(MAX_CHUNK_LINE_BYTES, "Android 更新清单无效")
                            .await?;
                        if trailer.is_empty() {
                            break;
                        }
                        trailer_bytes = trailer_bytes.saturating_add(trailer.len() + 2);
                        if trailer_bytes > MAX_TRAILER_BYTES {
                            return Err(invalid());
                        }
                    }
                    break;
                }
                if out.len().saturating_add(remaining) > MAX_MANIFEST_BYTES {
                    return Err(invalid());
                }
                while remaining > 0 {
                    let Some(slice) = reader.read_chunk_slice(remaining).await? else {
                        return Err(invalid());
                    };
                    out.extend_from_slice(&slice);
                    remaining -= slice.len();
                }
                reader.expect_crlf("Android 更新清单无效").await?;
            }
        }
        BodyFraming::CloseDelimited => {
            if initial_body.len() > MAX_MANIFEST_BYTES {
                return Err(invalid());
            }
            out.extend_from_slice(&initial_body);
            let mut tmp = [0u8; 8192];
            loop {
                let n = read_stream_with_cancel(stream, &mut tmp, timeout, cancel_rx).await?;
                if n == 0 {
                    break;
                }
                if out.len() + n > MAX_MANIFEST_BYTES {
                    return Err(invalid());
                }
                out.extend_from_slice(&tmp[..n]);
            }
        }
    }
    Ok(out)
}

async fn check_apk_update_worker(
    manifest_url: Url,
    policy: HttpAccessPolicy,
    mut cancel_rx: watch::Receiver<bool>,
    hooks: HttpTestHooks,
) -> Result<Option<ApkRelease>, JsError> {
    let timeout = MANIFEST_TIMEOUT;
    let mut body_cancel = cancel_rx.clone();
    let work = async {
        let (mut stream, headers, initial_body) = open_get_with_redirects(
            manifest_url,
            &policy,
            "Android 更新清单无效",
            "检查更新",
            &body_cancel,
            &hooks,
        )
        .await?;
        if headers.status == 404 {
            return Ok(None);
        }
        if (300..400).contains(&headers.status) {
            return Err(js_err_code(
                "ERR_REDIRECT_BLOCKED",
                format!("检查更新失败：拒绝重定向 (HTTP {})", headers.status),
            ));
        }
        if headers.status != 200 {
            return Err(js_err(format!("检查更新失败 (HTTP {})", headers.status)));
        }
        if headers.unsupported_encoding {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "Android 更新清单无效"));
        }
        let framing = headers.framing?;
        let body =
            read_manifest_body(&mut stream, framing, initial_body, timeout, &mut body_cancel)
                .await?;
        parse_release_manifest(&body).map(Some)
    };

    tokio::select! {
        biased;
        _ = wait_cancel(&mut cancel_rx) => Err(abort_error()),
        res = time::timeout(timeout, work) => {
            res.map_err(|_| js_err_code("ETIMEDOUT", "检查更新超时"))?
        }
    }
}

pub(super) async fn check_apk_update(
    sys: System,
    signal: Option<SessionAbortSignal>,
) -> Result<Option<ApkRelease>, JsError> {
    check_apk_update_with(sys, signal, HttpTestHooks::default()).await
}

async fn check_apk_update_with(
    sys: System,
    signal: Option<SessionAbortSignal>,
    hooks: HttpTestHooks,
) -> Result<Option<ApkRelease>, JsError> {
    if signal.as_ref().is_some_and(SessionAbortSignal::is_aborted) {
        return Err(abort_error());
    }
    let policy = HttpAccessPolicy::from_system(&sys);
    policy.check(ANDROID_UPDATE_MANIFEST_URL)?;
    let manifest_url = Url::parse(ANDROID_UPDATE_MANIFEST_URL).expect("static manifest url");

    let (cancel_tx, cancel_rx) = watch::channel(false);
    let cancel_guard = CancelGuard(cancel_tx.clone());
    let runtime = shared_runtime_handle();
    let mut worker = runtime.spawn(check_apk_update_worker(
        manifest_url,
        policy,
        cancel_rx,
        hooks,
    ));

    let mut abort_rx = signal.as_ref().map(SessionAbortSignal::subscribe);
    let result = tokio::select! {
        biased;
        _ = wait_optional_abort(&mut abort_rx) => {
            cancel_tx.send_replace(true);
            let _ = (&mut worker).await;
            Err(abort_error())
        }
        outcome = &mut worker => flatten_worker_result(outcome),
    };
    drop(cancel_guard);
    result
}

async fn download_apk_worker(
    runtime: tokio::runtime::Handle,
    url: Url,
    policy: HttpAccessPolicy,
    target: PathBuf,
    progress_tx: watch::Sender<Option<ApkDownloadProgress>>,
    mut cancel_rx: watch::Receiver<bool>,
    hooks: HttpTestHooks,
) -> Result<(), JsError> {
    let head_cancel = cancel_rx.clone();
    let connect_and_head = open_get_with_redirects(
        url,
        &policy,
        "APK 下载响应无效",
        "下载 APK",
        &head_cancel,
        &hooks,
    );

    let (mut stream, headers, initial_body) = tokio::select! {
        biased;
        _ = wait_cancel(&mut cancel_rx) => return Err(abort_error()),
        res = time::timeout(DOWNLOAD_CONNECT_TIMEOUT, connect_and_head) => {
            res.map_err(|_| js_err_code("ETIMEDOUT", "下载 APK 超时"))??
        }
    };

    if (300..400).contains(&headers.status) {
        return Err(js_err_code(
            "ERR_REDIRECT_BLOCKED",
            format!("下载 APK 失败：拒绝重定向 (HTTP {})", headers.status),
        ));
    }
    if headers.status != 200 {
        return Err(js_err(format!("下载 APK 失败 (HTTP {})", headers.status)));
    }
    if headers.unsupported_encoding {
        return Err(js_err_code("ERR_INVALID_ARGUMENT", "APK 下载响应无效"));
    }
    let framing = headers.framing?;
    let expected_size = match framing {
        BodyFraming::ContentLength(len) => {
            if len == 0 || len > u64::from(u32::MAX) {
                return Err(js_err_code("ERR_INVALID_ARGUMENT", "APK 下载响应无效"));
            }
            Some(len as u32)
        }
        BodyFraming::Chunked | BodyFraming::CloseDelimited => None,
    };

    let _ = progress_tx.send(Some(ApkDownloadProgress {
        received: 0,
        total: expected_size,
    }));

    let mut receiver =
        Some(run_blocking(&runtime, move || ApkReceiverInner::at(target, expected_size)).await??);

    let transfer_result = stream_apk_to_receiver(
        &runtime,
        &mut stream,
        framing,
        initial_body,
        expected_size,
        &mut receiver,
        &progress_tx,
        &mut cancel_rx,
        DOWNLOAD_READ_TIMEOUT,
    )
    .await;

    if let Err(err) = transfer_result {
        if let Some(mut inner) = receiver.take() {
            let _ = runtime.spawn_blocking(move || inner.close()).await;
        }
        return Err(err);
    }

    if *cancel_rx.borrow() {
        if let Some(mut inner) = receiver.take() {
            let _ = runtime.spawn_blocking(move || inner.close()).await;
        }
        return Err(abort_error());
    }

    let mut inner = receiver
        .take()
        .ok_or_else(|| js_err_code("ERR_SESSION_CLOSED", "接收已结束"))?;
    run_blocking(&runtime, move || inner.finish()).await??;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn stream_apk_to_receiver(
    runtime: &tokio::runtime::Handle,
    stream: &mut HttpStream,
    framing: BodyFraming,
    initial_body: Vec<u8>,
    expected_size: Option<u32>,
    receiver: &mut Option<ApkReceiverInner>,
    progress_tx: &watch::Sender<Option<ApkDownloadProgress>>,
    cancel_rx: &mut watch::Receiver<bool>,
    read_timeout: Duration,
) -> Result<(), JsError> {
    let mut last_written = 0u32;
    let mut last_reported = 0u32;
    let mut last_report_at = Instant::now();

    macro_rules! write_chunk {
        ($chunk:expr) => {{
            let bytes: Vec<u8> = $chunk;
            if !bytes.is_empty() {
                if *cancel_rx.borrow() {
                    return Err(abort_error());
                }
                let mut inner = receiver
                    .take()
                    .ok_or_else(|| js_err_code("ERR_SESSION_CLOSED", "接收已结束"))?;
                let (inner, write_res) = run_blocking(runtime, move || {
                    let res = inner.append_bytes(&bytes);
                    (inner, res)
                })
                .await?;
                *receiver = Some(inner);
                let written = write_res?;
                last_written = written;
                let reached_end = expected_size.is_some_and(|total| written >= total);
                if reached_end
                    || written.saturating_sub(last_reported) >= PROGRESS_MIN_STEP_BYTES
                    || last_report_at.elapsed() >= PROGRESS_MIN_INTERVAL
                {
                    last_reported = written;
                    last_report_at = Instant::now();
                    let _ = progress_tx.send(Some(ApkDownloadProgress {
                        received: written,
                        total: expected_size,
                    }));
                }
            }
        }};
    }

    match framing {
        BodyFraming::ContentLength(expected) => {
            if !initial_body.is_empty() {
                write_chunk!(initial_body);
            }
            let mut tmp = vec![0u8; DOWNLOAD_BUF_BYTES];
            while u64::from(last_written) < expected {
                let n = read_stream_with_cancel(stream, &mut tmp, read_timeout, cancel_rx).await?;
                if n == 0 {
                    break;
                }
                write_chunk!(tmp[..n].to_vec());
            }
        }
        BodyFraming::Chunked => {
            let invalid = || js_err_code("ERR_INVALID_ARGUMENT", "APK 下载响应无效");
            let mut reader_cancel = cancel_rx.clone();
            let mut reader =
                BufferedHttpReader::new(stream, initial_body, read_timeout, &mut reader_cancel);
            loop {
                let line = reader
                    .read_line_crlf(MAX_CHUNK_LINE_BYTES, "APK 下载响应无效")
                    .await?;
                let size_part = line.split(|&b| b == b';').next().unwrap_or(&[]);
                let size_str = std::str::from_utf8(size_part)
                    .map_err(|_| invalid())?
                    .trim();
                if size_str.is_empty() || !size_str.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(invalid());
                }
                let mut remaining = usize::from_str_radix(size_str, 16).map_err(|_| invalid())?;
                if remaining == 0 {
                    let mut trailer_bytes = 0usize;
                    loop {
                        let trailer = reader
                            .read_line_crlf(MAX_CHUNK_LINE_BYTES, "APK 下载响应无效")
                            .await?;
                        if trailer.is_empty() {
                            break;
                        }
                        trailer_bytes = trailer_bytes.saturating_add(trailer.len() + 2);
                        if trailer_bytes > MAX_TRAILER_BYTES {
                            return Err(invalid());
                        }
                    }
                    break;
                }
                while remaining > 0 {
                    let take = remaining.min(DOWNLOAD_BUF_BYTES);
                    let Some(slice) = reader.read_chunk_slice(take).await? else {
                        return Err(js_err_code("ERR_INVALID_ARGUMENT", "APK 校验失败"));
                    };
                    let len = slice.len();
                    write_chunk!(slice);
                    remaining -= len;
                }
                reader.expect_crlf("APK 下载响应无效").await?;
            }
        }
        BodyFraming::CloseDelimited => {
            if !initial_body.is_empty() {
                write_chunk!(initial_body);
            }
            let mut tmp = vec![0u8; DOWNLOAD_BUF_BYTES];
            loop {
                let n = read_stream_with_cancel(stream, &mut tmp, read_timeout, cancel_rx).await?;
                if n == 0 {
                    break;
                }
                write_chunk!(tmp[..n].to_vec());
            }
        }
    }

    if last_written != last_reported {
        let _ = progress_tx.send(Some(ApkDownloadProgress {
            received: last_written,
            total: expected_size,
        }));
    }
    Ok(())
}

pub(super) async fn download_apk(
    sys: System,
    url: String,
    on_progress: Option<Callback<ApkDownloadProgress>>,
    signal: Option<SessionAbortSignal>,
) -> Result<(), JsError> {
    download_apk_with(
        sys,
        url,
        |progress| {
            if let Some(cb) = &on_progress {
                cb.post(progress);
            }
        },
        on_progress.is_some(),
        signal,
        HttpTestHooks::default(),
    )
    .await
}

async fn download_apk_with(
    sys: System,
    url: String,
    mut emit_progress: impl FnMut(ApkDownloadProgress),
    track_progress: bool,
    signal: Option<SessionAbortSignal>,
    hooks: HttpTestHooks,
) -> Result<(), JsError> {
    if signal.as_ref().is_some_and(SessionAbortSignal::is_aborted) {
        return Err(abort_error());
    }
    let (validated, _, _) = validate_android_apk_url(&url, None, None, None)
        .map_err(|err| js_err_code("ERR_INVALID_ARGUMENT", err))?;
    let policy = HttpAccessPolicy::from_system(&sys);
    policy.check(validated.as_str())?;
    let target = path(&sys)?;

    let (cancel_tx, cancel_rx) = watch::channel(false);
    let cancel_guard = CancelGuard(cancel_tx.clone());
    let (progress_tx, mut progress_rx) = watch::channel::<Option<ApkDownloadProgress>>(None);

    let runtime = shared_runtime_handle();
    let worker_runtime = runtime.clone();
    let mut worker = runtime.spawn(download_apk_worker(
        worker_runtime,
        validated,
        policy,
        target,
        progress_tx,
        cancel_rx,
        hooks,
    ));

    let mut abort_rx = signal.as_ref().map(SessionAbortSignal::subscribe);
    let mut last_posted: Option<ApkDownloadProgress> = None;

    let result = loop {
        tokio::select! {
            biased;
            _ = wait_optional_abort(&mut abort_rx) => {
                cancel_tx.send_replace(true);
                let _ = (&mut worker).await;
                break Err(abort_error());
            }
            changed = progress_rx.changed(), if track_progress => {
                if changed.is_ok() {
                    if let Some(progress) = *progress_rx.borrow_and_update()
                        && last_posted != Some(progress)
                    {
                        last_posted = Some(progress);
                        emit_progress(progress);
                    }
                } else {
                    break flatten_worker_result((&mut worker).await);
                }
            }
            outcome = &mut worker => {
                break flatten_worker_result(outcome);
            }
        }
    };

    drop(cancel_guard);
    if result.is_ok()
        && track_progress
        && let Some(progress) = *progress_rx.borrow_and_update()
        && last_posted != Some(progress)
    {
        emit_progress(progress);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::access::Capabilities;
    use std::net::SocketAddr;
    use tokio::net::TcpListener;

    const VALID_APK_URL: &str =
        "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk";

    fn system_with_dirs(cache_dir: Option<PathBuf>, data_dir: Option<PathBuf>) -> System {
        let mut sys = System::default();
        sys.paths.cache_dir = cache_dir;
        sys.data_dir = data_dir;
        sys.access = Arc::new(Access::all());
        sys
    }

    fn system_with_hosts(
        cache_dir: Option<PathBuf>,
        data_dir: Option<PathBuf>,
        hosts: &[&str],
    ) -> System {
        let caps = Capabilities::from_json(&serde_json::json!({
            "network": { "hosts": hosts }
        }))
        .expect("valid test network capabilities");
        let mut sys = system_with_dirs(cache_dir, data_dir);
        sys.access = Arc::new(Access {
            declared: caps,
            granted: None,
        });
        sys
    }

    fn valid_manifest_json() -> String {
        serde_json::json!({
            "platform": "android",
            "version": "0.2.59",
            "build": 61,
            "tag": "android-v0.2.59+61",
            "url": VALID_APK_URL,
            "notes": "修复已知问题，优化操作体验\n",
            "commit": "0123456789abcdef",
            "fileName": "Avalonz.apk"
        })
        .to_string()
    }

    async fn write_tcp_all(tcp: &mut TcpStream, data: &[u8]) {
        let mut offset = 0;
        while offset < data.len() {
            tcp.writable().await.expect("tcp writable");
            match tcp.try_write(&data[offset..]) {
                Ok(0) => panic!("unexpected zero write"),
                Ok(n) => offset += n,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => panic!("tcp write failed: {err}"),
            }
        }
    }

    #[test]
    fn validates_android_manifest_tag_build_notes_and_url() {
        let parsed =
            parse_release_manifest(valid_manifest_json().as_bytes()).expect("valid manifest");
        assert_eq!(
            parsed,
            ApkRelease {
                version: "0.2.59".into(),
                url: VALID_APK_URL.into(),
                build: Some(61),
                notes: Some("修复已知问题，优化操作体验".into()),
            }
        );

        for variant_url in [
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2b61/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59+61/Avalonz.apk",
        ] {
            let manifest = serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": variant_url,
                "notes": "优化体验"
            })
            .to_string();
            let release =
                parse_release_manifest(manifest.as_bytes()).expect("accepted plus encoding");
            assert_eq!(release.url, variant_url);
            assert_eq!(release.build, Some(61));
            assert_eq!(release.notes.as_deref(), Some("优化体验"));
        }

        let invalid_manifests = [
            "null".to_owned(),
            "[]".to_owned(),
            "{}".to_owned(),
            // Wrong or missing platform.
            serde_json::json!({
                "platform": "windows",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": VALID_APK_URL,
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": VALID_APK_URL,
                "notes": "ok"
            })
            .to_string(),
            // Non-strict or prerelease versions.
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59-rc.1",
                "build": 61,
                "tag": "android-v0.2.59-rc.1+61",
                "url": "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59-rc.1%2B61/Avalonz.apk",
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2",
                "build": 61,
                "tag": "android-v0.2+61",
                "url": "https://github.com/Arturia552/avaloon/releases/download/android-v0.2%2B61/Avalonz.apk",
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "01.2.59",
                "build": 61,
                "tag": "android-v01.2.59+61",
                "url": "https://github.com/Arturia552/avaloon/releases/download/android-v01.2.59%2B61/Avalonz.apk",
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": " 0.2.59 ",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": VALID_APK_URL,
                "notes": "ok"
            })
            .to_string(),
            // Invalid build values.
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 0,
                "tag": "android-v0.2.59+0",
                "url": "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B0/Avalonz.apk",
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": "61",
                "tag": "android-v0.2.59+61",
                "url": VALID_APK_URL,
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61.5,
                "tag": "android-v0.2.59+61",
                "url": VALID_APK_URL,
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": u64::from(i32::MAX.unsigned_abs()) + 1,
                "tag": "android-v0.2.59+2147483648",
                "url": "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B2147483648/Avalonz.apk",
                "notes": "ok"
            })
            .to_string(),
            // Tag / build / version / URL consistency mismatches.
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+62",
                "url": VALID_APK_URL,
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59%2B61",
                "url": VALID_APK_URL,
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B62/Avalonz.apk",
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.60%2B61/Avalonz.apk",
                "notes": "ok"
            })
            .to_string(),
            // Missing or blank notes.
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": VALID_APK_URL
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": VALID_APK_URL,
                "notes": "   \n\t "
            })
            .to_string(),
            // Legacy R2 or non-GitHub / malformed URLs.
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": "https://5724979.xyz/avalonz/releases/android/0.2.59/Avalonz.apk",
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": "https://objects.githubusercontent.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
                "notes": "ok"
            })
            .to_string(),
            serde_json::json!({
                "platform": "android",
                "version": "0.2.59",
                "build": 61,
                "tag": "android-v0.2.59+61",
                "url": "https://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz-setup.exe",
                "notes": "ok"
            })
            .to_string(),
        ];

        for bad_manifest in invalid_manifests {
            assert!(
                parse_release_manifest(bad_manifest.as_bytes()).is_err(),
                "expected invalid manifest: {bad_manifest}"
            );
        }
    }

    #[test]
    fn parse_http_headers_extracts_location_and_rejects_ambiguous_location() {
        let parsed = parse_http_headers(
            b"HTTP/1.1 302 Found\r\nlocation:  https://release-assets.githubusercontent.com/asset/1?sig=ok \r\nContent-Length: 0\r\n",
            "invalid",
        )
        .expect("parse redirect headers");
        assert_eq!(parsed.status, 302);
        assert_eq!(
            parsed.location.expect("valid location").as_deref(),
            Some("https://release-assets.githubusercontent.com/asset/1?sig=ok")
        );

        let dup = parse_http_headers(
            b"HTTP/1.1 302 Found\r\nLocation: https://objects.githubusercontent.com/a\r\nLocation: https://objects.githubusercontent.com/b\r\n",
            "invalid",
        )
        .expect("parse duplicate location headers");
        assert!(dup.location.is_err());

        let empty = parse_http_headers(b"HTTP/1.1 302 Found\r\nLocation:   \r\n", "invalid")
            .expect("parse empty location header");
        assert!(empty.location.is_err());
    }

    #[derive(Debug)]
    struct TestTlsSigner;

    impl rustls::sign::Signer for TestTlsSigner {
        fn sign(&self, _message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
            Ok(vec![0u8; 64])
        }

        fn scheme(&self) -> rustls::SignatureScheme {
            rustls::SignatureScheme::ED25519
        }
    }

    #[derive(Debug)]
    struct TestTlsSigningKey;

    impl rustls::sign::SigningKey for TestTlsSigningKey {
        fn choose_scheme(
            &self,
            offered: &[rustls::SignatureScheme],
        ) -> Option<Box<dyn rustls::sign::Signer>> {
            offered
                .contains(&rustls::SignatureScheme::ED25519)
                .then(|| Box::new(TestTlsSigner) as Box<dyn rustls::sign::Signer>)
        }

        fn algorithm(&self) -> rustls::SignatureAlgorithm {
            rustls::SignatureAlgorithm::ED25519
        }
    }

    #[derive(Debug)]
    struct AcceptAnyTestCert;

    impl rustls::client::danger::ServerCertVerifier for AcceptAnyTestCert {
        fn verify_server_cert(
            &self,
            _end_entity: &rustls::pki_types::CertificateDer<'_>,
            _intermediates: &[rustls::pki_types::CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp_response: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &rustls::pki_types::CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &rustls::pki_types::CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }

        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            vec![rustls::SignatureScheme::ED25519]
        }
    }

    fn test_tls_configs() -> (Arc<rustls::ServerConfig>, Arc<rustls::ClientConfig>) {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let certified_key = rustls::sign::CertifiedKey::new(
            vec![rustls::pki_types::CertificateDer::from(b"test-cert".to_vec())],
            Arc::new(TestTlsSigningKey),
        );
        let server = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .expect("server tls versions")
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(
                certified_key,
            )));
        let client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("client tls versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyTestCert))
            .with_no_client_auth();
        (Arc::new(server), Arc::new(client))
    }

    async fn flush_server_tls(tcp: &mut TcpStream, conn: &mut rustls::ServerConnection) {
        let mut buf = Vec::new();
        while conn.wants_write() {
            buf.clear();
            conn.write_tls(&mut buf).expect("server write_tls");
            if buf.is_empty() {
                break;
            }
            write_tcp_all(tcp, &buf).await;
        }
    }

    async fn read_server_tls_once(tcp: &mut TcpStream, conn: &mut rustls::ServerConnection) -> bool {
        let mut raw = [0u8; 4096];
        let n = loop {
            tcp.readable().await.expect("server tcp readable");
            match tcp.try_read(&mut raw) {
                Ok(0) => return false,
                Ok(n) => break n,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => panic!("server tcp read failed: {err}"),
            }
        };
        let mut cursor = Cursor::new(&raw[..n]);
        while (cursor.position() as usize) < n {
            let consumed = conn.read_tls(&mut cursor).expect("server read_tls");
            conn.process_new_packets()
                .expect("server process_new_packets");
            if consumed == 0 && (cursor.position() as usize) < n {
                let retry = conn.read_tls(&mut cursor).expect("server retry read_tls");
                assert!(retry > 0, "server tls receive buffer stalled");
                conn.process_new_packets()
                    .expect("server process_new_packets");
            }
        }
        true
    }

    struct ScriptedResponse {
        chunks: Vec<Vec<u8>>,
        send_close_notify: bool,
    }

    impl ScriptedResponse {
        fn single(bytes: impl Into<Vec<u8>>, send_close_notify: bool) -> Self {
            Self {
                chunks: vec![bytes.into()],
                send_close_notify,
            }
        }
    }

    async fn spawn_tls_script_server(
        server_config: Arc<rustls::ServerConfig>,
        responses: Vec<ScriptedResponse>,
    ) -> (
        SocketAddr,
        Arc<std::sync::Mutex<Vec<String>>>,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind tls loopback");
        let addr = listener.local_addr().expect("tls local addr");
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let mut held_sockets = Vec::new();
            let mut shutdown = false;
            for scripted in responses {
                let accepted = tokio::select! {
                    biased;
                    _ = &mut done_rx => {
                        shutdown = true;
                        break;
                    }
                    res = listener.accept() => res.expect("tls accept"),
                };
                let (mut socket, _) = accepted;
                let _ = socket.set_nodelay(true);
                let mut conn = rustls::ServerConnection::new(Arc::clone(&server_config))
                    .expect("server tls connection");
                let mut req = Vec::new();
                let mut plain = [0u8; 4096];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    flush_server_tls(&mut socket, &mut conn).await;
                    if !read_server_tls_once(&mut socket, &mut conn).await {
                        break;
                    }
                    flush_server_tls(&mut socket, &mut conn).await;
                    loop {
                        match conn.reader().read(&mut plain) {
                            Ok(0) => break,
                            Ok(n) => req.extend_from_slice(&plain[..n]),
                            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                            Err(err) => panic!("server plaintext read failed: {err}"),
                        }
                    }
                }
                recorded
                    .lock()
                    .expect("recorded requests lock")
                    .push(String::from_utf8_lossy(&req).into_owned());
                for chunk in scripted.chunks {
                    conn.writer()
                        .write_all(&chunk)
                        .expect("server write response");
                    flush_server_tls(&mut socket, &mut conn).await;
                }
                if scripted.send_close_notify {
                    conn.send_close_notify();
                    flush_server_tls(&mut socket, &mut conn).await;
                }
                let std_tcp = socket.into_std().expect("server tcp into_std");
                let _ = std_tcp.shutdown(std::net::Shutdown::Write);
                held_sockets.push(std_tcp);
            }
            if !shutdown {
                let _ = time::timeout(Duration::from_secs(2), done_rx).await;
            }
            drop(held_sockets);
        });
        (addr, requests, done_tx, handle)
    }

    async fn spawn_tls_server(
        server_config: Arc<rustls::ServerConfig>,
        response_chunks: Vec<Vec<u8>>,
        send_close_notify: bool,
    ) -> (
        SocketAddr,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        let (addr, _requests, done_tx, handle) = spawn_tls_script_server(
            server_config,
            vec![ScriptedResponse {
                chunks: response_chunks,
                send_close_notify,
            }],
        )
        .await;
        (addr, done_tx, handle)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn download_apk_rejects_untrusted_initial_url_before_connecting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sys = system_with_dirs(Some(dir.path().to_path_buf()), None);
        for bad_url in [
            "https://5724979.xyz/avalonz/releases/android/0.2.59/Avalonz.apk",
            "https://objects.githubusercontent.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
            "https://github.com/other/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
            "https://github.com/Arturia552/avaloon/releases/download/windows-v0.2.59/Avalonz-setup.exe",
            "http://github.com/Arturia552/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk",
        ] {
            let err = download_apk_with(
                sys.clone(),
                bad_url.to_owned(),
                |_| {},
                false,
                None,
                HttpTestHooks::default(),
            )
            .await
            .expect_err("untrusted download URL must fail");
            assert_eq!(
                err.code(),
                Some("ERR_INVALID_ARGUMENT"),
                "unexpected error for {bad_url}: {err:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn check_apk_update_and_download_apk_follow_trusted_https_redirects() {
        let (server_cfg, client_cfg) = test_tls_configs();
        let sys = system_with_dirs(None, None);

        // Manifest fetch follows GitHub 302 to release-assets.githubusercontent.com.
        let body = valid_manifest_json();
        let manifest_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (addr, requests, done_tx, server_task) = spawn_tls_script_server(
            Arc::clone(&server_cfg),
            vec![
                ScriptedResponse::single(
                    "HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/github-production-release-asset/123/update.json?sp=r&sig=ok\r\nContent-Length: 0\r\n\r\n",
                    true,
                ),
                ScriptedResponse::single(manifest_resp, true),
            ],
        )
        .await;

        let release = check_apk_update_with(
            sys.clone(),
            None,
            HttpTestHooks {
                connect_addr: Some(addr),
                tls_config: Some(Arc::clone(&client_cfg)),
            },
        )
        .await
        .expect("redirected manifest check should succeed")
        .expect("manifest should produce release");
        assert_eq!(
            release,
            ApkRelease {
                version: "0.2.59".into(),
                url: VALID_APK_URL.into(),
                build: Some(61),
                notes: Some("修复已知问题，优化操作体验".into()),
            }
        );
        {
            let seen = requests.lock().expect("requests lock");
            assert_eq!(seen.len(), 2);
            assert!(seen[0].starts_with(
                "GET /Arturia552/avaloon/releases/download/android-latest/update.json HTTP/1.1\r\nHost: github.com\r\n"
            ));
            assert!(seen[1].starts_with(
                "GET /github-production-release-asset/123/update.json?sp=r&sig=ok HTTP/1.1\r\nHost: release-assets.githubusercontent.com\r\n"
            ));
        }
        let _ = done_tx.send(());
        let _ = server_task.await;

        // 404 on manifest returns Ok(None).
        let (addr, _requests, done_tx, server_task) = spawn_tls_script_server(
            Arc::clone(&server_cfg),
            vec![ScriptedResponse::single(
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
                true,
            )],
        )
        .await;
        assert_eq!(
            check_apk_update_with(
                sys,
                None,
                HttpTestHooks {
                    connect_addr: Some(addr),
                    tls_config: Some(Arc::clone(&client_cfg)),
                },
            )
            .await
            .expect("404 should return None"),
            None
        );
        let _ = done_tx.send(());
        let _ = server_task.await;

        // APK download follows 301/302/303/307/308 up to MAX_RELEASE_REDIRECTS (5 hops) and tracks progress.
        let dir = tempfile::tempdir().expect("tempdir");
        let download_sys = system_with_dirs(Some(dir.path().to_path_buf()), None);
        let target = path(&download_sys).expect("apk path");
        let payload = b"avalonz-signed-apk-payload";
        let final_resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        );
        let mut final_bytes = final_resp.into_bytes();
        final_bytes.extend_from_slice(payload);

        let (addr, requests, done_tx, server_task) = spawn_tls_script_server(
            server_cfg,
            vec![
                ScriptedResponse::single(
                    "HTTP/1.1 301 Moved Permanently\r\nLocation: https://objects.githubusercontent.com/hop/1?sig=1\r\n\r\n",
                    true,
                ),
                ScriptedResponse::single(
                    "HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/hop/2?sig=2\r\n\r\n",
                    true,
                ),
                ScriptedResponse::single(
                    "HTTP/1.1 303 See Other\r\nLocation: https://github-releases.githubusercontent.com/hop/3?sig=3\r\n\r\n",
                    true,
                ),
                ScriptedResponse::single(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://objects.githubusercontent.com/hop/4?sig=4\r\n\r\n",
                    true,
                ),
                ScriptedResponse::single(
                    "HTTP/1.1 308 Permanent Redirect\r\nLocation: https://release-assets.githubusercontent.com/hop/5?sig=5\r\n\r\n",
                    true,
                ),
                ScriptedResponse::single(final_bytes, true),
            ],
        )
        .await;

        let mut progress_events = Vec::new();
        download_apk_with(
            download_sys,
            VALID_APK_URL.to_owned(),
            |progress| progress_events.push(progress),
            true,
            None,
            HttpTestHooks {
                connect_addr: Some(addr),
                tls_config: Some(client_cfg),
            },
        )
        .await
        .expect("5-hop trusted redirect download should succeed");

        assert_eq!(fs::read(&target).expect("persisted apk"), payload);
        assert_eq!(
            progress_events.last().copied(),
            Some(ApkDownloadProgress {
                received: payload.len() as u32,
                total: Some(payload.len() as u32),
            })
        );
        assert_eq!(
            requests.lock().expect("requests lock").len(),
            MAX_RELEASE_REDIRECTS + 1
        );
        let _ = done_tx.send(());
        let _ = server_task.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn redirects_block_untrusted_host_port_http_downgrade_loop_limit_and_access_denial() {
        let (server_cfg, client_cfg) = test_tls_configs();
        let sys = system_with_dirs(None, None);

        // Untrusted host, non-default port, HTTP downgrade, disallowed github path, self-loop, missing/dup Location, unsupported 304.
        let single_hop_cases: &[(&str, &str)] = &[
            (
                "untrusted host",
                "HTTP/1.1 302 Found\r\nLocation: https://evil.example/Avalonz.apk\r\n\r\n",
            ),
            (
                "non-default port",
                "HTTP/1.1 302 Found\r\nLocation: https://objects.githubusercontent.com:8443/123/asset\r\n\r\n",
            ),
            (
                "http downgrade",
                "HTTP/1.1 302 Found\r\nLocation: http://objects.githubusercontent.com/123/asset\r\n\r\n",
            ),
            (
                "other github repo",
                "HTTP/1.1 302 Found\r\nLocation: https://github.com/other/avaloon/releases/download/android-v0.2.59%2B61/Avalonz.apk\r\n\r\n",
            ),
            (
                "self redirect loop",
                "HTTP/1.1 302 Found\r\nLocation: https://github.com/Arturia552/avaloon/releases/download/android-latest/update.json\r\n\r\n",
            ),
            (
                "missing location",
                "HTTP/1.1 302 Found\r\nContent-Length: 0\r\n\r\n",
            ),
            (
                "duplicate location",
                "HTTP/1.1 302 Found\r\nLocation: https://objects.githubusercontent.com/a\r\nLocation: https://objects.githubusercontent.com/b\r\n\r\n",
            ),
            (
                "unsupported 304",
                "HTTP/1.1 304 Not Modified\r\n\r\n",
            ),
        ];

        for (label, response) in single_hop_cases {
            let (addr, requests, done_tx, server_task) = spawn_tls_script_server(
                Arc::clone(&server_cfg),
                vec![
                    ScriptedResponse::single(*response, true),
                    ScriptedResponse::single("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", true),
                ],
            )
            .await;

            let err = match check_apk_update_with(
                sys.clone(),
                None,
                HttpTestHooks {
                    connect_addr: Some(addr),
                    tls_config: Some(Arc::clone(&client_cfg)),
                },
            )
            .await
            {
                Ok(value) => panic!("{label} must be blocked, got {value:?}"),
                Err(err) => err,
            };
            assert_eq!(
                err.code(),
                Some("ERR_REDIRECT_BLOCKED"),
                "case `{label}` returned unexpected error: {err:?}"
            );
            assert_eq!(
                requests.lock().expect("requests lock").len(),
                1,
                "case `{label}` must not dial blocked redirect target"
            );
            let _ = done_tx.send(());
            let _ = server_task.await;
        }

        // Multi-hop redirect loop (A -> B -> A) stops before dialing A a second time.
        let (addr, requests, done_tx, server_task) = spawn_tls_script_server(
            Arc::clone(&server_cfg),
            vec![
                ScriptedResponse::single(
                    "HTTP/1.1 302 Found\r\nLocation: https://objects.githubusercontent.com/loop/b\r\n\r\n",
                    true,
                ),
                ScriptedResponse::single(
                    "HTTP/1.1 302 Found\r\nLocation: https://github.com/Arturia552/avaloon/releases/download/android-latest/update.json\r\n\r\n",
                    true,
                ),
                ScriptedResponse::single("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", true),
            ],
        )
        .await;
        let err = check_apk_update_with(
            sys.clone(),
            None,
            HttpTestHooks {
                connect_addr: Some(addr),
                tls_config: Some(Arc::clone(&client_cfg)),
            },
        )
        .await
        .expect_err("multi-hop redirect loop must fail");
        assert_eq!(err.code(), Some("ERR_REDIRECT_BLOCKED"));
        assert!(err.message().contains("循环"), "unexpected error: {err:?}");
        assert_eq!(requests.lock().expect("requests lock").len(), 2);
        let _ = done_tx.send(());
        let _ = server_task.await;

        // Exceeding MAX_RELEASE_REDIRECTS is blocked without dialing hop 6.
        let mut too_many = Vec::new();
        for hop in 1..=(MAX_RELEASE_REDIRECTS + 1) {
            too_many.push(ScriptedResponse::single(
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: https://objects.githubusercontent.com/hop/{hop}\r\n\r\n"
                ),
                true,
            ));
        }
        too_many.push(ScriptedResponse::single(
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}",
            true,
        ));
        let (addr, requests, done_tx, server_task) =
            spawn_tls_script_server(Arc::clone(&server_cfg), too_many).await;
        let err = check_apk_update_with(
            sys,
            None,
            HttpTestHooks {
                connect_addr: Some(addr),
                tls_config: Some(Arc::clone(&client_cfg)),
            },
        )
        .await
        .expect_err("exceeding redirect limit must fail");
        assert_eq!(err.code(), Some("ERR_REDIRECT_BLOCKED"));
        assert!(err.message().contains("上限"), "unexpected error: {err:?}");
        assert_eq!(
            requests.lock().expect("requests lock").len(),
            MAX_RELEASE_REDIRECTS + 1
        );
        let _ = done_tx.send(());
        let _ = server_task.await;

        // Per-hop NSH Access check blocks redirect target host not granted in Access.
        let restricted_sys = system_with_hosts(None, None, &["github.com"]);
        let (addr, requests, done_tx, server_task) = spawn_tls_script_server(
            server_cfg,
            vec![
                ScriptedResponse::single(
                    "HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/123/update.json?sig=ok\r\n\r\n",
                    true,
                ),
                ScriptedResponse::single("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}", true),
            ],
        )
        .await;
        let err = check_apk_update_with(
            restricted_sys,
            None,
            HttpTestHooks {
                connect_addr: Some(addr),
                tls_config: Some(client_cfg),
            },
        )
        .await
        .expect_err("ungranted redirect host must fail with ERR_ACCESS_DENIED");
        assert_eq!(err.code(), Some("ERR_ACCESS_DENIED"));
        assert_eq!(requests.lock().expect("requests lock").len(), 1);
        let _ = done_tx.send(());
        let _ = server_task.await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn download_apk_close_delimited_tls_rejects_truncation_without_close_notify() {
        let (server_cfg, client_cfg) = test_tls_configs();
        let apk_url =
            "https://github.com/Arturia552/avaloon/releases/download/android-v9.2.0%2B92/Avalonz.apk";

        // Direct TlsStream read surfaces UnexpectedEof when TCP closes without TLS close_notify.
        let (addr, done_tx, server_task) = spawn_tls_server(
            Arc::clone(&server_cfg),
            vec![b"hello-".to_vec(), b"truncated".to_vec()],
            false,
        )
        .await;
        let tcp = TcpStream::connect(addr).await.expect("connect tls");
        let mut tls = TlsStream::connect(tcp, "github.com", Arc::clone(&client_cfg))
            .await
            .expect("tls handshake");
        tls.write_all(b"GET / HTTP/1.1\r\n\r\n")
            .await
            .expect("write request");
        let mut received = Vec::new();
        let mut buf = [0u8; 64];
        let eof_err = loop {
            match tls.read(&mut buf).await {
                Ok(0) => panic!("expected UnexpectedEof without close_notify"),
                Ok(n) => received.extend_from_slice(&buf[..n]),
                Err(err) => break err,
            }
        };
        assert_eq!(received, b"hello-truncated");
        assert_eq!(eof_err.kind(), io::ErrorKind::UnexpectedEof);
        let _ = done_tx.send(());
        let _ = server_task.await;

        // CloseDelimited HTTPS download truncated without close_notify must fail, clean temp files,
        // and preserve any previously persisted Avalonz.apk.
        let existing_dir = tempfile::tempdir().expect("tempdir");
        let existing_sys = system_with_dirs(Some(existing_dir.path().to_path_buf()), None);
        let existing_target = path(&existing_sys).expect("apk path");
        fs::create_dir_all(existing_target.parent().unwrap()).expect("create release dir");
        fs::write(&existing_target, b"stable-apk").expect("seed existing apk");

        let (addr, done_tx, server_task) = spawn_tls_server(
            Arc::clone(&server_cfg),
            vec![
                b"HTTP/1.1 200 OK\r\n\r\npartial-".to_vec(),
                b"apk-body".to_vec(),
            ],
            false,
        )
        .await;
        let err = download_apk_with(
            existing_sys.clone(),
            apk_url.to_owned(),
            |_| {},
            false,
            None,
            HttpTestHooks {
                connect_addr: Some(addr),
                tls_config: Some(Arc::clone(&client_cfg)),
            },
        )
        .await
        .expect_err("truncated close-delimited tls download must fail");
        assert!(
            err.message().contains("close_notify"),
            "unexpected truncation error: {}",
            err.message()
        );
        assert_eq!(
            fs::read(&existing_target).expect("existing apk preserved"),
            b"stable-apk"
        );
        assert_eq!(
            fs::read_dir(existing_target.parent().unwrap())
                .expect("read release dir")
                .count(),
            1,
            "temp file must be removed after tls truncation"
        );
        let _ = done_tx.send(());
        let _ = server_task.await;

        // Fresh directory without an existing Avalonz.apk must not persist the truncated payload,
        // including after following a trusted HTTPS redirect.
        let fresh_dir = tempfile::tempdir().expect("fresh tempdir");
        let fresh_sys = system_with_dirs(Some(fresh_dir.path().to_path_buf()), None);
        let fresh_target = path(&fresh_sys).expect("fresh apk path");
        let (addr, _requests, done_tx, server_task) = spawn_tls_script_server(
            Arc::clone(&server_cfg),
            vec![
                ScriptedResponse::single(
                    "HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/assets/92?sig=ok\r\n\r\n",
                    true,
                ),
                ScriptedResponse {
                    chunks: vec![
                        b"HTTP/1.1 200 OK\r\n\r\npartial-".to_vec(),
                        b"apk-body".to_vec(),
                    ],
                    send_close_notify: false,
                },
            ],
        )
        .await;
        let err = download_apk_with(
            fresh_sys.clone(),
            apk_url.to_owned(),
            |_| {},
            false,
            None,
            HttpTestHooks {
                connect_addr: Some(addr),
                tls_config: Some(Arc::clone(&client_cfg)),
            },
        )
        .await
        .expect_err("fresh truncated close-delimited tls download must fail");
        assert!(
            err.message().contains("close_notify"),
            "unexpected truncation error: {}",
            err.message()
        );
        assert!(
            !fresh_target.exists(),
            "truncated payload must never be persisted as Avalonz.apk"
        );
        assert_eq!(
            fs::read_dir(fresh_target.parent().unwrap())
                .expect("read fresh release dir")
                .count(),
            0,
            "temp file must be deleted on fresh tls truncation"
        );
        let _ = done_tx.send(());
        let _ = server_task.await;

        // Clean CloseDelimited HTTPS download terminated with TLS close_notify succeeds and persists.
        let (addr, done_tx, server_task) = spawn_tls_server(
            server_cfg,
            vec![
                b"HTTP/1.1 200 OK\r\n\r\ncomplete-".to_vec(),
                b"apk-body".to_vec(),
            ],
            true,
        )
        .await;
        download_apk_with(
            fresh_sys,
            apk_url.to_owned(),
            |_| {},
            false,
            None,
            HttpTestHooks {
                connect_addr: Some(addr),
                tls_config: Some(client_cfg),
            },
        )
        .await
        .expect("clean close-delimited tls download with close_notify should succeed");
        assert_eq!(
            fs::read(&fresh_target).expect("persisted apk"),
            b"complete-apk-body"
        );
        assert_eq!(
            fs::read_dir(fresh_target.parent().unwrap())
                .expect("read release dir")
                .count(),
            1,
            "only Avalonz.apk should remain after clean close_notify persist"
        );
        let _ = done_tx.send(());
        let _ = server_task.await;
    }
}
