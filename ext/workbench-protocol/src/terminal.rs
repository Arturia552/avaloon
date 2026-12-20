//! Client-side terminal protocol engine: 512 KiB byte ring buffer, resync overlap trimming,
//! bounded ordered input sliding window, per-repository keep-alive tracking, and VT100/xterm key encoding.

use std::collections::{HashMap, HashSet, VecDeque};

/// Maximum retained local replay size per repository (512 KiB, matching host ring buffer).
pub const MAX_LOCAL_REPLAY_BYTES: usize = 512 * 1024;
/// Maximum coalesced byte span for contiguous output events queued during attach/restart (64 KiB).
pub const MAX_PENDING_OUTPUT_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum UTF-8 byte length of a single outbound `/terminal/input` chunk (64 KiB).
pub const INPUT_CHUNK_BYTES: usize = 64 * 1024;
/// Maximum number of in-flight `/terminal/input` chunks on an ordered stream.
pub const INPUT_WINDOW: usize = 4;
/// Maximum queued outbound input bytes before rejecting further writes (4 MiB).
pub const MAX_PENDING_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// Lifecycle status of a repository's terminal session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TerminalStatus {
    /// Interactive shell process is running.
    #[default]
    Running,
    /// Shell process has exited or been closed.
    Exited,
}

/// Bracketed paste mode for [`encode_bracketed_paste`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PasteMode {
    /// Normalize line endings only without bracketed paste escape delimiters.
    #[default]
    Plain,
    /// Strip embedded bracketed-paste sequences and wrap in `\x1b[200~...\x1b[201~`.
    Bracketed,
}

/// Policy controlling whether attach/resume may reuse the cached `(generation, cursor)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AttachCursorPolicy {
    /// Reuse cached `(generation, cursor)` when screen matches or replay buffer is complete.
    #[default]
    ReuseCached,
    /// Ignore cached cursor and request a full replay from the host.
    ResetCursor,
}

/// Modifier state passed to [`encode_terminal_key`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TerminalKeyModifiers {
    /// Whether Ctrl is active.
    pub ctrl: bool,
    /// Whether Alt/Option is active.
    pub alt: bool,
    /// Whether Shift is active.
    pub shift: bool,
    /// Whether Meta/Command/Super is active (causes key encoding to return `None`).
    pub meta: bool,
    /// Whether DECCKM application cursor mode (`\x1bO...`) is enabled for unmodified cursor keys.
    pub application_cursor: bool,
}

/// Stateless VT100/xterm key, control-byte, bracketed-paste, and UTF-8 boundary encoder.
#[derive(Debug, Clone, Copy, Default)]
pub struct TerminalKeyEncoder;

impl TerminalKeyEncoder {
    /// Encodes a single `Ctrl+<ch>` character into its ASCII control byte string.
    #[must_use]
    pub fn encode_ctrl_key(ch: &str) -> Option<String> {
        encode_ctrl_key(ch)
    }

    /// Encodes a keyboard key and modifiers into a VT100/xterm escape sequence or UTF-8 string.
    #[must_use]
    pub fn encode_terminal_key(key: &str, modifiers: TerminalKeyModifiers) -> Option<String> {
        encode_terminal_key(key, modifiers)
    }

    /// Normalizes newlines to `\r` and optionally wraps pasted text in bracketed paste delimiters.
    #[must_use]
    pub fn encode_bracketed_paste(text: &str, mode: PasteMode) -> String {
        encode_bracketed_paste(text, mode)
    }

    /// Returns the UTF-8 byte length of `text`.
    #[must_use]
    pub const fn utf8_byte_length(text: &str) -> usize {
        text.len()
    }

    /// Slices `text` starting at exact UTF-8 byte offset `skip_bytes`, returning `None` on mismatch.
    #[must_use]
    pub fn slice_utf8_from_byte_offset(text: &str, skip_bytes: usize) -> Option<&str> {
        slice_utf8_from_byte_offset(text, skip_bytes)
    }

    /// Returns the longest UTF-8-aligned suffix of `text` fitting within `max_bytes`.
    #[must_use]
    pub fn trim_utf8_tail(text: &str, max_bytes: usize) -> &str {
        trim_utf8_tail(text, max_bytes)
    }
}

/// Encodes a single `Ctrl+<ch>` character into its ASCII control byte string.
#[must_use]
pub fn encode_ctrl_key(ch: &str) -> Option<String> {
    let bytes = ch.as_bytes();
    if bytes.len() != 1 {
        return None;
    }
    let byte = match bytes[0] {
        b'a'..=b'z' => bytes[0] - 0x60,
        b'A'..=b'Z' => bytes[0] - 0x40,
        b'@' | b' ' | b'2' => 0x00,
        b'[' | b'3' => 0x1b,
        b'\\' | b'4' => 0x1c,
        b']' | b'5' => 0x1d,
        b'^' | b'6' => 0x1e,
        b'_' | b'/' | b'7' => 0x1f,
        b'?' | b'8' => 0x7f,
        _ => return None,
    };
    Some((byte as char).to_string())
}

