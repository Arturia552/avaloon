//! Host cross-platform PTY engine and per-repository terminal session manager.

use crate::state::State;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

/// In-memory output ring buffer size per terminal session (512 KiB, never persisted to disk).
pub const RING_BUFFER_CAPACITY: usize = 512 * 1024;
/// Default terminal width when callers omit dimensions.
pub const DEFAULT_COLS: u16 = 80;
/// Default terminal height when callers omit dimensions.
pub const DEFAULT_ROWS: u16 = 24;

const MIN_COLS: u16 = 2;
const MAX_COLS: u16 = 500;
const MIN_ROWS: u16 = 1;
const MAX_ROWS: u16 = 200;

/// Micro-batching window for sustained PTY output.
const BATCH_WINDOW: Duration = Duration::from_millis(12);
const INTERACTIVE_OUTPUT_BYTES: usize = 1024;
const INPUT_WINDOW: u64 = 4;
const ORDERED_INPUT_BYTES: usize = 64 * 1024;
/// Upper byte threshold for flushing a micro-batch early during heavy bursts.
const BATCH_MAX_BYTES: usize = 32 * 1024;
/// Single read buffer size from the PTY output pipe/fd.
const READ_CHUNK_BYTES: usize = 8 * 1024;
/// Upper bound on a single `/terminal/input` payload (1 MiB).
const MAX_INPUT_BYTES: usize = 1024 * 1024;
/// Bounded queue depth between raw PTY reader and micro-batcher threads.
const READER_CHANNEL_CAPACITY: usize = 64;

#[cfg(windows)]
const CONPTY_REDRAW_PAUSE: Duration = Duration::from_millis(15);

/// Lifecycle status of a repository's terminal session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalStatus {
    #[default]
    Running,
    Exited,
}

/// Real-time terminal event broadcast on [`State::terminal_events`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TerminalEvent {
    #[serde(rename_all = "camelCase")]
    Output {
        root: String,
        generation: u64,
        start_offset: u64,
        cursor: u64,
        data: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    State {
        root: String,
        generation: u64,
        status: TerminalStatus,
        exit_code: Option<i32>,
        shell: String,
        cols: u16,
        rows: u16,
        active_client_id: Option<String>,
        #[serde(default)]
        interacted: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Closed {
        root: String,
        generation: u64,
        #[serde(skip)]
        attached_connections: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Resync {
        root: String,
        generation: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
}

impl TerminalEvent {
    /// Repository root path associated with this terminal event.
    pub fn root(&self) -> &str {
        match self {
            Self::Output { root, .. }
            | Self::State { root, .. }
            | Self::Closed { root, .. }
            | Self::Resync { root, .. } => root,
        }
    }

    /// Monotonic session generation number for this event.
    pub fn generation(&self) -> u64 {
        match self {
            Self::Output { generation, .. }
            | Self::State { generation, .. }
            | Self::Closed { generation, .. }
            | Self::Resync { generation, .. } => *generation,
        }
    }

    /// Optional originating peer identifier for cross-PC terminal streaming.
    pub fn peer_id(&self) -> Option<&str> {
        match self {
            Self::Output { peer_id, .. }
            | Self::State { peer_id, .. }
            | Self::Closed { peer_id, .. }
            | Self::Resync { peer_id, .. } => peer_id.as_deref(),
        }
    }

    /// Returns a copy of this event with `peer_id` populated or cleared.
    #[must_use]
    pub fn with_peer_id(mut self, target_peer_id: Option<String>) -> Self {
        match &mut self {
            Self::Output { peer_id, .. }
            | Self::State { peer_id, .. }
            | Self::Closed { peer_id, .. }
            | Self::Resync { peer_id, .. } => *peer_id = target_peer_id,
        }
        self
    }
}

/// Snapshot of a terminal session that currently has remote connections attached.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AttachedSessionSnapshot {
    pub root: String,
    pub generation: u64,
    pub connections: Vec<String>,
}

/// Request payload for `POST /terminal/attach`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AttachRequest {
    pub root: String,
    pub client_id: String,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub generation: Option<u64>,
    pub cursor: Option<u64>,
    pub focus: Option<bool>,
    pub force_fit: Option<bool>,
}

/// Response payload for `POST /terminal/attach` and `POST /terminal/restart`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AttachResponse {
    pub root: String,
    #[serde(default)]
    pub input_stream: String,
    pub generation: u64,
    pub status: TerminalStatus,
    pub exit_code: Option<i32>,
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    pub active_client_id: Option<String>,
    #[serde(default)]
    pub interacted: bool,
    pub reset: bool,
    pub start_offset: u64,
    pub cursor: u64,
    pub data: String,
}

/// Request payload for `POST /terminal/detach`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DetachRequest {
    pub root: String,
    pub client_id: String,
}

/// Response payload for `POST /terminal/detach`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DetachResponse {
    pub ok: bool,
}

/// Request payload for `POST /terminal/input`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct InputRequest {
    pub root: String,
    pub client_id: String,
    pub data: String,
}

/// Response payload for `POST /terminal/input`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct InputResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub buffered: bool,
}

#[derive(Deserialize)]
struct InputOrder {
    stream: String,
    seq: u64,
}

/// Request payload for `POST /terminal/resize`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ResizeRequest {
    pub root: String,
    pub client_id: String,
    pub cols: u16,
    pub rows: u16,
    pub focus: Option<bool>,
    pub force: Option<bool>,
}

/// Response payload for `POST /terminal/resize`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ResizeResponse {
    pub cols: u16,
    pub rows: u16,
    pub active_client_id: Option<String>,
}

/// Request payload for `POST /terminal/restart`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RestartRequest {
    pub root: String,
    pub client_id: String,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

/// Request payload for `POST /terminal/close`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CloseRequest {
    pub root: String,
}

/// Response payload for `POST /terminal/close`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CloseResponse {
    pub closed: bool,
}

/// Resolved shell program and arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShellSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// Detects the interactive shell for the current host, honoring `WORKBENCH_SHELL`.
pub fn detect_shell() -> ShellSpec {
    let override_val = std::env::var("WORKBENCH_SHELL").ok();
    #[cfg(windows)]
    {
        let comspec = std::env::var("COMSPEC").ok();
        let system_root = std::env::var("SystemRoot").ok();
        detect_windows_shell_with(
            override_val.as_deref(),
            comspec.as_deref(),
            system_root.as_deref(),
            find_windows_executable_in_path,
            |p| p.is_file(),
        )
    }
    #[cfg(not(windows))]
    {
        let env_shell = std::env::var("SHELL").ok();
        detect_unix_shell_with(
            override_val.as_deref(),
            env_shell.as_deref(),
            find_unix_executable_in_path,
            is_unix_executable,
        )
    }
}

