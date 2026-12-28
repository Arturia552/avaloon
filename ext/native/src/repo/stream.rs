//! Pure in-memory chat text streaming engine, coalescing throttler, and incremental
//! JSON `Decision.message` extractor.

use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

/// Coalescing interval for outbound chat text deltas (within the 33-50ms target window).
pub(crate) const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(40);

/// Real-time chat streaming event broadcast on [`crate::State::stream_events`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum StreamEvent {
    #[serde(rename_all = "camelCase")]
    Delta {
        root: String,
        requirement: String,
        analysis: String,
        seq: u64,
        delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Reset {
        root: String,
        requirement: String,
        analysis: String,
        seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Done {
        root: String,
        requirement: String,
        analysis: String,
        seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Clear {
        root: String,
        requirement: String,
        analysis: String,
        seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_id: Option<String>,
    },
}

#[allow(dead_code)]
impl StreamEvent {
    /// Repository root associated with this stream event.
    #[must_use]
    pub fn root(&self) -> &str {
        match self {
            Self::Delta { root, .. }
            | Self::Reset { root, .. }
            | Self::Done { root, .. }
            | Self::Clear { root, .. } => root,
        }
    }

    /// Session ID associated with this stream event.
    #[must_use]
    pub fn requirement(&self) -> &str {
        match self {
            Self::Delta { requirement, .. }
            | Self::Reset { requirement, .. }
            | Self::Done { requirement, .. }
            | Self::Clear { requirement, .. } => requirement,
        }
    }

    /// Analysis token associated with this stream event.
    #[must_use]
    pub fn analysis(&self) -> &str {
        match self {
            Self::Delta { analysis, .. }
            | Self::Reset { analysis, .. }
            | Self::Done { analysis, .. }
            | Self::Clear { analysis, .. } => analysis,
        }
    }

    /// Monotonic sequence number within `(requirement, analysis)`.
    #[must_use]
    pub fn seq(&self) -> u64 {
        match self {
            Self::Delta { seq, .. }
            | Self::Reset { seq, .. }
            | Self::Done { seq, .. }
            | Self::Clear { seq, .. } => *seq,
        }
    }

    /// Source peer PC ID when forwarded across federation.
    #[must_use]
    pub fn peer_id(&self) -> Option<&str> {
        match self {
            Self::Delta { peer_id, .. }
            | Self::Reset { peer_id, .. }
            | Self::Done { peer_id, .. }
            | Self::Clear { peer_id, .. } => peer_id.as_deref(),
        }
    }

    /// Returns a copy with `peer_id` replaced.
    #[must_use]
    pub fn with_peer_id(mut self, next_peer_id: Option<String>) -> Self {
        match &mut self {
            Self::Delta { peer_id, .. }
            | Self::Reset { peer_id, .. }
            | Self::Done { peer_id, .. }
            | Self::Clear { peer_id, .. } => *peer_id = next_peer_id,
        }
        self
    }

    /// Synthetic wildcard `clear` event emitted when a broadcast subscriber lags.
    #[must_use]
    pub fn lag_clear() -> Self {
        Self::Clear {
            root: "*".into(),
            requirement: "*".into(),
            analysis: String::new(),
            seq: 0,
            peer_id: None,
        }
    }
}

/// Read-only in-memory snapshot attached to `/snapshot` for active streaming resumption.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveStreamSnapshot {
    pub analysis: String,
    pub seq: u64,
    pub text: String,
}

struct StreamEntry {
    root: String,
    analysis: String,
    seq: u64,
    published_text: String,
    pending_delta: String,
    last_emitted_at: Option<Instant>,
    flush_scheduled: bool,
}

impl StreamEntry {
    fn new(root: &str, analysis: &str) -> Self {
        Self {
            root: root.to_owned(),
            analysis: analysis.to_owned(),
            seq: 0,
            published_text: String::new(),
            pending_delta: String::new(),
            last_emitted_at: None,
            flush_scheduled: false,
        }
    }
}

enum FlushOutcome {
    Done,
    Reschedule(Instant),
}

struct LiveStreamsInner {
    events: broadcast::Sender<StreamEvent>,
    interval: Duration,
    entries: Mutex<HashMap<String, StreamEntry>>,
}

impl LiveStreamsInner {
    fn emit_pending_delta(&self, requirement: &str, entry: &mut StreamEntry, now: Instant) {
        if entry.pending_delta.is_empty() {
            return;
        }
        let delta = std::mem::take(&mut entry.pending_delta);
        entry.published_text.push_str(&delta);
        entry.seq += 1;
        entry.last_emitted_at = Some(now);
        let _ = self.events.send(StreamEvent::Delta {
            root: entry.root.clone(),
            requirement: requirement.to_owned(),
            analysis: entry.analysis.clone(),
            seq: entry.seq,
            delta,
            peer_id: None,
        });
    }

    fn try_flush_scheduled(&self, requirement: &str, analysis: &str) -> FlushOutcome {
        let mut entries = self.entries.lock().expect("live streams lock poisoned");
        let Some(entry) = entries.get_mut(requirement) else {
            return FlushOutcome::Done;
        };
        if entry.analysis != analysis {
            return FlushOutcome::Done;
        }
        if entry.pending_delta.is_empty() {
            entry.flush_scheduled = false;
            return FlushOutcome::Done;
        }
        let now = Instant::now();
        if let Some(last) = entry.last_emitted_at {
            let target = last + self.interval;
            if now < target {
                return FlushOutcome::Reschedule(target);
            }
        }
        self.emit_pending_delta(requirement, entry, now);
        entry.flush_scheduled = false;
        FlushOutcome::Done
    }
}

/// Process-local in-memory registry of active live chat streams with 40ms delta coalescing.
#[derive(Clone)]
pub struct LiveStreams {
    inner: Arc<LiveStreamsInner>,
}

impl LiveStreams {
    /// Creates a new live stream registry backed by `events` using the default 40ms window.
    #[must_use]
    pub fn new(events: broadcast::Sender<StreamEvent>) -> Self {
        Self::with_interval(events, STREAM_FLUSH_INTERVAL)
    }

    /// Creates a new live stream registry with a custom coalescing interval.
    #[must_use]
    pub fn with_interval(events: broadcast::Sender<StreamEvent>, interval: Duration) -> Self {
        Self {
            inner: Arc::new(LiveStreamsInner {
                events,
                interval,
                entries: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Appends a UTF-8 delta chunk, emitting immediately if the throttle window has elapsed
    /// or coalescing and scheduling a single delayed flush otherwise.
    pub fn push_delta(&self, root: &str, requirement: &str, analysis: &str, delta: &str) {
        if delta.is_empty() || requirement.is_empty() || analysis.is_empty() {
            return;
        }
        let schedule = {
            let mut entries = self
                .inner
                .entries
                .lock()
                .expect("live streams lock poisoned");
            if entries
                .get(requirement)
                .is_some_and(|existing| existing.analysis != analysis)
                && let Some(mut old) = entries.remove(requirement)
                && old.seq > 0
            {
                old.seq += 1;
                let _ = self.inner.events.send(StreamEvent::Clear {
                    root: old.root,
                    requirement: requirement.to_owned(),
                    analysis: old.analysis,
                    seq: old.seq,
                    peer_id: None,
                });
            }
            let entry = entries
                .entry(requirement.to_owned())
                .or_insert_with(|| StreamEntry::new(root, analysis));
            entry.root.clear();
            entry.root.push_str(root);
            entry.pending_delta.push_str(delta);

            let now = Instant::now();
            let ready = entry
                .last_emitted_at
                .is_none_or(|last| now.saturating_duration_since(last) >= self.inner.interval);
            if ready {
                self.inner.emit_pending_delta(requirement, entry, now);
                None
            } else if !entry.flush_scheduled {
                let deadline = entry
                    .last_emitted_at
                    .expect("last_emitted_at present when throttled")
                    + self.inner.interval;
                let runtime = tokio::runtime::Handle::try_current()
                    .ok()
                    .or_else(|| crate::process::runtime().ok());
                if let Some(handle) = runtime {
                    entry.flush_scheduled = true;
                    Some((handle, deadline))
                } else {
                    self.inner.emit_pending_delta(requirement, entry, now);
                    None
                }
            } else {
                None
            }
        };

        if let Some((handle, mut deadline)) = schedule {
            let weak = Arc::downgrade(&self.inner);
            let req = requirement.to_owned();
            let ana = analysis.to_owned();
            handle.spawn(async move {
                loop {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    match inner.try_flush_scheduled(&req, &ana) {
                        FlushOutcome::Done => return,
                        FlushOutcome::Reschedule(next_deadline) => deadline = next_deadline,
                    }
                }
            });
        }
    }

    /// Discards buffered deltas and clears published text for `(requirement, analysis)`.
    pub fn reset(&self, root: &str, requirement: &str, analysis: &str) {
        let mut entries = self
            .inner
            .entries
            .lock()
            .expect("live streams lock poisoned");
        let Some(entry) = entries.get_mut(requirement) else {
            return;
        };
        if entry.analysis != analysis {
            return;
        }
        entry.pending_delta.clear();
        entry.last_emitted_at = None;
        if !entry.published_text.is_empty() {
            entry.published_text.clear();
            entry.seq += 1;
            let _ = self.inner.events.send(StreamEvent::Reset {
                root: root.to_owned(),
                requirement: requirement.to_owned(),
                analysis: entry.analysis.clone(),
                seq: entry.seq,
                peer_id: None,
            });
        }
    }

    /// Flushes any pending delta, emits `Done(message_id)`, and removes the active draft.
    pub fn done(&self, root: &str, requirement: &str, analysis: &str, message_id: Option<i64>) {
        let mut entries = self
            .inner
            .entries
            .lock()
            .expect("live streams lock poisoned");
        if !entries
            .get(requirement)
            .is_some_and(|entry| entry.analysis == analysis)
        {
            return;
        }
        let mut entry = entries
            .remove(requirement)
            .expect("entry existence verified");
        if !entry.pending_delta.is_empty() {
            self.inner
                .emit_pending_delta(requirement, &mut entry, Instant::now());
        }
        if entry.seq > 0 {
            entry.seq += 1;
            let _ = self.inner.events.send(StreamEvent::Done {
                root: root.to_owned(),
                requirement: requirement.to_owned(),
                analysis: entry.analysis,
                seq: entry.seq,
                message_id,
                peer_id: None,
            });
        }
    }

    /// Discards any pending delta, removes the active draft for `(requirement, analysis)`,
    /// and emits `Clear` if any event had already been published.
    pub fn clear(&self, root: &str, requirement: &str, analysis: &str) {
        let mut entries = self
            .inner
            .entries
            .lock()
            .expect("live streams lock poisoned");
        if !entries
            .get(requirement)
            .is_some_and(|entry| entry.analysis == analysis)
        {
            return;
        }
        let mut entry = entries
            .remove(requirement)
            .expect("entry existence verified");
        entry.pending_delta.clear();
        if entry.seq > 0 {
            entry.seq += 1;
            let _ = self.inner.events.send(StreamEvent::Clear {
                root: root.to_owned(),
                requirement: requirement.to_owned(),
                analysis: entry.analysis,
                seq: entry.seq,
                peer_id: None,
            });
        }
    }

    /// Clears any active draft for `requirement` regardless of its `analysis` token.
    pub fn clear_requirement(&self, requirement: &str) {
        let mut entries = self
            .inner
            .entries
            .lock()
            .expect("live streams lock poisoned");
        let Some(mut entry) = entries.remove(requirement) else {
            return;
        };
        entry.pending_delta.clear();
        if entry.seq > 0 {
            entry.seq += 1;
            let _ = self.inner.events.send(StreamEvent::Clear {
                root: entry.root,
                requirement: requirement.to_owned(),
                analysis: entry.analysis,
                seq: entry.seq,
                peer_id: None,
            });
        }
    }

    /// Returns the last broadcast text and matching `seq` when an active non-empty draft exists.
    #[must_use]
    pub fn snapshot(&self, requirement: &str, analysis: &str) -> Option<LiveStreamSnapshot> {
        let entries = self
            .inner
            .entries
            .lock()
            .expect("live streams lock poisoned");
        let entry = entries.get(requirement)?;
        if entry.analysis != analysis || entry.seq == 0 || entry.published_text.is_empty() {
            return None;
        }
        Some(LiveStreamSnapshot {
            analysis: entry.analysis.clone(),
            seq: entry.seq,
            text: entry.published_text.clone(),
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EscapeState {
    #[default]
    None,
    Backslash,
    UnicodeHex {
        buf: [u8; 4],
        len: u8,
    },
}

#[derive(Debug, Default)]
struct JsonStringDecoder {
    escape: EscapeState,
    pending_high_surrogate: Option<u16>,
}

enum DecodeStep {
    Continue,
    End,
    Invalid,
}

fn hex_nibble(ch: char) -> Option<u8> {
    match ch {
        '0'..='9' => Some(ch as u8 - b'0'),
        'a'..='f' => Some(ch as u8 - b'a' + 10),
        'A'..='F' => Some(ch as u8 - b'A' + 10),
        _ => None,
    }
}

impl JsonStringDecoder {
    fn reset(&mut self) {
        self.escape = EscapeState::None;
        self.pending_high_surrogate = None;
    }

    fn flush_surrogate(&mut self, out: &mut impl FnMut(char)) {
        if self.pending_high_surrogate.take().is_some() {
            out(char::REPLACEMENT_CHARACTER);
        }
    }

    fn feed(&mut self, ch: char, out: &mut impl FnMut(char)) -> DecodeStep {
        match self.escape {
            EscapeState::None => match ch {
                '"' => {
                    self.flush_surrogate(out);
                    DecodeStep::End
                }
                '\\' => {
                    self.escape = EscapeState::Backslash;
                    DecodeStep::Continue
                }
                c if c < '\u{0020}' => {
                    self.flush_surrogate(out);
                    DecodeStep::Invalid
                }
                c => {
                    self.flush_surrogate(out);
                    out(c);
                    DecodeStep::Continue
                }
            },
            EscapeState::Backslash => match ch {
                'u' => {
                    self.escape = EscapeState::UnicodeHex {
                        buf: [0; 4],
                        len: 0,
                    };
                    DecodeStep::Continue
                }
                '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => {
                    self.escape = EscapeState::None;
                    self.flush_surrogate(out);
                    let decoded = match ch {
                        '"' => '"',
                        '\\' => '\\',
                        '/' => '/',
                        'b' => '\u{0008}',
                        'f' => '\u{000C}',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        _ => unreachable!(),
                    };
                    out(decoded);
                    DecodeStep::Continue
                }
                _ => {
                    self.escape = EscapeState::None;
                    self.flush_surrogate(out);
                    DecodeStep::Invalid
                }
            },
            EscapeState::UnicodeHex { mut buf, mut len } => {
                let Some(nibble) = hex_nibble(ch) else {
                    self.escape = EscapeState::None;
                    self.flush_surrogate(out);
                    return DecodeStep::Invalid;
                };
                buf[usize::from(len)] = nibble;
                len += 1;
                if len < 4 {
                    self.escape = EscapeState::UnicodeHex { buf, len };
                    return DecodeStep::Continue;
                }
                self.escape = EscapeState::None;
                let unit = (u16::from(buf[0]) << 12)
                    | (u16::from(buf[1]) << 8)
                    | (u16::from(buf[2]) << 4)
                    | u16::from(buf[3]);
                if (0xD800..=0xDBFF).contains(&unit) {
                    self.flush_surrogate(out);
                    self.pending_high_surrogate = Some(unit);
                } else if (0xDC00..=0xDFFF).contains(&unit) {
                    if let Some(hi) = self.pending_high_surrogate.take() {
                        let code_point =
                            0x10000 + (((u32::from(hi) - 0xD800) << 10) | (u32::from(unit) - 0xDC00));
                        out(char::from_u32(code_point).unwrap_or(char::REPLACEMENT_CHARACTER));
                    } else {
                        out(char::REPLACEMENT_CHARACTER);
                    }
                } else {
                    self.flush_surrogate(out);
                    out(char::from_u32(u32::from(unit)).unwrap_or(char::REPLACEMENT_CHARACTER));
                }
                DecodeStep::Continue
            }
        }
    }
}

const MAX_KEY_BYTES: usize = 32;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ExtractorState {
    #[default]
    BeforeRoot,
    FenceBackticks(u8),
    FenceHeader,
    RootExpectKeyOrEnd,
    RootKey,
    RootExpectColon,
    RootExpectValue {
        is_message: bool,
    },
    MessageString,
    SkipValue {
        depth: usize,
        in_string: bool,
        escaped: bool,
    },
    RootExpectCommaOrEnd,
    Done,
    Invalid,
}

/// Incremental parser extracting only the top-level `"message"` string from a streamed JSON object.
///
/// Tolerates an optional outer Markdown code fence (` ```json ... ``` `), handles arbitrary chunk
/// splits across JSON escapes and UTF-16 surrogate pairs, and ignores `"message"` keys inside
/// nested objects or arrays.
#[derive(Debug, Default)]
pub struct DecisionMessageExtractor {
    state: ExtractorState,
    saw_fence: bool,
    key_buf: String,
    key_overflow: bool,
    current_key_is_message: bool,
    decoder: JsonStringDecoder,
}

impl DecisionMessageExtractor {
    /// Creates a fresh extractor positioned before the root JSON object.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets the extractor to its initial state for a retry or new turn.
    pub fn reset(&mut self) {
        self.state = ExtractorState::BeforeRoot;
        self.saw_fence = false;
        self.key_buf.clear();
        self.key_overflow = false;
        self.current_key_is_message = false;
        self.decoder.reset();
    }

    /// Feeds the next UTF-8 JSON chunk and returns any newly decoded text from top-level `"message"`.
    pub fn push(&mut self, chunk: &str) -> String {
        let mut out = String::new();
        for ch in chunk.chars() {
            match self.state {
                ExtractorState::Done | ExtractorState::Invalid => break,
                ExtractorState::BeforeRoot => match ch {
                    '\u{FEFF}' | ' ' | '\t' | '\r' | '\n' => {}
                    '{' => self.state = ExtractorState::RootExpectKeyOrEnd,
                    '`' if !self.saw_fence => self.state = ExtractorState::FenceBackticks(1),
                    _ => self.state = ExtractorState::Invalid,
                },
                ExtractorState::FenceBackticks(count) => match ch {
                    '`' if count < 2 => self.state = ExtractorState::FenceBackticks(count + 1),
                    '`' => {
                        self.saw_fence = true;
                        self.state = ExtractorState::FenceHeader;
                    }
                    _ => self.state = ExtractorState::Invalid,
                },
                ExtractorState::FenceHeader => {
                    if ch == '\n' {
                        self.state = ExtractorState::BeforeRoot;
                    } else if !(ch.is_ascii_alphanumeric()
                        || matches!(ch, '_' | '-' | '+' | '.' | ' ' | '\t' | '\r'))
                    {
                        self.state = ExtractorState::Invalid;
                    }
                }
                ExtractorState::RootExpectKeyOrEnd => match ch {
                    ' ' | '\t' | '\r' | '\n' => {}
                    '"' => {
                        self.key_buf.clear();
                        self.key_overflow = false;
                        self.decoder.reset();
                        self.state = ExtractorState::RootKey;
                    }
                    '}' => self.state = ExtractorState::Done,
                    _ => self.state = ExtractorState::Invalid,
                },
                ExtractorState::RootKey => {
                    let key_buf = &mut self.key_buf;
                    let key_overflow = &mut self.key_overflow;
                    match self.decoder.feed(ch, &mut |decoded| {
                        if !*key_overflow {
                            if key_buf.len() + decoded.len_utf8() <= MAX_KEY_BYTES {
                                key_buf.push(decoded);
                            } else {
                                *key_overflow = true;
                            }
                        }
                    }) {
                        DecodeStep::Continue => {}
                        DecodeStep::End => {
                            self.current_key_is_message =
                                !self.key_overflow && self.key_buf == "message";
                            self.state = ExtractorState::RootExpectColon;
                        }
                        DecodeStep::Invalid => self.state = ExtractorState::Invalid,
                    }
                }
                ExtractorState::RootExpectColon => match ch {
                    ' ' | '\t' | '\r' | '\n' => {}
                    ':' => {
                        self.state = ExtractorState::RootExpectValue {
                            is_message: self.current_key_is_message,
                        };
                    }
                    _ => self.state = ExtractorState::Invalid,
                },
                ExtractorState::RootExpectValue { is_message } => match ch {
                    ' ' | '\t' | '\r' | '\n' => {}
                    '"' => {
                        if is_message {
                            self.decoder.reset();
                            self.state = ExtractorState::MessageString;
                        } else {
                            self.state = ExtractorState::SkipValue {
                                depth: 0,
                                in_string: true,
                                escaped: false,
                            };
                        }
                    }
                    '{' | '[' => {
                        self.state = ExtractorState::SkipValue {
                            depth: 1,
                            in_string: false,
                            escaped: false,
                        };
                    }
                    't' | 'f' | 'n' | '-' | '0'..='9' => {
                        self.state = ExtractorState::SkipValue {
                            depth: 0,
                            in_string: false,
                            escaped: false,
                        };
                    }
                    _ => self.state = ExtractorState::Invalid,
                },
                ExtractorState::MessageString => {
                    match self.decoder.feed(ch, &mut |decoded| out.push(decoded)) {
                        DecodeStep::Continue => {}
                        DecodeStep::End => self.state = ExtractorState::Done,
                        DecodeStep::Invalid => self.state = ExtractorState::Invalid,
                    }
                }
                ExtractorState::SkipValue {
                    mut depth,
                    mut in_string,
                    mut escaped,
                } => {
                    if in_string {
                        if escaped {
                            escaped = false;
                        } else if ch == '\\' {
                            escaped = true;
                        } else if ch == '"' {
                            in_string = false;
                            if depth == 0 {
                                self.state = ExtractorState::RootExpectCommaOrEnd;
                                continue;
                            }
                        }
                        self.state = ExtractorState::SkipValue {
                            depth,
                            in_string,
                            escaped,
                        };
                    } else if depth == 0 {
                        match ch {
                            ',' => self.state = ExtractorState::RootExpectKeyOrEnd,
                            '}' => self.state = ExtractorState::Done,
                            ' ' | '\t' | '\r' | '\n' => {
                                self.state = ExtractorState::RootExpectCommaOrEnd;
                            }
                            c if c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-') => {}
                            _ => self.state = ExtractorState::Invalid,
                        }
                    } else {
                        match ch {
                            '"' => {
                                in_string = true;
                                escaped = false;
                            }
                            '{' | '[' => depth += 1,
                            '}' | ']' => {
                                depth -= 1;
                                if depth == 0 {
                                    self.state = ExtractorState::RootExpectCommaOrEnd;
                                    continue;
                                }
                            }
                            _ => {}
                        }
                        self.state = ExtractorState::SkipValue {
                            depth,
                            in_string,
                            escaped,
                        };
                    }
                }
                ExtractorState::RootExpectCommaOrEnd => match ch {
                    ' ' | '\t' | '\r' | '\n' => {}
                    ',' => self.state = ExtractorState::RootExpectKeyOrEnd,
                    '}' => self.state = ExtractorState::Done,
                    _ => self.state = ExtractorState::Invalid,
                },
            }
        }
        out
    }
}