/// Encodes a keyboard key and modifiers into a VT100/xterm escape sequence or UTF-8 string.
#[must_use]
pub fn encode_terminal_key(key: &str, modifiers: TerminalKeyModifiers) -> Option<String> {
    if key.is_empty()
        || matches!(
            key,
            "Shift"
                | "Control"
                | "Alt"
                | "Meta"
                | "AltGraph"
                | "CapsLock"
                | "NumLock"
                | "ScrollLock"
                | "Dead"
                | "Process"
                | "Unidentified"
        )
        || modifiers.meta
    {
        return None;
    }

    let mod_param = 1u8
        + u8::from(modifiers.shift)
        + (u8::from(modifiers.alt) * 2)
        + (u8::from(modifiers.ctrl) * 4);

    match key {
        "Enter" => return Some(if modifiers.alt { "\x1b\r" } else { "\r" }.to_owned()),
        "Tab" => {
            if modifiers.shift {
                return Some("\x1b[Z".to_owned());
            }
            return Some(if modifiers.alt { "\x1b\t" } else { "\t" }.to_owned());
        }
        "Escape" => return Some("\x1b".to_owned()),
        "Backspace" => {
            return Some(
                match (modifiers.ctrl, modifiers.alt) {
                    (true, true) => "\x1b\x08",
                    (true, false) => "\x08",
                    (false, true) => "\x1b\x7f",
                    (false, false) => "\x7f",
                }
                .to_owned(),
            );
        }
        _ => {}
    }

    let cursor_final = match key {
        "ArrowUp" => Some('A'),
        "ArrowDown" => Some('B'),
        "ArrowRight" => Some('C'),
        "ArrowLeft" => Some('D'),
        "Home" => Some('H'),
        "End" => Some('F'),
        _ => None,
    };
    if let Some(final_ch) = cursor_final {
        return Some(if mod_param > 1 {
            format!("\x1b[1;{mod_param}{final_ch}")
        } else if modifiers.application_cursor {
            format!("\x1bO{final_ch}")
        } else {
            format!("\x1b[{final_ch}")
        });
    }

    let ss3_final = match key {
        "F1" => Some('P'),
        "F2" => Some('Q'),
        "F3" => Some('R'),
        "F4" => Some('S'),
        _ => None,
    };
    if let Some(final_ch) = ss3_final {
        return Some(if mod_param > 1 {
            format!("\x1b[1;{mod_param}{final_ch}")
        } else {
            format!("\x1bO{final_ch}")
        });
    }

    let tilde_code = match key {
        "Insert" => Some(2u8),
        "Delete" => Some(3),
        "PageUp" => Some(5),
        "PageDown" => Some(6),
        "F5" => Some(15),
        "F6" => Some(17),
        "F7" => Some(18),
        "F8" => Some(19),
        "F9" => Some(20),
        "F10" => Some(21),
        "F11" => Some(23),
        "F12" => Some(24),
        _ => None,
    };
    if let Some(code) = tilde_code {
        return Some(if mod_param > 1 {
            format!("\x1b[{code};{mod_param}~")
        } else {
            format!("\x1b[{code}~")
        });
    }

    if modifiers.ctrl {
        let seq = encode_ctrl_key(key)?;
        return Some(if modifiers.alt {
            format!("\x1b{seq}")
        } else {
            seq
        });
    }

    let mut chars = key.chars();
    if chars.next().is_some() && chars.next().is_none() {
        return Some(if modifiers.alt {
            format!("\x1b{key}")
        } else {
            key.to_owned()
        });
    }

    None
}

/// Normalizes `\r\n` and `\n` to `\r`, and in [`PasteMode::Bracketed`] removes embedded
/// `\x1b[200~`/`\x1b[201~` sequences before wrapping in bracketed paste delimiters.
#[must_use]
pub fn encode_bracketed_paste(text: &str, mode: PasteMode) -> String {
    let mut normalized = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            normalized.push_str(&text[start..=i]);
            i += 2;
            start = i;
        } else if bytes[i] == b'\n' {
            normalized.push_str(&text[start..i]);
            normalized.push('\r');
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    normalized.push_str(&text[start..]);

    if mode == PasteMode::Plain {
        return normalized;
    }

    let mut out = String::with_capacity(normalized.len() + 12);
    out.push_str("\x1b[200~");
    let norm_bytes = normalized.as_bytes();
    let mut copy_from = 0usize;
    let mut pos = 0usize;
    while pos + 6 <= norm_bytes.len() {
        let slice = &norm_bytes[pos..pos + 6];
        if slice == b"\x1b[200~" || slice == b"\x1b[201~" {
            out.push_str(&normalized[copy_from..pos]);
            pos += 6;
            copy_from = pos;
        } else {
            pos += 1;
        }
    }
    out.push_str(&normalized[copy_from..]);
    out.push_str("\x1b[201~");
    out
}

/// Slices `text` starting at exact UTF-8 byte offset `skip_bytes`, returning `None` if `skip_bytes`
/// exceeds `text.len()` or does not fall on a UTF-8 character boundary.
#[must_use]
pub fn slice_utf8_from_byte_offset(text: &str, skip_bytes: usize) -> Option<&str> {
    if skip_bytes == 0 {
        return Some(text);
    }
    if skip_bytes > text.len() || !text.is_char_boundary(skip_bytes) {
        return None;
    }
    Some(&text[skip_bytes..])
}

/// Returns the longest UTF-8-aligned suffix of `text` whose byte length is at most `max_bytes`.
#[must_use]
pub fn trim_utf8_tail(text: &str, max_bytes: usize) -> &str {
    if max_bytes == 0 || text.is_empty() {
        return "";
    }
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Fixed-capacity UTF-8 byte ring buffer with O(1) leading continuation-byte trimming.
#[derive(Debug, Clone)]
struct ReplayRingBuffer {
    buf: VecDeque<u8>,
    capacity: usize,
}

impl ReplayRingBuffer {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    fn from_str(capacity: usize, text: &str) -> Self {
        let mut ring = Self::with_capacity(capacity);
        ring.push_str(text);
        ring
    }

    fn len(&self) -> usize {
        self.buf.len()
    }

    fn push_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if text.len() >= self.capacity {
            let tail = trim_utf8_tail(text, self.capacity);
            self.buf.clear();
            self.buf.extend(tail.as_bytes());
            return;
        }
        self.buf.extend(text.as_bytes());
        if self.buf.len() > self.capacity {
            let excess = self.buf.len() - self.capacity;
            self.buf.drain(..excess);
            // Advance past up to 3 leading UTF-8 continuation bytes in O(1).
            while let Some(&byte) = self.buf.front() {
                if (byte & 0b1100_0000) == 0b1000_0000 {
                    self.buf.pop_front();
                } else {
                    break;
                }
            }
        }
    }

    fn read_string(&self) -> String {
        if self.buf.is_empty() {
            return String::new();
        }
        let mut out = Vec::with_capacity(self.buf.len());
        let (first, second) = self.buf.as_slices();
        out.extend_from_slice(first);
        out.extend_from_slice(second);
        String::from_utf8(out).expect("replay ring buffer always maintains valid UTF-8")
    }
}

#[derive(Debug, Clone)]
struct RepoReplayState {
    generation: u64,
    cursor: u64,
    replay: ReplayRingBuffer,
    replay_complete: bool,
    interacted: Option<bool>,
    title: Option<String>,
}

/// Snapshot of a repository's locally cached replay state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepoCacheSnapshot {
    /// Terminal generation associated with this cache entry.
    pub generation: u64,
    /// Last applied monotonic byte cursor.
    pub cursor: u64,
    /// Retained UTF-8 replay buffer (at most 512 KiB).
    pub replay_buffer: String,
    /// Exact UTF-8 byte length of `replay_buffer`.
    pub replay_bytes: usize,
    /// Whether `replay_buffer` represents a complete recoverable screen history.
    pub replay_complete: bool,
    /// Whether the user has interacted with this terminal generation.
    pub interacted: Option<bool>,
    /// Last observed OSC terminal title, if non-empty.
    pub title: Option<String>,
}

/// Cached `(generation, cursor)` pair eligible for incremental attach/resume.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AttachCursor {
    /// Cached session generation.
    pub generation: u64,
    /// Cached monotonic byte offset.
    pub cursor: u64,
}