fn split_shell_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if q == '"' && ch == '\\' && chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(ch),
            },
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn parse_shell_override(raw: &str, is_file: impl Fn(&Path) -> bool) -> Option<ShellSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_file(Path::new(trimmed)) {
        return Some(ShellSpec {
            program: trimmed.to_owned(),
            args: Vec::new(),
        });
    }
    let mut tokens = split_shell_tokens(trimmed).into_iter();
    let program = tokens.next()?;
    Some(ShellSpec {
        program,
        args: tokens.collect(),
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn detect_windows_shell_with(
    workbench_shell: Option<&str>,
    comspec: Option<&str>,
    system_root: Option<&str>,
    lookup_path: impl Fn(&str) -> Option<PathBuf>,
    is_file: impl Fn(&Path) -> bool,
) -> ShellSpec {
    if let Some(spec) = workbench_shell.and_then(|s| parse_shell_override(s, &is_file)) {
        return spec;
    }
    if let Some(pwsh) = lookup_path("pwsh") {
        return ShellSpec {
            program: pwsh.to_string_lossy().into_owned(),
            args: Vec::new(),
        };
    }
    if let Some(powershell) = lookup_path("powershell") {
        return ShellSpec {
            program: powershell.to_string_lossy().into_owned(),
            args: Vec::new(),
        };
    }
    if let Some(root) = system_root.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = Path::new(root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        if is_file(&candidate) {
            return ShellSpec {
                program: candidate.to_string_lossy().into_owned(),
                args: Vec::new(),
            };
        }
    }
    if let Some(cmd) = comspec.map(str::trim).filter(|s| !s.is_empty())
        && is_file(Path::new(cmd))
    {
        return ShellSpec {
            program: cmd.to_owned(),
            args: Vec::new(),
        };
    }
    if let Some(cmd) = lookup_path("cmd") {
        return ShellSpec {
            program: cmd.to_string_lossy().into_owned(),
            args: Vec::new(),
        };
    }
    if let Some(root) = system_root.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = Path::new(root).join("System32").join("cmd.exe");
        if is_file(&candidate) {
            return ShellSpec {
                program: candidate.to_string_lossy().into_owned(),
                args: Vec::new(),
            };
        }
    }
    ShellSpec {
        program: "cmd.exe".to_owned(),
        args: Vec::new(),
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn detect_unix_shell_with(
    workbench_shell: Option<&str>,
    env_shell: Option<&str>,
    lookup_path: impl Fn(&str) -> Option<PathBuf>,
    is_exec: impl Fn(&Path) -> bool,
) -> ShellSpec {
    if let Some(spec) = workbench_shell.and_then(|s| parse_shell_override(s, &is_exec)) {
        return spec;
    }
    if let Some(raw) = env_shell.map(str::trim).filter(|s| !s.is_empty()) {
        let path = Path::new(raw);
        if path.is_absolute() && is_exec(path) {
            return ShellSpec {
                program: raw.to_owned(),
                args: vec!["-l".to_owned()],
            };
        }
        if !raw.contains('/')
            && let Some(found) = lookup_path(raw)
        {
            return ShellSpec {
                program: found.to_string_lossy().into_owned(),
                args: vec!["-l".to_owned()],
            };
        }
    }
    for (name, login) in [("zsh", true), ("bash", true), ("sh", false)] {
        let resolved = lookup_path(name).or_else(|| {
            ["/bin", "/usr/bin", "/usr/local/bin"]
                .into_iter()
                .map(|dir| Path::new(dir).join(name))
                .find(|candidate| is_exec(candidate))
        });
        if let Some(path) = resolved {
            return ShellSpec {
                program: path.to_string_lossy().into_owned(),
                args: if login {
                    vec!["-l".to_owned()]
                } else {
                    Vec::new()
                },
            };
        }
    }
    ShellSpec {
        program: "/bin/sh".to_owned(),
        args: Vec::new(),
    }
}

#[cfg(windows)]
fn find_windows_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let has_exe = name.to_ascii_lowercase().ends_with(".exe");
    for dir in std::env::split_paths(&path_var) {
        let candidate = if has_exe {
            dir.join(name)
        } else {
            dir.join(format!("{name}.exe"))
        };
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(not(windows))]
fn is_unix_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn find_unix_executable_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_unix_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Incremental UTF-8 decoder that buffers incomplete trailing multi-byte sequences across reads.
#[derive(Default, Debug)]
struct Utf8StreamDecoder {
    pending: Vec<u8>,
}

impl Utf8StreamDecoder {
    fn push(&mut self, bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return String::new();
        }
        let owned;
        let mut slice: &[u8] = if self.pending.is_empty() {
            bytes
        } else {
            let mut combined = std::mem::take(&mut self.pending);
            combined.extend_from_slice(bytes);
            owned = combined;
            &owned
        };

        let mut out = String::with_capacity(slice.len());
        while !slice.is_empty() {
            match std::str::from_utf8(slice) {
                Ok(valid) => {
                    out.push_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        // SAFETY: std::str::from_utf8 guarantees `..valid_up_to` is valid UTF-8.
                        let prefix = std::str::from_utf8(&slice[..valid_up_to])
                            .expect("valid_up_to prefix is valid utf-8");
                        out.push_str(prefix);
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            out.push('\u{FFFD}');
                            slice = &slice[valid_up_to + invalid_len..];
                        }
                        None => {
                            self.pending.extend_from_slice(&slice[valid_up_to..]);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let leftover = std::mem::take(&mut self.pending);
        String::from_utf8_lossy(&leftover).into_owned()
    }
}

/// Replay result computed from [`OutputRingBuffer`].
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplaySlice {
    reset: bool,
    start_offset: u64,
    cursor: u64,
    data: String,
}

/// Fixed-capacity in-memory UTF-8 byte ring buffer with monotonic byte offsets.
#[derive(Debug)]
struct OutputRingBuffer {
    buf: VecDeque<u8>,
    capacity: usize,
    end_offset: u64,
    truncated_mid_line: bool,
}

impl OutputRingBuffer {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(capacity.min(64 * 1024)),
            capacity: capacity.max(1),
            end_offset: 0,
            truncated_mid_line: false,
        }
    }

    fn start_offset(&self) -> u64 {
        self.end_offset - self.buf.len() as u64
    }

    fn push_str(&mut self, text: &str) -> (u64, u64) {
        let bytes = text.as_bytes();
        let chunk_start = self.end_offset;
        self.end_offset = self.end_offset.saturating_add(bytes.len() as u64);
        if bytes.is_empty() {
            return (chunk_start, self.end_offset);
        }

        if bytes.len() >= self.capacity {
            let keep_from = bytes.len() - self.capacity;
            let evicted_last = if keep_from > 0 {
                bytes[keep_from - 1]
            } else {
                self.buf.back().copied().unwrap_or(b'\n')
            };
            let had_eviction = keep_from > 0 || !self.buf.is_empty();
            self.buf.clear();
            self.buf.extend(&bytes[keep_from..]);
            if had_eviction {
                self.truncated_mid_line = evicted_last != b'\n';
                self.trim_leading_utf8_continuations();
            }
        } else {
            self.buf.extend(bytes);
            if self.buf.len() > self.capacity {
                let excess = self.buf.len() - self.capacity;
                let mut evicted_last = 0u8;
                for byte in self.buf.drain(..excess) {
                    evicted_last = byte;
                }
                self.truncated_mid_line = evicted_last != b'\n';
                self.trim_leading_utf8_continuations();
            }
        }

        (chunk_start, self.end_offset)
    }

    fn trim_leading_utf8_continuations(&mut self) {
        while let Some(&byte) = self.buf.front() {
            if (byte & 0b1100_0000) == 0b1000_0000 {
                self.buf.pop_front();
                self.truncated_mid_line = true;
            } else {
                break;
            }
        }
    }

    fn snapshot_for_attach(
        &self,
        generation_matches: bool,
        requested_cursor: Option<u64>,
    ) -> ReplaySlice {
        let mut retained = Vec::with_capacity(self.buf.len());
        let (first, second) = self.buf.as_slices();
        retained.extend_from_slice(first);
        retained.extend_from_slice(second);
        let text = String::from_utf8(retained).expect("ring buffer stores valid utf-8");

        let buf_start = self.start_offset();
        let cursor = self.end_offset;

        if generation_matches
            && let Some(req_cursor) = requested_cursor
            && req_cursor >= buf_start
            && req_cursor <= cursor
        {
            let rel = (req_cursor - buf_start) as usize;
            if text.is_char_boundary(rel) {
                return ReplaySlice {
                    reset: false,
                    start_offset: req_cursor,
                    cursor,
                    data: text[rel..].to_owned(),
                };
            }
        }

        let skip = if buf_start == 0 || !self.truncated_mid_line {
            0
        } else if let Some(nl) = text.find('\n') {
            if nl + 1 < text.len() || text.contains('\x1b') {
                nl + 1
            } else {
                0
            }
        } else if let Some(esc) = text.find('\x1b')
            && esc > 0
        {
            esc
        } else {
            0
        };

        ReplaySlice {
            reset: true,
            start_offset: buf_start + skip as u64,
            cursor,
            data: text[skip..].to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeMode {
    Normal,
    ForceRedraw,
}

trait PtyHandle: Send + Sync {
    fn write(&self, data: &[u8]) -> Result<()>;
    fn resize(&self, cols: u16, rows: u16, mode: ResizeMode) -> Result<()>;
    fn kill(&self);
}

struct SpawnedPty {
    handle: Arc<dyn PtyHandle>,
    shell_display: String,
    output_rx: mpsc::Receiver<Vec<u8>>,
    exit_rx: mpsc::Receiver<Option<i32>>,
}

trait PtySpawner: Send + Sync {
    fn spawn(&self, cwd: &Path, cols: u16, rows: u16) -> Result<SpawnedPty>;
}

struct RealPtySpawner;

impl RealPtySpawner {
    fn new() -> Self {
        Self
    }
}

impl PtySpawner for RealPtySpawner {
    fn spawn(&self, cwd: &Path, cols: u16, rows: u16) -> Result<SpawnedPty> {
        let spec = detect_shell();
        platform::spawn_pty(&spec, cwd, cols, rows)
    }
}

#[cfg(windows)]
#[path = "terminal/platform_windows.rs"]
mod platform;

#[cfg(unix)]
#[path = "terminal/platform_unix.rs"]
mod platform;

#[derive(Clone, Debug)]
struct InputStream {
    id: String,
    next: u64,
    pending: HashMap<u64, String>,
}

impl InputStream {
    fn new() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            next: 0,
            pending: HashMap::new(),
        }
    }

    fn accept(&mut self, order: &InputOrder, data: &mut String) -> Result<bool> {
        ensure!(order.stream == self.id, "终端输入已过期");
        ensure!(data.len() <= ORDERED_INPUT_BYTES, "单次终端输入过大");
        ensure!(
            (self.next..self.next + INPUT_WINDOW).contains(&order.seq)
                && !self.pending.contains_key(&order.seq),
            "终端输入序号无效"
        );
        if order.seq != self.next {
            self.pending.insert(order.seq, std::mem::take(data));
            return Ok(false);
        }
        self.next += 1;
        while let Some(more) = self.pending.remove(&self.next) {
            data.push_str(&more);
            self.next += 1;
        }
        Ok(true)
    }
}

#[derive(Clone, Debug)]
struct AttachedClient {
    client_id: String,
    conn_id: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
    last_active_seq: u64,
    input: InputStream,
}

struct SessionInner {
    status: TerminalStatus,
    exit_code: Option<i32>,
    cols: u16,
    rows: u16,
    active_client_id: Option<String>,
    interacted: bool,
    activity_seq: u64,
    clients: HashMap<String, AttachedClient>,
    ring: OutputRingBuffer,
}

impl SessionInner {
    fn check_client_connection(&self, client_id: &str, conn_id: Option<&str>) -> Result<()> {
        if let Some(conn) = conn_id {
            ensure!(
                self.clients
                    .get(client_id)
                    .and_then(|c| c.conn_id.as_deref())
                    == Some(conn),
                "当前连接未附着此终端客户端"
            );
        }
        Ok(())
    }
}

struct TerminalSession {
    root: String,
    generation: u64,
    shell: String,
    pty: Arc<dyn PtyHandle>,
    closing: Arc<AtomicBool>,
    input_write: Mutex<()>,
    inner: Mutex<SessionInner>,
}

impl TerminalSession {
    fn attached_connections(&self) -> Vec<String> {
        let inner = self.inner.lock().expect("terminal session lock poisoned");
        let mut conns: Vec<_> = inner
            .clients
            .values()
            .filter_map(|client| client.conn_id.clone())
            .collect();
        conns.sort_unstable();
        conns.dedup();
        conns
    }

    fn snapshot_state_event(&self, inner: &SessionInner) -> TerminalEvent {
        TerminalEvent::State {
            root: self.root.clone(),
            generation: self.generation,
            status: inner.status,
            exit_code: inner.exit_code,
            shell: self.shell.clone(),
            cols: inner.cols,
            rows: inner.rows,
            active_client_id: inner.active_client_id.clone(),
            interacted: inner.interacted,
            peer_id: None,
        }
    }

    fn terminate(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.pty.kill();
    }
}

fn clamp_dims(cols: Option<u16>, rows: Option<u16>) -> Option<(u16, u16)> {
    let c = cols.filter(|&v| v > 0)?;
    let r = rows.filter(|&v| v > 0)?;
    Some((c.clamp(MIN_COLS, MAX_COLS), r.clamp(MIN_ROWS, MAX_ROWS)))
}

fn pick_most_recent_client(clients: &HashMap<String, AttachedClient>) -> Option<&AttachedClient> {
    clients.values().max_by(|a, b| {
        a.last_active_seq
            .cmp(&b.last_active_seq)
            .then_with(|| a.client_id.cmp(&b.client_id))
    })
}

#[derive(Default)]
struct SessionsState {
    map: HashMap<String, Arc<TerminalSession>>,
    close_epoch: u64,
    root_close_epochs: HashMap<String, u64>,
}

struct TerminalManagerInner {
    events: broadcast::Sender<TerminalEvent>,
    spawner: Arc<dyn PtySpawner>,
    ring_capacity: usize,
    batch_window: Duration,
    sessions: Mutex<SessionsState>,
    generations: Mutex<HashMap<String, u64>>,
    root_gates: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    dropped: AtomicBool,
}

impl TerminalManagerInner {
    fn root_gate(&self, root: &str) -> Arc<Mutex<()>> {
        let mut gates = self.root_gates.lock().expect("terminal gate lock poisoned");
        if let Some(gate) = gates.get(root).and_then(Weak::upgrade) {
            return gate;
        }
        gates.retain(|_, weak| weak.strong_count() > 0);
        let gate = Arc::new(Mutex::new(()));
        gates.insert(root.to_owned(), Arc::downgrade(&gate));
        gate
    }

    fn next_generation(&self, root: &str) -> u64 {
        let mut gens = self
            .generations
            .lock()
            .expect("terminal generation lock poisoned");
        let entry = gens.entry(root.to_owned()).or_insert(0);
        *entry += 1;
        *entry
    }

    fn get_session(&self, root: &str) -> Option<Arc<TerminalSession>> {
        self.sessions
            .lock()
            .expect("terminal sessions lock poisoned")
            .map
            .get(root)
            .cloned()
    }

    fn spawn_session(
        &self,
        root: &str,
        cols: u16,
        rows: u16,
        initial_clients: HashMap<String, AttachedClient>,
        active_client_id: Option<String>,
        activity_seq: u64,
    ) -> Result<Arc<TerminalSession>> {
        let cwd = Path::new(root);
        ensure!(cwd.is_dir(), "仓库目录不存在: {root}");

        let generation = self.next_generation(root);
        let spawned = self.spawner.spawn(cwd, cols, rows)?;
        let closing = Arc::new(AtomicBool::new(false));

        let session = Arc::new(TerminalSession {
            root: root.to_owned(),
            generation,
            shell: spawned.shell_display,
            pty: spawned.handle,
            closing: closing.clone(),
            input_write: Mutex::new(()),
            inner: Mutex::new(SessionInner {
                status: TerminalStatus::Running,
                exit_code: None,
                cols,
                rows,
                active_client_id,
                interacted: false,
                activity_seq,
                clients: initial_clients,
                ring: OutputRingBuffer::with_capacity(self.ring_capacity),
            }),
        });

        let pump_session = session.clone();
        let pump_events = self.events.clone();
        let batch_window = self.batch_window;
        let output_rx = spawned.output_rx;
        let exit_rx = spawned.exit_rx;

        thread::Builder::new()
            .name("pty-batcher".into())
            .spawn(move || {
                run_output_pump(pump_session, pump_events, output_rx, exit_rx, batch_window);
            })
            .context("启动终端输出推送线程失败")?;

        Ok(session)
    }

    fn prewarm_one(&self, root: &str, scheduled_global: u64, scheduled_root: u64) {
        if self.dropped.load(Ordering::SeqCst) || !Path::new(root).is_dir() {
            return;
        }
        let is_stale_or_present = || {
            let state = self
                .sessions
                .lock()
                .expect("terminal sessions lock poisoned");
            self.dropped.load(Ordering::SeqCst)
                || state.close_epoch != scheduled_global
                || state.root_close_epochs.get(root).copied().unwrap_or(0) != scheduled_root
                || state.map.contains_key(root)
        };
        if is_stale_or_present() {
            return;
        }

        let gate = self.root_gate(root);
        let _guard = gate.lock().expect("terminal root gate poisoned");
        if is_stale_or_present() {
            return;
        }

        let Ok(session) =
            self.spawn_session(root, DEFAULT_COLS, DEFAULT_ROWS, HashMap::new(), None, 0)
        else {
            return;
        };

        let inserted = {
            let mut state = self
                .sessions
                .lock()
                .expect("terminal sessions lock poisoned");
            if self.dropped.load(Ordering::SeqCst)
                || state.close_epoch != scheduled_global
                || state.root_close_epochs.get(root).copied().unwrap_or(0) != scheduled_root
                || state.map.contains_key(root)
            {
                false
            } else {
                state.map.insert(root.to_owned(), session.clone());
                true
            }
        };
        if !inserted {
            session.terminate();
            return;
        }

        let state_event = {
            let inner = session
                .inner
                .lock()
                .expect("terminal session lock poisoned");
            session.snapshot_state_event(&inner)
        };
        let _ = self.events.send(state_event);
    }
}

/// Manages at most one persistent background PTY session per repository root.
pub struct TerminalManager {
    inner: Arc<TerminalManagerInner>,
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.inner.dropped.store(true, Ordering::SeqCst);
        self.close_all();
    }
}

impl TerminalManager {
    /// Creates a new manager broadcasting terminal events on `events`.
    pub fn new(events: broadcast::Sender<TerminalEvent>) -> Self {
        Self {
            inner: Arc::new(TerminalManagerInner {
                events,
                spawner: Arc::new(RealPtySpawner::new()),
                ring_capacity: RING_BUFFER_CAPACITY,
                batch_window: BATCH_WINDOW,
                sessions: Mutex::default(),
                generations: Mutex::default(),
                root_gates: Mutex::default(),
                dropped: AtomicBool::new(false),
            }),
        }
    }

    fn get_session(&self, root: &str) -> Option<Arc<TerminalSession>> {
        self.inner.get_session(root)
    }

    /// Asynchronously prewarms a resident background PTY for `root` without blocking the caller.
    pub fn prewarm_root(&self, root: &str) {
        self.prewarm_roots([root]);
    }

    /// Asynchronously prewarms resident background PTYs for valid directories in `roots` without blocking.
    pub fn prewarm_roots<I, S>(&self, roots: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        if self.inner.dropped.load(Ordering::SeqCst) {
            return;
        }
        let mut seen = HashSet::new();
        let mut unique = Vec::new();
        for root in roots {
            let s = root.as_ref();
            if s.trim().is_empty() {
                continue;
            }
            if seen.insert(s.to_owned()) {
                unique.push(s.to_owned());
            }
        }
        if unique.is_empty() {
            return;
        }

        let (scheduled_global, targets): (u64, Vec<(String, u64)>) = {
            let state = self
                .inner
                .sessions
                .lock()
                .expect("terminal sessions lock poisoned");
            let targets = unique
                .into_iter()
                .filter(|root| !state.map.contains_key(root))
                .map(|root| {
                    let root_epoch = state.root_close_epochs.get(&root).copied().unwrap_or(0);
                    (root, root_epoch)
                })
                .collect();
            (state.close_epoch, targets)
        };
        if targets.is_empty() {
            return;
        }

        let weak = Arc::downgrade(&self.inner);
        let _ = thread::Builder::new()
            .name("pty-prewarm".into())
            .spawn(move || {
                for (root, scheduled_root) in targets {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    if inner.dropped.load(Ordering::SeqCst) {
                        return;
                    }
                    inner.prewarm_one(&root, scheduled_global, scheduled_root);
                }
            });
    }

    /// Attaches a client to a repository's terminal, spawning it on demand if absent.
    ///
    /// # Errors
    /// Returns an error if `root`/`client_id` are empty or spawning the PTY fails.
    pub fn attach(&self, req: AttachRequest, conn_id: Option<&str>) -> Result<AttachResponse> {
        self.attach_or_resume(req, conn_id, true, None)?
            .context("创建终端会话失败")
    }

    fn attach_or_resume(
        &self,
        req: AttachRequest,
        conn_id: Option<&str>,
        create_if_missing: bool,
        input_stream: Option<&str>,
    ) -> Result<Option<AttachResponse>> {
        ensure!(!req.root.trim().is_empty(), "缺少仓库路径");
        ensure!(!req.client_id.trim().is_empty(), "缺少终端客户端标识");

        let gate = self.inner.root_gate(&req.root);
        let _guard = gate.lock().expect("terminal root gate poisoned");

        let requested_dims = clamp_dims(req.cols, req.rows);
        let force_fit = req.force_fit.unwrap_or(false);
        let conn_owned = conn_id.filter(|s| !s.is_empty()).map(str::to_owned);

        if let Some(session) = self.get_session(&req.root) {
            let (response, state_event, resize_action) = {
                let mut inner = session
                    .inner
                    .lock()
                    .expect("terminal session lock poisoned");
                let prev_active = inner.active_client_id.clone();
                let prev_dims = (inner.cols, inner.rows);

                let promote = force_fit
                    || req.focus.unwrap_or(true)
                    || inner.active_client_id.is_none()
                    || inner.active_client_id.as_deref() == Some(req.client_id.as_str());

                let next_seq = if promote {
                    inner.activity_seq += 1;
                    inner.activity_seq
                } else {
                    inner
                        .clients
                        .get(&req.client_id)
                        .map_or(0, |c| c.last_active_seq)
                };

                let entry = inner
                    .clients
                    .entry(req.client_id.clone())
                    .and_modify(|client| {
                        if client.conn_id != conn_owned
                            || input_stream != Some(client.input.id.as_str())
                        {
                            client.input = InputStream::new();
                        }
                    })
                    .or_insert_with(|| AttachedClient {
                        client_id: req.client_id.clone(),
                        conn_id: conn_owned.clone(),
                        cols: None,
                        rows: None,
                        last_active_seq: next_seq,
                        input: InputStream::new(),
                    });
                entry.conn_id = conn_owned;
                if let Some((c, r)) = requested_dims {
                    entry.cols = Some(c);
                    entry.rows = Some(r);
                }
                if promote {
                    entry.last_active_seq = next_seq;
                }
                let client_dims = entry.cols.zip(entry.rows);
                let input_stream = entry.input.id.clone();

                if promote {
                    inner.active_client_id = Some(req.client_id.clone());
                }

                let is_active = inner.active_client_id.as_deref() == Some(req.client_id.as_str());
                let generation_matches = req.generation == Some(session.generation);
                let replay = inner
                    .ring
                    .snapshot_for_attach(generation_matches, req.cursor);

                let mut resize_action: Option<(u16, u16, ResizeMode)> = None;
                if is_active {
                    let target_dims = client_dims.unwrap_or((inner.cols, inner.rows));
                    let dims_changed = target_dims != (inner.cols, inner.rows);
                    if dims_changed {
                        inner.cols = target_dims.0;
                        inner.rows = target_dims.1;
                    }
                    if inner.status == TerminalStatus::Running {
                        if force_fit || replay.reset {
                            resize_action = Some((inner.cols, inner.rows, ResizeMode::ForceRedraw));
                        } else if dims_changed {
                            resize_action = Some((inner.cols, inner.rows, ResizeMode::Normal));
                        }
                    }
                }

                let state_changed =
                    inner.active_client_id != prev_active || (inner.cols, inner.rows) != prev_dims;
                let state_event = state_changed.then(|| session.snapshot_state_event(&inner));

                let response = AttachResponse {
                    root: session.root.clone(),
                    input_stream,
                    generation: session.generation,
                    status: inner.status,
                    exit_code: inner.exit_code,
                    shell: session.shell.clone(),
                    cols: inner.cols,
                    rows: inner.rows,
                    active_client_id: inner.active_client_id.clone(),
                    interacted: inner.interacted,
                    reset: replay.reset,
                    start_offset: replay.start_offset,
                    cursor: replay.cursor,
                    data: replay.data,
                };
                (response, state_event, resize_action)
            };

            if let Some((cols, rows, mode)) = resize_action {
                let _ = session.pty.resize(cols, rows, mode);
            }
            if let Some(event) = state_event {
                let _ = self.inner.events.send(event);
            }
            return Ok(Some(response));
        }

        if !create_if_missing {
            return Ok(None);
        }
        let (cols, rows) = requested_dims.unwrap_or((DEFAULT_COLS, DEFAULT_ROWS));
        let mut clients = HashMap::new();
        clients.insert(
            req.client_id.clone(),
            AttachedClient {
                client_id: req.client_id.clone(),
                conn_id: conn_owned,
                cols: Some(cols),
                rows: Some(rows),
                last_active_seq: 1,
                input: InputStream::new(),
            },
        );
        let input_stream = clients[&req.client_id].input.id.clone();
        let session = self.inner.spawn_session(
            &req.root,
            cols,
            rows,
            clients,
            Some(req.client_id.clone()),
            1,
        )?;
        self.inner
            .sessions
            .lock()
            .expect("terminal sessions lock poisoned")
            .map
            .insert(req.root.clone(), session.clone());

        let (response, state_event) = {
            let inner = session
                .inner
                .lock()
                .expect("terminal session lock poisoned");
            let replay = inner.ring.snapshot_for_attach(false, None);
            let state_event = session.snapshot_state_event(&inner);
            let response = AttachResponse {
                root: session.root.clone(),
                input_stream,
                generation: session.generation,
                status: inner.status,
                exit_code: inner.exit_code,
                shell: session.shell.clone(),
                cols: inner.cols,
                rows: inner.rows,
                active_client_id: inner.active_client_id.clone(),
                interacted: inner.interacted,
                reset: true,
                start_offset: replay.start_offset,
                cursor: replay.cursor,
                data: replay.data,
            };
            (response, state_event)
        };

        let _ = self.inner.events.send(state_event);
        Ok(Some(response))
    }

    /// Detaches one client from a repository terminal and hands size ownership to the next recent client.
    ///
    /// # Errors
    /// Returns an error if `root` or `client_id` are empty.
    pub fn detach(&self, req: DetachRequest, conn_id: Option<&str>) -> Result<DetachResponse> {
        ensure!(!req.root.trim().is_empty(), "缺少仓库路径");
        ensure!(!req.client_id.trim().is_empty(), "缺少终端客户端标识");

        let Some(session) = self.get_session(&req.root) else {
            return Ok(DetachResponse { ok: true });
        };

        let (state_event, resize_action) = {
            let mut inner = session
                .inner
                .lock()
                .expect("terminal session lock poisoned");
            if let Some(conn) = conn_id.filter(|s| !s.is_empty())
                && let Some(existing) = inner.clients.get(&req.client_id)
                && existing.conn_id.as_deref().is_some_and(|c| c != conn)
            {
                return Ok(DetachResponse { ok: true });
            }
            inner.clients.remove(&req.client_id);
            reconcile_active_after_leave(&session, &mut inner)
        };

        if let Some((cols, rows)) = resize_action {
            let _ = session.pty.resize(cols, rows, ResizeMode::Normal);
        }
        if let Some(event) = state_event {
            let _ = self.inner.events.send(event);
        }
        Ok(DetachResponse { ok: true })
    }

    /// Writes terminal input bytes and promotes the sender to active size owner.
    ///
    /// # Errors
    /// Returns an error for a missing or exited session, oversized input, or an unattached remote client.
    pub fn input(&self, req: InputRequest, conn_id: Option<&str>) -> Result<InputResponse> {
        self.input_with_order(req, conn_id, None)
    }

    fn input_with_order(
        &self,
        mut req: InputRequest,
        conn_id: Option<&str>,
        order: Option<InputOrder>,
    ) -> Result<InputResponse> {
        ensure!(!req.root.trim().is_empty(), "缺少仓库路径");
        ensure!(!req.client_id.trim().is_empty(), "缺少终端客户端标识");
        ensure!(req.data.len() <= MAX_INPUT_BYTES, "单次终端输入过大");

        let session = self.get_session(&req.root).context("终端会话尚未启动")?;

        // Gateway workers can arrive out of order. Serialize through the PTY write
        // without holding the session state lock while the pipe is blocked.
        let _write = session
            .input_write
            .lock()
            .expect("terminal input lock poisoned");
        let non_empty = !req.data.is_empty();
        let (layout_changed, was_interacted, mut state_event, resize_action) = {
            let mut inner = session
                .inner
                .lock()
                .expect("terminal session lock poisoned");
            ensure!(
                inner.status == TerminalStatus::Running && !session.closing.load(Ordering::SeqCst),
                "终端会话已退出"
            );
            inner.check_client_connection(&req.client_id, conn_id)?;
            if let Some(order) = &order {
                ensure!(non_empty, "终端输入为空");
                let client = inner
                    .clients
                    .get_mut(&req.client_id)
                    .context("终端输入已过期")?;
                if !client.input.accept(order, &mut req.data)? {
                    return Ok(InputResponse {
                        ok: true,
                        buffered: true,
                    });
                }
            }

            let prev_active = inner.active_client_id.clone();
            let prev_dims = (inner.cols, inner.rows);
            let was_interacted = inner.interacted;
            inner.activity_seq += 1;
            let seq = inner.activity_seq;

            let client_dims = if let Some(client) = inner.clients.get_mut(&req.client_id) {
                client.last_active_seq = seq;
                client.cols.zip(client.rows)
            } else {
                inner.clients.insert(
                    req.client_id.clone(),
                    AttachedClient {
                        client_id: req.client_id.clone(),
                        conn_id: None,
                        cols: None,
                        rows: None,
                        last_active_seq: seq,
                        input: InputStream::new(),
                    },
                );
                None
            };

            inner.active_client_id = Some(req.client_id.clone());
            let mut resize_action = None;
            if let Some((c, r)) = client_dims
                && (c, r) != (inner.cols, inner.rows)
            {
                inner.cols = c;
                inner.rows = r;
                resize_action = Some((c, r));
            }
            let layout_changed =
                inner.active_client_id != prev_active || (inner.cols, inner.rows) != prev_dims;
            let state_event = (layout_changed && (!non_empty || was_interacted))
                .then(|| session.snapshot_state_event(&inner));
            (layout_changed, was_interacted, state_event, resize_action)
        };

        if non_empty {
            if let Err(error) = session.pty.write(req.data.as_bytes()) {
                let mut inner = session
                    .inner
                    .lock()
                    .expect("terminal session lock poisoned");
                if let Some(order) = order
                    && let Some(client) = inner.clients.get_mut(&req.client_id)
                    && client.input.id == order.stream
                {
                    client.input = InputStream::new();
                }
                return Err(error);
            }
            if !was_interacted {
                let mut inner = session
                    .inner
                    .lock()
                    .expect("terminal session lock poisoned");
                let newly_interacted = !std::mem::replace(&mut inner.interacted, true);
                if layout_changed || newly_interacted {
                    state_event = Some(session.snapshot_state_event(&inner));
                }
            }
        }
        if let Some((cols, rows)) = resize_action {
            let _ = session.pty.resize(cols, rows, ResizeMode::Normal);
        }
        if let Some(event) = state_event {
            let _ = self.inner.events.send(event);
        }
        Ok(InputResponse {
            ok: true,
            buffered: false,
        })
    }

    /// Updates a client's reported dimensions and resizes the PTY if that client owns or takes focus.
    ///
    /// # Errors
    /// Returns an error for a missing session, zero dimensions, or an unattached remote client.
    pub fn resize(&self, req: ResizeRequest, conn_id: Option<&str>) -> Result<ResizeResponse> {
        ensure!(!req.root.trim().is_empty(), "缺少仓库路径");
        ensure!(!req.client_id.trim().is_empty(), "缺少终端客户端标识");
        let (cols, rows) = clamp_dims(Some(req.cols), Some(req.rows)).context("终端尺寸无效")?;

        let session = self.get_session(&req.root).context("终端会话尚未启动")?;

        let focus = req.focus.unwrap_or(false);
        let force = req.force.unwrap_or(false);

        let (response, state_event, resize_action) = {
            let mut inner = session
                .inner
                .lock()
                .expect("terminal session lock poisoned");
            inner.check_client_connection(&req.client_id, conn_id)?;
            let prev_active = inner.active_client_id.clone();
            let prev_dims = (inner.cols, inner.rows);

            let is_already_active =
                inner.active_client_id.as_deref() == Some(req.client_id.as_str());
            let promote = focus || force || inner.active_client_id.is_none() || is_already_active;

            let seq = if promote {
                inner.activity_seq += 1;
                inner.activity_seq
            } else {
                inner
                    .clients
                    .get(&req.client_id)
                    .map_or(0, |c| c.last_active_seq)
            };

            let entry = inner
                .clients
                .entry(req.client_id.clone())
                .or_insert_with(|| AttachedClient {
                    client_id: req.client_id.clone(),
                    conn_id: None,
                    cols: Some(cols),
                    rows: Some(rows),
                    last_active_seq: seq,
                    input: InputStream::new(),
                });
            entry.cols = Some(cols);
            entry.rows = Some(rows);
            if promote {
                entry.last_active_seq = seq;
            }

            let mut resize_action = None;
            if promote {
                inner.active_client_id = Some(req.client_id.clone());
                let dims_changed = (cols, rows) != (inner.cols, inner.rows);
                if dims_changed {
                    inner.cols = cols;
                    inner.rows = rows;
                }
                if inner.status == TerminalStatus::Running {
                    if force {
                        resize_action = Some((cols, rows, ResizeMode::ForceRedraw));
                    } else if dims_changed {
                        resize_action = Some((cols, rows, ResizeMode::Normal));
                    }
                }
            }

            let changed =
                inner.active_client_id != prev_active || (inner.cols, inner.rows) != prev_dims;
            let state_event = changed.then(|| session.snapshot_state_event(&inner));
            let response = ResizeResponse {
                cols: inner.cols,
                rows: inner.rows,
                active_client_id: inner.active_client_id.clone(),
            };
            (response, state_event, resize_action)
        };

        if let Some((c, r, mode)) = resize_action {
            session.pty.resize(c, r, mode)?;
        }
        if let Some(event) = state_event {
            let _ = self.inner.events.send(event);
        }
        Ok(response)
    }

    /// Terminates any existing terminal for `root` and spawns a fresh generation.
    ///
    /// # Errors
    /// Returns an error if `root`/`client_id` are empty or spawning the new PTY fails.
    pub fn restart(&self, req: RestartRequest, conn_id: Option<&str>) -> Result<AttachResponse> {
        ensure!(!req.root.trim().is_empty(), "缺少仓库路径");
        ensure!(!req.client_id.trim().is_empty(), "缺少终端客户端标识");

        let gate = self.inner.root_gate(&req.root);
        let _guard = gate.lock().expect("terminal root gate poisoned");

        let requested_dims = clamp_dims(req.cols, req.rows);
        let conn_owned = conn_id.filter(|s| !s.is_empty()).map(str::to_owned);

        let old_session = self
            .inner
            .sessions
            .lock()
            .expect("terminal sessions lock poisoned")
            .map
            .remove(&req.root);

        let (mut clients, fallback_dims, next_seq) = if let Some(old) = old_session {
            let (clients, dims, seq) = {
                let inner = old.inner.lock().expect("terminal session lock poisoned");
                let requester_dims = inner
                    .clients
                    .get(&req.client_id)
                    .and_then(|c| c.cols.zip(c.rows));
                (
                    inner.clients.clone(),
                    requester_dims.unwrap_or((inner.cols, inner.rows)),
                    inner.activity_seq + 1,
                )
            };
            old.terminate();
            (clients, dims, seq)
        } else {
            (HashMap::new(), (DEFAULT_COLS, DEFAULT_ROWS), 1)
        };

        let (cols, rows) = requested_dims.unwrap_or(fallback_dims);
        for client in clients.values_mut() {
            client.input = InputStream::new();
        }
        let entry = clients
            .entry(req.client_id.clone())
            .or_insert_with(|| AttachedClient {
                client_id: req.client_id.clone(),
                conn_id: conn_owned.clone(),
                cols: Some(cols),
                rows: Some(rows),
                last_active_seq: next_seq,
                input: InputStream::new(),
            });
        entry.conn_id = conn_owned;
        entry.cols = Some(cols);
        entry.rows = Some(rows);
        entry.last_active_seq = next_seq;

        let input_stream = entry.input.id.clone();
        let session = self.inner.spawn_session(
            &req.root,
            cols,
            rows,
            clients,
            Some(req.client_id.clone()),
            next_seq,
        )?;
        self.inner
            .sessions
            .lock()
            .expect("terminal sessions lock poisoned")
            .map
            .insert(req.root.clone(), session.clone());

        let (response, state_event) = {
            let inner = session
                .inner
                .lock()
                .expect("terminal session lock poisoned");
            let replay = inner.ring.snapshot_for_attach(false, None);
            let state_event = session.snapshot_state_event(&inner);
            let response = AttachResponse {
                root: session.root.clone(),
                input_stream,
                generation: session.generation,
                status: inner.status,
                exit_code: inner.exit_code,
                shell: session.shell.clone(),
                cols: inner.cols,
                rows: inner.rows,
                active_client_id: inner.active_client_id.clone(),
                interacted: inner.interacted,
                reset: true,
                start_offset: replay.start_offset,
                cursor: replay.cursor,
                data: replay.data,
            };
            (response, state_event)
        };

        let _ = self.inner.events.send(state_event);
        Ok(response)
    }

    /// Terminates and removes the terminal session for `root`, returning whether one existed.
    pub fn close(&self, root: &str) -> bool {
        let gate = self.inner.root_gate(root);
        let _guard = gate.lock().expect("terminal root gate poisoned");

        let removed = {
            let mut state = self
                .inner
                .sessions
                .lock()
                .expect("terminal sessions lock poisoned");
            let epoch = state.root_close_epochs.entry(root.to_owned()).or_insert(0);
            *epoch = epoch.wrapping_add(1);
            state.map.remove(root)
        };
        let Some(session) = removed else {
            return false;
        };
        let attached_connections = session.attached_connections();
        session.terminate();
        let _ = self.inner.events.send(TerminalEvent::Closed {
            root: root.to_owned(),
            generation: session.generation,
            attached_connections,
            peer_id: None,
        });
        true
    }

    /// Terminates all live terminal sessions without blocking (used on [`State`] drop).
    pub fn close_all(&self) {
        let sessions: Vec<Arc<TerminalSession>> = {
            let mut state = match self.inner.sessions.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            state.close_epoch = state.close_epoch.wrapping_add(1);
            state.map.drain().map(|(_, session)| session).collect()
        };
        for session in sessions {
            session.terminate();
        }
    }

    /// Detaches every client bound to `conn_id` across all repositories and reassigns size ownership.
    pub fn detach_connection(&self, conn_id: &str) {
        if conn_id.is_empty() {
            return;
        }
        let sessions: Vec<Arc<TerminalSession>> = self
            .inner
            .sessions
            .lock()
            .expect("terminal sessions lock poisoned")
            .map
            .values()
            .cloned()
            .collect();

        for session in sessions {
            let (state_event, resize_action) = {
                let mut inner = session
                    .inner
                    .lock()
                    .expect("terminal session lock poisoned");
                let before = inner.clients.len();
                inner
                    .clients
                    .retain(|_, client| client.conn_id.as_deref() != Some(conn_id));
                if inner.clients.len() == before {
                    (None, None)
                } else {
                    reconcile_active_after_leave(&session, &mut inner)
                }
            };
            if let Some((cols, rows)) = resize_action {
                let _ = session.pty.resize(cols, rows, ResizeMode::Normal);
            }
            if let Some(event) = state_event {
                let _ = self.inner.events.send(event);
            }
        }
    }

    /// Returns the deduplicated, sorted list of remote connection IDs currently attached to `root`.
    pub fn attached_connections(&self, root: &str) -> Vec<String> {
        self.get_session(root)
            .map(|session| session.attached_connections())
            .unwrap_or_default()
    }

    /// Returns a deterministic snapshot of every session with at least one attached remote connection.
    pub fn attached_sessions_snapshot(&self) -> Vec<AttachedSessionSnapshot> {
        let sessions: Vec<Arc<TerminalSession>> = self
            .inner
            .sessions
            .lock()
            .expect("terminal sessions lock poisoned")
            .map
            .values()
            .cloned()
            .collect();
        let mut snapshots: Vec<AttachedSessionSnapshot> = sessions
            .into_iter()
            .filter_map(|session| {
                let connections = session.attached_connections();
                (!connections.is_empty()).then(|| AttachedSessionSnapshot {
                    root: session.root.clone(),
                    generation: session.generation,
                    connections,
                })
            })
            .collect();
        snapshots.sort_by(|a, b| a.root.cmp(&b.root));
        snapshots
    }

    /// Number of currently running terminal sessions across all repositories.
    pub fn active_count(&self) -> usize {
        let sessions: Vec<Arc<TerminalSession>> = self
            .inner
            .sessions
            .lock()
            .expect("terminal sessions lock poisoned")
            .map
            .values()
            .cloned()
            .collect();
        sessions
            .into_iter()
            .filter(|s| {
                s.inner
                    .lock()
                    .expect("terminal session lock poisoned")
                    .status
                    == TerminalStatus::Running
            })
            .count()
    }

    /// Number of currently running terminal sessions that have received user input.
    pub fn interacted_active_count(&self) -> usize {
        let sessions: Vec<Arc<TerminalSession>> = self
            .inner
            .sessions
            .lock()
            .expect("terminal sessions lock poisoned")
            .map
            .values()
            .cloned()
            .collect();
        sessions
            .into_iter()
            .filter(|s| {
                let inner = s.inner.lock().expect("terminal session lock poisoned");
                inner.status == TerminalStatus::Running && inner.interacted
            })
            .count()
    }
}

fn reconcile_active_after_leave(
    session: &TerminalSession,
    inner: &mut SessionInner,
) -> (Option<TerminalEvent>, Option<(u16, u16)>) {
    let active_missing = inner
        .active_client_id
        .as_deref()
        .is_some_and(|id| !inner.clients.contains_key(id));
    if !active_missing {
        return (None, None);
    }

    let next_dims_and_id = pick_most_recent_client(&inner.clients)
        .map(|client| (client.client_id.clone(), client.cols.zip(client.rows)));

    let mut resize_action = None;
    match next_dims_and_id {
        Some((next_id, dims)) => {
            inner.active_client_id = Some(next_id);
            if let Some((c, r)) = dims
                && (c, r) != (inner.cols, inner.rows)
            {
                inner.cols = c;
                inner.rows = r;
                if inner.status == TerminalStatus::Running {
                    resize_action = Some((c, r));
                }
            }
        }
        None => {
            inner.active_client_id = None;
        }
    }

    (Some(session.snapshot_state_event(inner)), resize_action)
}

fn run_output_pump(
    session: Arc<TerminalSession>,
    events: broadcast::Sender<TerminalEvent>,
    output_rx: mpsc::Receiver<Vec<u8>>,
    exit_rx: mpsc::Receiver<Option<i32>>,
    batch_window: Duration,
) {
    let mut decoder = Utf8StreamDecoder::default();
    let flush = |data: String| {
        if data.is_empty() || session.closing.load(Ordering::SeqCst) {
            return;
        }
        let (start_offset, cursor) = {
            let mut inner = session
                .inner
                .lock()
                .expect("terminal session lock poisoned");
            inner.ring.push_str(&data)
        };
        let _ = events.send(TerminalEvent::Output {
            root: session.root.clone(),
            generation: session.generation,
            start_offset,
            cursor,
            data,
            peer_id: None,
        });
    };

    let mut last_read: Option<Instant> = None;
    while let Ok(first) = output_rx.recv() {
        if session.closing.load(Ordering::SeqCst) {
            break;
        }
        let mut pending = decoder.push(&first);
        if pending.is_empty() {
            continue;
        }
        let now = Instant::now();
        let idle = last_read.is_none_or(|last| now.duration_since(last) >= batch_window);
        last_read = Some(now);
        if idle && pending.len() <= INTERACTIVE_OUTPUT_BYTES {
            flush(pending);
            continue;
        }
        let deadline = now + batch_window;
        let mut disconnected = false;
        while pending.len() < BATCH_MAX_BYTES {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match output_rx.recv_timeout(remaining) {
                Ok(more) => {
                    if session.closing.load(Ordering::SeqCst) {
                        return;
                    }
                    last_read = Some(Instant::now());
                    pending.push_str(&decoder.push(&more));
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        flush(pending);
        if disconnected {
            break;
        }
    }

    if session.closing.load(Ordering::SeqCst) {
        return;
    }

    flush(decoder.finish());

    let exit_code = exit_rx.recv_timeout(Duration::from_secs(5)).ok().flatten();

    if session.closing.load(Ordering::SeqCst) {
        return;
    }

    let state_event = {
        let mut inner = session
            .inner
            .lock()
            .expect("terminal session lock poisoned");
        inner.status = TerminalStatus::Exited;
        inner.exit_code = exit_code;
        session.snapshot_state_event(&inner)
    };
    let _ = events.send(state_event);
}

/// Dispatches `/terminal/*` JSON RPC routes against `st.terminals`.
pub(crate) fn handle_route(
    st: &State,
    route: &str,
    body: &Value,
    conn_id: Option<&str>,
) -> Result<Value> {
    match route {
        "/terminal/attach" | "/terminal/resume" => {
            let req: AttachRequest =
                serde_json::from_value(body.clone()).context("终端附着参数无效")?;
            Ok(serde_json::to_value(st.terminals.attach_or_resume(
                req,
                conn_id,
                route == "/terminal/attach",
                body["inputStream"].as_str(),
            )?)?)
        }
        "/terminal/detach" => {
            let req: DetachRequest =
                serde_json::from_value(body.clone()).context("终端分离参数无效")?;
            Ok(serde_json::to_value(st.terminals.detach(req, conn_id)?)?)
        }
        "/terminal/input" => {
            let req: InputRequest =
                serde_json::from_value(body.clone()).context("终端输入参数无效")?;
            let order = body
                .get("order")
                .map(|value| serde_json::from_value(value.clone()))
                .transpose()
                .context("终端输入序号无效")?;
            Ok(serde_json::to_value(
                st.terminals.input_with_order(req, conn_id, order)?,
            )?)
        }
        "/terminal/resize" => {
            let req: ResizeRequest =
                serde_json::from_value(body.clone()).context("终端尺寸参数无效")?;
            Ok(serde_json::to_value(st.terminals.resize(req, conn_id)?)?)
        }
        "/terminal/restart" => {
            let req: RestartRequest =
                serde_json::from_value(body.clone()).context("终端重启参数无效")?;
            Ok(serde_json::to_value(st.terminals.restart(req, conn_id)?)?)
        }
        "/terminal/close" => {
            let req: CloseRequest =
                serde_json::from_value(body.clone()).context("终端关闭参数无效")?;
            ensure!(!req.root.trim().is_empty(), "缺少仓库路径");
            Ok(json!({ "closed": st.terminals.close(&req.root) }))
        }
        _ => bail!("不支持的终端路由 {route}"),
    }
}

#[cfg(test)]
mod tests;