/// Inputs required to apply an `/terminal/attach`, `/terminal/resume`, or `/terminal/restart` reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AttachApplyInput {
    /// Repository root path.
    pub root: String,
    /// Optional ordered input stream identifier returned by the host.
    pub input_stream: Option<String>,
    /// Terminal generation returned by the host.
    pub generation: u64,
    /// Terminal lifecycle status returned by the host.
    pub status: TerminalStatus,
    /// Optional interaction state reported by the host.
    pub interacted: Option<bool>,
    /// Whether the host instructed the client to reset its terminal screen.
    pub reset: bool,
    /// Starting byte offset of `data`.
    pub start_offset: u64,
    /// Ending monotonic byte cursor of `data`.
    pub cursor: u64,
    /// Replay or delta UTF-8 bytes returned by the host.
    pub data: String,
    /// Whether this response came from `/terminal/restart`.
    pub is_restart: bool,
    /// Whether this request reused a cached `(generation, cursor)` pair.
    pub use_cached_cursor: bool,
}

/// Screen, title, interaction, and input-reset plan computed from [`AttachApplyInput`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AttachApplyPlan {
    /// Whether the UI terminal must call `reset()` before writing `write`.
    pub reset: bool,
    /// Coalesced UTF-8 string to write to the UI terminal (may be empty).
    pub write: String,
    /// When `Some`, replaces the UI title signal (empty string clears it); `None` preserves it.
    pub title: Option<String>,
    /// Resolved interaction state for this repository.
    pub interacted: bool,
    /// Whether pending input requests must be aborted and sticky modifiers reset.
    pub reset_input: bool,
}

/// Coalesced output batch ready to flush to `TerminalRef.write` in one frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FlushedOutputBatch {
    /// Repository root path.
    pub root: String,
    /// Session generation for this batch.
    pub generation: u64,
    /// Monotonic byte cursor after applying `data`.
    pub cursor: u64,
    /// Coalesced UTF-8 string for `TerminalRef.write`.
    pub data: String,
}

/// Action required by the controller after ingesting a live output event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutputIngestAction {
    /// Event was stale or duplicate and ignored.
    #[default]
    Ignored,
    /// Chunk was appended to the active frame batch; schedule or run flush.
    Buffered,
    /// Byte gap or UTF-8 boundary mismatch detected; re-attach preserving cached cursor.
    Reattach,
    /// Newer generation detected; re-attach resetting cached cursor.
    ReattachReset,
}

/// Result of [`TerminalClientEngine::ingest_output`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct OutputIngestResult {
    /// Action the controller should perform.
    pub action: OutputIngestAction,
    /// Any previously buffered frame output flushed before transitioning state.
    pub flushed: Option<FlushedOutputBatch>,
}

/// Decision returned by [`TerminalClientEngine::evaluate_resync`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResyncAction {
    /// Event targets a stale generation and should be ignored.
    #[default]
    Ignore,
    /// Resume incrementally without clearing cached cursor.
    Resume,
    /// Generation changed; resume with cursor reset.
    ResumeReset,
}

/// Inbound terminal stream event stored during in-flight attach/restart or applied to keep-alive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Live PTY output slice.
    Output {
        /// Repository root path.
        root: String,
        /// Monotonic session generation.
        generation: u64,
        /// Starting byte offset of `data`.
        start_offset: u64,
        /// Ending byte offset of `data`.
        cursor: u64,
        /// UTF-8 output text.
        data: String,
        /// Optional remote peer identifier.
        peer_id: Option<String>,
    },
    /// Lifecycle/dimension/owner state update.
    State {
        /// Repository root path.
        root: String,
        /// Monotonic session generation.
        generation: u64,
        /// Running or exited status.
        status: TerminalStatus,
        /// Optional process exit code.
        exit_code: Option<i32>,
        /// Shell path or name.
        shell: String,
        /// Terminal width in columns.
        cols: u32,
        /// Terminal height in rows.
        rows: u32,
        /// Active sizing owner client id, if any.
        active_client_id: Option<String>,
        /// Optional interaction flag.
        interacted: Option<bool>,
        /// Optional remote peer identifier.
        peer_id: Option<String>,
    },
    /// Remote terminal session closed.
    Closed {
        /// Repository root path.
        root: String,
        /// Monotonic session generation.
        generation: u64,
        /// Optional remote peer identifier.
        peer_id: Option<String>,
    },
    /// Host requested resynchronization (`root == "*"` for broadcast).
    Resync {
        /// Repository root path or `"*"`.
        root: String,
        /// Monotonic session generation (`0` when broadcast).
        generation: u64,
        /// Optional remote peer identifier.
        peer_id: Option<String>,
    },
}

/// Outbound UTF-8-safe input chunk produced by [`TerminalClientEngine::drain_input_chunks`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct InputChunk {
    /// Local monotonic ticket passed back to [`TerminalClientEngine::ack_input_chunk`].
    pub ticket: u64,
    /// UTF-8 chunk payload (at most [`INPUT_CHUNK_BYTES`], unless a single char exceeds cap).
    pub data: String,
    /// Ordered input stream identifier when the host supports ordered windows.
    pub stream: Option<String>,
    /// Zero-based sequence number within `stream`.
    pub seq: Option<u64>,
}

/// Attach/resume/restart RPC result applied to the per-repository keep-alive tracker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeepAliveAttachUpdate {
    /// Repository root resolved from response or request body.
    pub root: String,
    /// Optional generation reported by the host.
    pub generation: Option<u64>,
    /// Optional terminal status (`Running` or `Exited`).
    pub status: Option<TerminalStatus>,
    /// Optional interaction flag reported by the host.
    pub interacted: Option<bool>,
    /// Whether this update originated from `/terminal/restart`.
    pub restart: bool,
    /// Optional ordered input stream identifier.
    pub input_stream: Option<String>,
}

/// Completed `/terminal/input` RPC outcome applied to the per-repository keep-alive tracker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeepAliveInputAck {
    /// Repository root targeted by the input RPC.
    pub root: String,
    /// Whether the host accepted the input (`reply.ok == true`).
    pub ok: bool,
    /// Whether the input was only buffered in the host's reorder queue.
    pub buffered: bool,
    /// Optional `order.stream` sent in the input request.
    pub order_stream: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ScreenState {
    root: String,
    generation: Option<u64>,
    cursor: u64,
}

#[derive(Debug, Clone)]
struct OutputBatch {
    root: String,
    generation: u64,
    cursor: u64,
    data: String,
}

#[derive(Debug, Clone, Copy)]
struct InputWindowSlot {
    ticket: u64,
    done: bool,
}

#[derive(Debug)]
struct InputQueue {
    stream: Option<String>,
    next_seq: u64,
    next_ticket: u64,
    window: VecDeque<InputWindowSlot>,
    pending: VecDeque<u8>,
    max_pending_bytes: usize,
    chunk_bytes: usize,
    window_limit: usize,
}

impl InputQueue {
    fn new(max_pending_bytes: usize, chunk_bytes: usize, window_limit: usize) -> Self {
        Self {
            stream: None,
            next_seq: 0,
            next_ticket: 0,
            window: VecDeque::with_capacity(window_limit),
            pending: VecDeque::new(),
            max_pending_bytes,
            chunk_bytes: chunk_bytes.max(1),
            window_limit: window_limit.max(1),
        }
    }

    fn clear(&mut self) {
        self.stream = None;
        self.next_seq = 0;
        self.window.clear();
        self.pending.clear();
    }

    fn enqueue(&mut self, data: &str) -> bool {
        if data.is_empty() {
            return true;
        }
        let Some(next_len) = self.pending.len().checked_add(data.len()) else {
            return false;
        };
        if next_len > self.max_pending_bytes {
            return false;
        }
        self.pending.extend(data.as_bytes());
        true
    }

    fn pop_utf8_chunk(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        let cut = if self.pending.len() <= self.chunk_bytes {
            self.pending.len()
        } else {
            let mut idx = self.chunk_bytes;
            while idx > 0 && (self.pending[idx] & 0b1100_0000) == 0b1000_0000 {
                idx -= 1;
            }
            if idx == 0 {
                // Single UTF-8 scalar exceeds chunk_bytes (only possible with tiny test caps).
                idx = 1;
                while idx < self.pending.len() && (self.pending[idx] & 0b1100_0000) == 0b1000_0000 {
                    idx += 1;
                }
            }
            idx
        };

        let mut bytes = Vec::with_capacity(cut);
        let (first, second) = self.pending.as_slices();
        let take_first = first.len().min(cut);
        bytes.extend_from_slice(&first[..take_first]);
        let remaining = cut - take_first;
        if remaining > 0 {
            bytes.extend_from_slice(&second[..remaining]);
        }
        self.pending.drain(..cut);
        Some(String::from_utf8(bytes).expect("input queue always holds valid UTF-8"))
    }

    fn drain_chunks(&mut self) -> Vec<InputChunk> {
        let limit = if self.stream.is_some() {
            self.window_limit
        } else {
            1
        };
        let mut out = Vec::new();
        while !self.pending.is_empty() && self.window.len() < limit {
            let Some(data) = self.pop_utf8_chunk() else {
                break;
            };
            self.next_ticket = self.next_ticket.wrapping_add(1).max(1);
            let ticket = self.next_ticket;
            self.window.push_back(InputWindowSlot {
                ticket,
                done: false,
            });
            let (stream, seq) = if let Some(stream) = self.stream.clone() {
                let seq = self.next_seq;
                self.next_seq = self.next_seq.saturating_add(1);
                (Some(stream), Some(seq))
            } else {
                (None, None)
            };
            out.push(InputChunk {
                ticket,
                data,
                stream,
                seq,
            });
        }
        out
    }

    fn ack(&mut self, ticket: u64) -> bool {
        let Some(slot) = self.window.iter_mut().find(|slot| slot.ticket == ticket) else {
            return false;
        };
        slot.done = true;
        // Only contiguous completed replies advance the host's reorder window.
        while self.window.front().is_some_and(|slot| slot.done) {
            self.window.pop_front();
        }
        true
    }
}

#[derive(Debug, Clone)]
struct KeepAliveSession {
    token: u64,
    generation: Option<u64>,
    running: bool,
    stream: Option<String>,
}

/// Stateful client-side terminal protocol engine shared across desktop and mobile frontends.
#[derive(Debug)]
pub struct TerminalClientEngine {
    replay_capacity: usize,
    repos: HashMap<String, RepoReplayState>,
    screen: ScreenState,
    current_generation: Option<u64>,
    current_cursor: u64,
    batched_output: Option<OutputBatch>,
    pending_events: Vec<StreamEvent>,
    input: InputQueue,
    keep_alive_active_roots: HashSet<String>,
    keep_alive_sessions: HashMap<String, KeepAliveSession>,
    next_keep_alive_token: u64,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TerminalClientEngine>();
};

impl Default for TerminalClientEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalClientEngine {
    /// Creates an engine with the default 512 KiB replay ring buffer, 4 MiB input queue,
    /// 64 KiB input chunk size, and `INPUT_WINDOW = 4` sliding window.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(
            MAX_LOCAL_REPLAY_BYTES,
            MAX_PENDING_INPUT_BYTES,
            INPUT_CHUNK_BYTES,
            INPUT_WINDOW,
        )
    }

    /// Creates an engine with custom buffer and window capacities (primarily for unit tests).
    #[must_use]
    pub fn with_limits(
        replay_capacity: usize,
        max_pending_input_bytes: usize,
        input_chunk_bytes: usize,
        input_window: usize,
    ) -> Self {
        Self {
            replay_capacity: replay_capacity.max(1),
            repos: HashMap::new(),
            screen: ScreenState::default(),
            current_generation: None,
            current_cursor: 0,
            batched_output: None,
            pending_events: Vec::new(),
            input: InputQueue::new(max_pending_input_bytes, input_chunk_bytes, input_window),
            keep_alive_active_roots: HashSet::new(),
            keep_alive_sessions: HashMap::new(),
            next_keep_alive_token: 0,
        }
    }

    /// Returns the cached `(generation, cursor)` pair eligible for incremental attach/resume.
    #[must_use]
    pub fn prepare_attach(&self, root: &str, policy: AttachCursorPolicy) -> Option<AttachCursor> {
        if policy == AttachCursorPolicy::ResetCursor || root.is_empty() {
            return None;
        }
        let cached = self.repos.get(root)?;
        let matches_screen = self.screen.root == root
            && self.screen.generation == Some(cached.generation)
            && self.screen.cursor == cached.cursor;
        if matches_screen || cached.replay_complete {
            Some(AttachCursor {
                generation: cached.generation,
                cursor: cached.cursor,
            })
        } else {
            None
        }
    }

    /// Applies an attach, resume, or restart reply, updating local replay cache, screen cursor,
    /// and input stream state, and returns the exact render plan for the terminal view.
    pub fn apply_attach_response(&mut self, input: AttachApplyInput) -> AttachApplyPlan {
        let _ = self.flush_output_batch();
        let next_stream = input.input_stream.filter(|s| !s.is_empty());

        let (prev_gen, prev_cursor, prev_replay_complete, prev_interacted, prev_title) =
            match self.repos.get(&input.root) {
                Some(entry) if input.use_cached_cursor => (
                    Some(entry.generation),
                    Some(entry.cursor),
                    entry.replay_complete,
                    entry.interacted,
                    entry.title.clone(),
                ),
                _ => (None, None, false, None, None),
            };

        let same_screen = !input.is_restart
            && self.screen.root == input.root
            && self.screen.generation == Some(input.generation)
            && prev_cursor.is_some_and(|cursor| self.screen.cursor == cursor);

        let next_interacted = match input.interacted {
            Some(value) => value,
            None if input.is_restart => false,
            None => prev_gen == Some(input.generation) && prev_interacted.unwrap_or(false),
        };

        let (reset, write, title) = if !input.reset && same_screen {
            let mut delta: &str = "";
            let mut did_reset = false;
            if input.cursor > self.screen.cursor {
                if input.start_offset == self.screen.cursor {
                    delta = &input.data;
                } else if input.start_offset < self.screen.cursor {
                    match usize::try_from(self.screen.cursor - input.start_offset)
                        .ok()
                        .and_then(|skip| slice_utf8_from_byte_offset(&input.data, skip))
                    {
                        Some(sliced) => delta = sliced,
                        None => did_reset = true,
                    }
                } else {
                    did_reset = true;
                }
            }
            if !did_reset {
                let delta_owned = delta.to_owned();
                self.append_cache_chunk(&input.root, input.generation, input.cursor, &delta_owned);
                if let Some(entry) = self.repos.get_mut(&input.root) {
                    entry.interacted = Some(next_interacted);
                }
                (false, delta_owned, None)
            } else {
                self.set_cache_reset(
                    &input.root,
                    input.generation,
                    input.cursor,
                    &input.data,
                    Some(next_interacted),
                    None,
                );
                (true, input.data, Some(String::new()))
            }
        } else if !input.reset
            && !input.is_restart
            && prev_gen == Some(input.generation)
            && prev_replay_complete
            && let Some(cached_cursor) = prev_cursor
        {
            let delta: &str = if input.cursor <= cached_cursor {
                ""
            } else if input.start_offset < cached_cursor {
                usize::try_from(cached_cursor - input.start_offset)
                    .ok()
                    .and_then(|skip| slice_utf8_from_byte_offset(&input.data, skip))
                    .unwrap_or(&input.data)
            } else {
                &input.data
            };

            let restored_title = prev_title.clone().unwrap_or_default();
            let mut combined = self
                .repos
                .get(&input.root)
                .map_or_else(String::new, |entry| entry.replay.read_string());
            combined.push_str(delta);

            if let Some(entry) = self.repos.get_mut(&input.root) {
                entry.cursor = input.cursor;
                entry.replay.push_str(delta);
                entry.replay_complete = true;
                entry.interacted = Some(next_interacted);
                entry.title = prev_title;
            } else {
                self.set_cache_reset(
                    &input.root,
                    input.generation,
                    input.cursor,
                    &combined,
                    Some(next_interacted),
                    prev_title,
                );
            }
            (true, combined, Some(restored_title))
        } else {
            self.set_cache_reset(
                &input.root,
                input.generation,
                input.cursor,
                &input.data,
                Some(next_interacted),
                None,
            );
            (true, input.data, Some(String::new()))
        };

        let reset_input = input.status == TerminalStatus::Exited
            || self.current_generation != Some(input.generation)
            || self.input.stream != next_stream;
        if reset_input {
            self.input.clear();
            if input.status == TerminalStatus::Running {
                self.input.stream = next_stream;
            }
        }

        self.screen = ScreenState {
            root: input.root,
            generation: Some(input.generation),
            cursor: input.cursor,
        };
        self.current_generation = Some(input.generation);
        self.current_cursor = input.cursor;

        AttachApplyPlan {
            reset,
            write,
            title,
            interacted: next_interacted,
            reset_input,
        }
    }

    /// Ingests a live PTY output event, performing overlap trimming and per-frame coalescing.
    pub fn ingest_output(
        &mut self,
        root: &str,
        generation: u64,
        start_offset: u64,
        cursor: u64,
        data: &str,
    ) -> OutputIngestResult {
        let Some(current_gen) = self.current_generation else {
            return OutputIngestResult {
                action: OutputIngestAction::Ignored,
                flushed: None,
            };
        };
        if generation < current_gen {
            return OutputIngestResult {
                action: OutputIngestAction::Ignored,
                flushed: None,
            };
        }
        if generation > current_gen {
            let flushed = self.flush_output_batch();
            return OutputIngestResult {
                action: OutputIngestAction::ReattachReset,
                flushed,
            };
        }

        let mut flushed = None;
        if let Some(batch) = &self.batched_output
            && (batch.root != root || batch.generation != generation)
        {
            flushed = self.flush_output_batch();
        }

        let cur = self
            .batched_output
            .as_ref()
            .map_or(self.current_cursor, |batch| batch.cursor);
        if cursor <= cur {
            return OutputIngestResult {
                action: OutputIngestAction::Ignored,
                flushed,
            };
        }

        let chunk = if start_offset == cur {
            Some(data)
        } else if start_offset < cur {
            usize::try_from(cur - start_offset)
                .ok()
                .and_then(|skip| slice_utf8_from_byte_offset(data, skip))
        } else {
            None
        };

        let Some(chunk) = chunk else {
            let gap_flushed = self.flush_output_batch().or(flushed);
            return OutputIngestResult {
                action: OutputIngestAction::Reattach,
                flushed: gap_flushed,
            };
        };

        match &mut self.batched_output {
            Some(batch) => {
                if !chunk.is_empty() {
                    batch.data.push_str(chunk);
                }
                batch.cursor = cursor;
            }
            None => {
                self.batched_output = Some(OutputBatch {
                    root: root.to_owned(),
                    generation,
                    cursor,
                    data: chunk.to_owned(),
                });
            }
        }

        OutputIngestResult {
            action: OutputIngestAction::Buffered,
            flushed,
        }
    }

    /// Flushes any coalesced frame output into the 512 KiB repo ring buffer and returns it for writing.
    pub fn flush_output_batch(&mut self) -> Option<FlushedOutputBatch> {
        let batch = self.batched_output.take()?;
        if batch.root.is_empty() {
            return None;
        }
        self.screen = ScreenState {
            root: batch.root.clone(),
            generation: Some(batch.generation),
            cursor: batch.cursor,
        };
        self.current_cursor = batch.cursor;
        self.append_cache_chunk(&batch.root, batch.generation, batch.cursor, &batch.data);
        Some(FlushedOutputBatch {
            root: batch.root,
            generation: batch.generation,
            cursor: batch.cursor,
            data: batch.data,
        })
    }

    /// Evaluates whether an inbound `resync` event should be ignored, resumed, or reset-resumed.
    #[must_use]
    pub fn evaluate_resync(
        &self,
        active_root: &str,
        event_root: &str,
        event_generation: u64,
    ) -> ResyncAction {
        let specific_root = event_root == active_root;
        if let Some(current_gen) = self.current_generation
            && specific_root
            && event_generation > 0
        {
            if event_generation < current_gen {
                return ResyncAction::Ignore;
            }
            if event_generation != current_gen {
                return ResyncAction::ResumeReset;
            }
        }
        ResyncAction::Resume
    }

    /// Records the latest generation reported by a live `state` event.
    pub fn note_state_generation(&mut self, generation: u64) {
        self.current_generation = Some(generation);
    }

    /// Clears transient view/session state (screen, generation, cursor, batches, pending queues)
    /// while preserving per-repository replay caches.
    pub fn reset_active_session(&mut self) {
        self.screen = ScreenState::default();
        self.current_generation = None;
        self.current_cursor = 0;
        self.batched_output = None;
        self.pending_events.clear();
        self.input.clear();
    }

    /// Clears in-flight events and outbound input when hiding or disconnecting while keeping
    /// the current screen cursor and per-repository replay caches intact for incremental resume.
    pub fn detach_view(&mut self) {
        self.batched_output = None;
        self.pending_events.clear();
        self.input.clear();
    }

    /// Removes `root` from the replay cache and clears screen state if it displayed `root`.
    pub fn remove_repo(&mut self, root: &str) {
        self.repos.remove(root);
        if self.screen.root == root {
            self.screen = ScreenState::default();
        }
    }

    /// Updates the cached OSC title for `root` when a cache entry exists.
    pub fn set_title(&mut self, root: &str, title: &str) {
        if let Some(entry) = self.repos.get_mut(root) {
            let trimmed = title.trim();
            entry.title = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
    }

    /// Updates the cached `interacted` flag for `root` when a cache entry exists.
    pub fn set_interacted(&mut self, root: &str, interacted: bool) {
        if let Some(entry) = self.repos.get_mut(root) {
            entry.interacted = Some(interacted);
        }
    }

    /// Returns whether `root` has a cached `interacted == true` flag.
    #[must_use]
    pub fn is_interacted(&self, root: &str) -> bool {
        self.repos
            .get(root)
            .and_then(|entry| entry.interacted)
            .unwrap_or(false)
    }

    /// Reads a snapshot of the locally cached replay buffer and metadata for `root`.
    #[must_use]
    pub fn cached_state(&self, root: &str) -> Option<RepoCacheSnapshot> {
        let entry = self.repos.get(root)?;
        Some(RepoCacheSnapshot {
            generation: entry.generation,
            cursor: entry.cursor,
            replay_buffer: entry.replay.read_string(),
            replay_bytes: entry.replay.len(),
            replay_complete: entry.replay_complete,
            interacted: entry.interacted,
            title: entry.title.clone(),
        })
    }

    /// Queues an event arriving while attach/restart is in flight, coalescing contiguous output
    /// chunks up to [`MAX_PENDING_OUTPUT_CHUNK_BYTES`] and deduplicating `resync` events.
    pub fn push_pending_event(&mut self, active_root: &str, event: StreamEvent) {
        if let StreamEvent::Output {
            ref root,
            generation,
            start_offset,
            cursor,
            ref data,
            ..
        } = event
            && let Some(StreamEvent::Output {
                root: last_root,
                generation: last_gen,
                start_offset: last_start,
                cursor: last_cursor,
                data: last_data,
                ..
            }) = self.pending_events.last_mut()
            && last_root == root
            && *last_gen == generation
            && *last_cursor == start_offset
            && cursor.saturating_sub(*last_start) <= MAX_PENDING_OUTPUT_CHUNK_BYTES as u64
        {
            *last_cursor = cursor;
            last_data.push_str(data);
            return;
        }

        if let StreamEvent::Resync {
            ref root,
            generation,
            ..
        } = event
            && let Some(existing_idx) = self
                .pending_events
                .iter()
                .position(|e| matches!(e, StreamEvent::Resync { .. }))
        {
            if let StreamEvent::Resync {
                root: existing_root,
                generation: existing_gen,
                ..
            } = &self.pending_events[existing_idx]
                && ((existing_root == "*" && root == active_root)
                    || (existing_root == root && generation > *existing_gen))
            {
                self.pending_events[existing_idx] = event;
            }
            return;
        }

        self.pending_events.push(event);
    }

    /// Drains and returns all queued pending events in arrival order.
    pub fn take_pending_events(&mut self) -> Vec<StreamEvent> {
        std::mem::take(&mut self.pending_events)
    }

    /// Discards all queued pending events.
    pub fn clear_pending_events(&mut self) {
        self.pending_events.clear();
    }

    /// Appends `data` to the bounded 4 MiB input queue; returns `false` if it would overflow.
    #[must_use]
    pub fn enqueue_input(&mut self, data: &str) -> bool {
        self.input.enqueue(data)
    }

    /// Extracts up to `INPUT_WINDOW` (or `1` when unordered) UTF-8-safe chunks of at most 64 KiB.
    pub fn drain_input_chunks(&mut self) -> Vec<InputChunk> {
        self.input.drain_chunks()
    }

    /// Marks an in-flight input chunk complete and advances the contiguous front of the window.
    pub fn ack_input_chunk(&mut self, ticket: u64) -> bool {
        self.input.ack(ticket)
    }

    /// Clears pending input bytes, in-flight window slots, stream identity, and sequence counter.
    pub fn clear_pending_input(&mut self) {
        self.input.clear();
    }

    /// Returns the active ordered input stream identifier, if any.
    #[must_use]
    pub fn input_stream(&self) -> Option<&str> {
        self.input.stream.as_deref()
    }

    /// Returns the number of queued outbound input bytes waiting to be dispatched.
    #[must_use]
    pub fn pending_input_bytes(&self) -> usize {
        self.input.pending.len()
    }

    /// Returns the number of in-flight input chunks currently occupying the sliding window.
    #[must_use]
    pub fn in_flight_input_count(&self) -> usize {
        self.input.window.len()
    }

    /// Returns whether any tracked repository has an interacted running terminal requiring keep-alive.
    #[must_use]
    pub fn keep_alive_active(&self) -> bool {
        !self.keep_alive_active_roots.is_empty()
    }

    /// Returns the opaque monotonic session identity token for `root` when it is running and
    /// matches `order_stream`, or `None` otherwise.
    #[must_use]
    pub fn keep_alive_input_session(&self, root: &str, order_stream: Option<&str>) -> Option<u64> {
        let session = self.keep_alive_sessions.get(root)?;
        if !session.running {
            return None;
        }
        if let Some(stream) = order_stream
            && session.stream.as_deref() != Some(stream)
        {
            return None;
        }
        Some(session.token)
    }

    /// Applies an inbound stream event to the keep-alive tracker and returns updated [`Self::keep_alive_active`].
    pub fn keep_alive_on_event(&mut self, event: &StreamEvent) -> bool {
        let (root, generation, peer_id) = match event {
            StreamEvent::Output {
                root,
                generation,
                peer_id,
                ..
            }
            | StreamEvent::State {
                root,
                generation,
                peer_id,
                ..
            }
            | StreamEvent::Closed {
                root,
                generation,
                peer_id,
            }
            | StreamEvent::Resync {
                root,
                generation,
                peer_id,
            } => (root.as_str(), *generation, peer_id.as_deref()),
        };

        if peer_id.is_some_and(|p| !p.is_empty()) || root.is_empty() || root == "*" {
            return self.keep_alive_active();
        }

        if let StreamEvent::State {
            status, interacted, ..
        } = event
        {
            self.apply_keep_alive_state(
                root,
                Some(generation),
                Some(*status),
                *interacted,
                false,
                None,
            );
            return self.keep_alive_active();
        }

        let known = self
            .keep_alive_sessions
            .get(root)
            .and_then(|session| session.generation);
        if matches!(event, StreamEvent::Closed { .. }) || known.is_some_and(|k| generation > k) {
            self.apply_keep_alive_state(
                root,
                Some(generation),
                Some(TerminalStatus::Exited),
                None,
                false,
                None,
            );
        }
        self.keep_alive_active()
    }

    /// Applies a completed `/terminal/input` RPC reply and returns updated [`Self::keep_alive_active`].
    pub fn keep_alive_on_input_success(&mut self, ack: &KeepAliveInputAck) -> bool {
        if ack.root.is_empty() || !ack.ok || ack.buffered {
            return self.keep_alive_active();
        }
        if self.keep_alive_sessions.contains_key(&ack.root)
            && self
                .keep_alive_input_session(&ack.root, ack.order_stream.as_deref())
                .is_none()
        {
            return self.keep_alive_active();
        }
        self.keep_alive_active_roots.insert(ack.root.clone());
        self.keep_alive_active()
    }

    /// Applies a completed `/terminal/close` or `null` `/terminal/resume` reply and returns updated active state.
    pub fn keep_alive_on_close_success(&mut self, root: &str) -> bool {
        if !root.is_empty() {
            self.apply_keep_alive_state(root, None, Some(TerminalStatus::Exited), None, false, None);
        }
        self.keep_alive_active()
    }

    /// Applies a completed `/terminal/attach`, `/terminal/resume`, or `/terminal/restart` reply
    /// and returns updated [`Self::keep_alive_active`].
    pub fn keep_alive_on_attach_success(&mut self, update: &KeepAliveAttachUpdate) -> bool {
        self.apply_keep_alive_state(
            &update.root,
            update.generation,
            update.status,
            update.interacted,
            update.restart,
            update.input_stream.as_deref(),
        );
        self.keep_alive_active()
    }

    /// Clears all tracked keep-alive roots and sessions (preserving monotonic session tokens).
    pub fn keep_alive_clear(&mut self) -> bool {
        self.keep_alive_active_roots.clear();
        self.keep_alive_sessions.clear();
        false
    }

    fn apply_keep_alive_state(
        &mut self,
        root: &str,
        generation: Option<u64>,
        status: Option<TerminalStatus>,
        interacted: Option<bool>,
        restart: bool,
        stream: Option<&str>,
    ) {
        if root.is_empty() || root == "*" {
            return;
        }
        let known = self.keep_alive_sessions.get(root).and_then(|s| s.generation);
        if let (Some(incoming), Some(prev)) = (generation, known)
            && incoming < prev
        {
            return;
        }
        let gen_changed = generation.is_some() && generation != known;
        let stream = stream.filter(|s| !s.is_empty());

        match status {
            Some(TerminalStatus::Running) => {
                let needs_new_identity = match self.keep_alive_sessions.get(root) {
                    None => true,
                    Some(session) => {
                        !session.running
                            || restart
                            || gen_changed
                            || stream.is_some_and(|s| session.stream.as_deref() != Some(s))
                    }
                };
                if needs_new_identity {
                    self.next_keep_alive_token = self.next_keep_alive_token.wrapping_add(1).max(1);
                    self.keep_alive_sessions.insert(
                        root.to_owned(),
                        KeepAliveSession {
                            token: self.next_keep_alive_token,
                            generation: generation.or(known),
                            running: true,
                            stream: stream.map(str::to_owned),
                        },
                    );
                }
                if interacted == Some(true) {
                    self.keep_alive_active_roots.insert(root.to_owned());
                } else if interacted == Some(false) || restart || (known.is_some() && gen_changed) {
                    self.keep_alive_active_roots.remove(root);
                }
            }
            Some(TerminalStatus::Exited) => {
                if generation.is_none() && known.is_none() {
                    self.keep_alive_sessions.remove(root);
                } else {
                    self.next_keep_alive_token = self.next_keep_alive_token.wrapping_add(1).max(1);
                    self.keep_alive_sessions.insert(
                        root.to_owned(),
                        KeepAliveSession {
                            token: self.next_keep_alive_token,
                            generation: generation.or(known),
                            running: false,
                            stream: None,
                        },
                    );
                }
                self.keep_alive_active_roots.remove(root);
            }
            None => {}
        }
    }

    fn set_cache_reset(
        &mut self,
        root: &str,
        generation: u64,
        cursor: u64,
        data: &str,
        interacted: Option<bool>,
        title: Option<String>,
    ) {
        self.repos.insert(
            root.to_owned(),
            RepoReplayState {
                generation,
                cursor,
                replay: ReplayRingBuffer::from_str(self.replay_capacity, data),
                replay_complete: true,
                interacted,
                title,
            },
        );
    }

    fn append_cache_chunk(&mut self, root: &str, generation: u64, cursor: u64, chunk: &str) {
        if let Some(entry) = self.repos.get_mut(root)
            && entry.generation == generation
        {
            entry.cursor = cursor;
            entry.replay_complete = true;
            entry.replay.push_str(chunk);
            return;
        }
        self.set_cache_reset(root, generation, cursor, chunk, None, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_overlap_resync_and_batch_flush_preserve_protocol_semantics() {
        let mut engine = TerminalClientEngine::with_limits(16, 1024, 64, 4);

        let first = engine.apply_attach_response(AttachApplyInput {
            root: "/repo/a".into(),
            input_stream: Some("s1".into()),
            generation: 1,
            status: TerminalStatus::Running,
            interacted: Some(false),
            reset: true,
            start_offset: 0,
            cursor: 5,
            data: "hello".into(),
            is_restart: false,
            use_cached_cursor: false,
        });
        assert!(first.reset);
        assert_eq!(first.write, "hello");
        assert_eq!(first.title.as_deref(), Some(""));
        assert!(!first.interacted);
        assert!(first.reset_input);

        engine.set_title("/repo/a", "  build  ");
        assert_eq!(
            engine.cached_state("/repo/a").and_then(|c| c.title),
            Some("build".into())
        );

        // Contiguous + duplicate + UTF-8 overlap output batching within one frame.
        let r1 = engine.ingest_output("/repo/a", 1, 5, 11, " world");
        assert_eq!(r1.action, OutputIngestAction::Buffered);
        let dup = engine.ingest_output("/repo/a", 1, 5, 11, " world");
        assert_eq!(dup.action, OutputIngestAction::Ignored);
        let overlap = engine.ingest_output("/repo/a", 1, 8, 17, "rld世界");
        assert_eq!(overlap.action, OutputIngestAction::Buffered);
        let flushed = engine.flush_output_batch().expect("coalesced batch");
        assert_eq!(flushed.data, " world世界");
        assert_eq!(flushed.cursor, 17);

        // Ring buffer capacity 16 trimmed "hello world世界" (17 bytes) -> drops 'h' (1 byte).
        let cached = engine.cached_state("/repo/a").expect("cached state");
        assert_eq!(cached.replay_bytes, 16);
        assert_eq!(cached.replay_buffer, "ello world世界");
        assert_eq!(cached.cursor, 17);

        // Gap triggers flush (empty) + Reattach.
        let gap = engine.ingest_output("/repo/a", 1, 25, 30, "later");
        assert_eq!(gap.action, OutputIngestAction::Reattach);

        // Higher generation triggers ReattachReset.
        let newer = engine.ingest_output("/repo/a", 2, 0, 2, "$ ");
        assert_eq!(newer.action, OutputIngestAction::ReattachReset);

        // Resync evaluation.
        assert_eq!(engine.evaluate_resync("/repo/a", "/repo/a", 1), ResyncAction::Resume);
        assert_eq!(
            engine.evaluate_resync("/repo/a", "/repo/a", 2),
            ResyncAction::ResumeReset
        );
        assert_eq!(engine.evaluate_resync("/repo/a", "*", 0), ResyncAction::Resume);

        // Same-screen incremental resume with overlap keeps title and does not reset screen.
        let cursor = engine
            .prepare_attach("/repo/a", AttachCursorPolicy::ReuseCached)
            .expect("cached cursor");
        assert_eq!(cursor, AttachCursor { generation: 1, cursor: 17 });
        let resumed = engine.apply_attach_response(AttachApplyInput {
            root: "/repo/a".into(),
            input_stream: Some("s1".into()),
            generation: 1,
            status: TerminalStatus::Running,
            interacted: None,
            reset: false,
            start_offset: 14,
            cursor: 19,
            data: "界\n!".into(),
            is_restart: false,
            use_cached_cursor: true,
        });
        assert!(!resumed.reset);
        assert_eq!(resumed.write, "\n!");
        assert_eq!(resumed.title, None);
        assert!(!resumed.reset_input);

        // After reset_active_session (simulated remount), cached replay + delta restores screen and title.
        engine.reset_active_session();
        let remount = engine.apply_attach_response(AttachApplyInput {
            root: "/repo/a".into(),
            input_stream: Some("s2".into()),
            generation: 1,
            status: TerminalStatus::Running,
            interacted: None,
            reset: false,
            start_offset: 19,
            cursor: 21,
            data: "ok".into(),
            is_restart: false,
            use_cached_cursor: true,
        });
        assert!(remount.reset);
        assert!(remount.write.ends_with("世界\n!ok"));
        assert_eq!(remount.title.as_deref(), Some("build"));
        assert!(remount.reset_input);
    }

    #[test]
    fn input_queue_enforces_4mib_cap_64kib_utf8_chunking_and_ordered_sliding_window() {
        let mut engine = TerminalClientEngine::new();

        // Ordered stream uses INPUT_WINDOW = 4.
        let _ = engine.apply_attach_response(AttachApplyInput {
            root: "/repo/in".into(),
            input_stream: Some("stream-1".into()),
            generation: 1,
            status: TerminalStatus::Running,
            interacted: Some(false),
            reset: true,
            start_offset: 0,
            cursor: 0,
            data: String::new(),
            is_restart: false,
            use_cached_cursor: false,
        });

        // Split on UTF-8 boundary right before 64 KiB.
        let prefix = "x".repeat(INPUT_CHUNK_BYTES - 2);
        let payload = format!("{prefix}中🚀");
        assert!(engine.enqueue_input(&payload));
        let chunks = engine.drain_input_chunks();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].data.len(), INPUT_CHUNK_BYTES - 2);
        assert_eq!(chunks[0].stream.as_deref(), Some("stream-1"));
        assert_eq!(chunks[0].seq, Some(0));
        assert_eq!(chunks[1].data, "中🚀");
        assert_eq!(chunks[1].seq, Some(1));
        assert_eq!(engine.in_flight_input_count(), 2);

        // Fill remaining 2 slots + 1 queued chunk.
        assert!(engine.enqueue_input(&"a".repeat(INPUT_CHUNK_BYTES)));
        assert!(engine.enqueue_input(&"b".repeat(INPUT_CHUNK_BYTES)));
        assert!(engine.enqueue_input("tail"));
        let more = engine.drain_input_chunks();
        assert_eq!(more.len(), 2);
        assert_eq!(more[0].seq, Some(2));
        assert_eq!(more[1].seq, Some(3));
        assert_eq!(engine.in_flight_input_count(), INPUT_WINDOW);
        assert_eq!(engine.pending_input_bytes(), 4);
        assert!(engine.drain_input_chunks().is_empty());

        // Out-of-order ack of slot 1 does NOT slide the window until slot 0 finishes.
        assert!(engine.ack_input_chunk(chunks[1].ticket));
        assert_eq!(engine.in_flight_input_count(), INPUT_WINDOW);
        assert!(engine.drain_input_chunks().is_empty());

        // Acking slot 0 pops both slot 0 and slot 1 contiguously, freeing 2 window slots.
        assert!(engine.ack_input_chunk(chunks[0].ticket));
        assert_eq!(engine.in_flight_input_count(), 2);
        let tail_chunks = engine.drain_input_chunks();
        assert_eq!(tail_chunks.len(), 1);
        assert_eq!(tail_chunks[0].data, "tail");
        assert_eq!(tail_chunks[0].seq, Some(4));

        // 4 MiB queue cap rejects overflow without corrupting existing bytes.
        engine.clear_pending_input();
        let full = "z".repeat(MAX_PENDING_INPUT_BYTES);
        assert!(engine.enqueue_input(&full));
        assert!(!engine.enqueue_input("1"));
        assert_eq!(engine.pending_input_bytes(), MAX_PENDING_INPUT_BYTES);
    }
}
