//! Shared remote protocol (`workbench/1`) for Avalonz desktop gateway and mobile client.

pub mod auth;
pub mod canvas;
pub mod chunks;
pub mod crypto;
pub mod diff;
pub mod link;
pub mod pet;
mod pet_nsh;
pub mod search;
pub mod skills;
pub mod snapshot;
pub mod terminal;
pub mod update;
pub mod vector;
pub mod version;

pub use auth::{
    AuthMode, AuthOutcome, AuthPhase, AuthorizationState, PeerCaps, TransportCaps, intersect_caps,
    intersect_peer_caps, merge_cap_names, parse_combined_cap_names, parse_combined_caps,
};
pub use canvas::{
    CANVAS_CONTENT_ENCODING_DEFLATE_BASE64, CANVAS_CONTENT_ENCODING_PLAIN,
    CANVAS_MAX_ACTIVE_PER_SESSION, CANVAS_MAX_CONTENT_BYTES, CANVAS_MAX_VERSIONS_PER_CANVAS,
    CANVAS_MAX_WRITES_PER_TURN, CANVAS_POST_MESSAGE_MAX_BYTES, CANVAS_SANDBOX_CSP,
    CANVAS_SANDBOX_HOST, CANVAS_SANDBOX_ORIGIN, CHART_DOWNSAMPLE_THRESHOLD, CanvasAuthorKind,
    CanvasKind, CanvasTheme, ChartType, NormalizedChartSpec, NormalizedSankeyLink,
    PreparedChartSpec, SanitizedSvg, Utf16Range, WrappedHtmlSandbox, WrappedMermaidSandbox,
    canvas_render_cache_key, compress_canvas_content, decompress_canvas_content,
    find_utf16_matches, prepare_chart_spec, sanitize_svg, sha256_hex, wrap_html_sandbox,
    wrap_mermaid_sandbox,
};
pub use chunks::{
    Chunk, ChunkReceiver, OutboundScheduler, OutboundStream, PriorityClass, PriorityQueue,
    WireFrame, abort_message, binary_abort_payload, classify_binary_priority,
    classify_json_priority, encrypt_host_binary_frames, encrypt_host_binary_json_frames,
    encrypt_host_binary_rpc_frames, encrypt_host_frames, encrypt_host_text_frames,
    seal_client_binary_frames, seal_client_text_frames, split_chunks,
};
pub use crypto::{
    BinaryPayload, ClientChannel, ClientEstablished, ClientHandshake, HostChannel, HostOpening,
    MutualGrantPayload, PEER_INTRO_MAX_AGE_MS, PEER_INTRO_MAX_AGE_SECS, PeerIntroduction,
    RecordCipher, decode_binary_payload, encode_binary_json, encode_binary_rpc_request,
    encode_binary_rpc_response, sign_peer_introduction, sign_record_digest,
    verify_peer_introduction, verify_record_digest,
};
pub use ed25519_dalek::SigningKey;
pub use link::{
    DirectEndpointCandidate, MAX_DIRECT_ENDPOINTS, NotificationLink, PairLink, PairToken,
    PathSwitchFrame, RemoteLink, build_client_ws_url, build_direct_client_ws_url,
    build_direct_host_ws_url, build_host_ws_url, format_pair_token, format_remote_link,
    parse_pair_link, parse_pair_token, parse_remote_link, sort_direct_candidates,
    validate_direct_ws_url, validate_redeem_bundle, validate_relay_host, validate_relay_url,
};
pub use update::{
    ANDROID_APK_NAME, ANDROID_UPDATE_MANIFEST_URL, GITHUB_RELEASE_OWNER, GITHUB_RELEASE_REPO,
    MAX_RELEASE_REDIRECTS, ReleasePlatform, WINDOWS_INSTALLER_NAME, WINDOWS_UPDATE_MANIFEST_URL,
    parse_stable_version, validate_android_apk_url, validate_android_tag,
    validate_release_redirect_url, validate_windows_installer_url, validate_windows_tag,
};
pub use version::{ParseVersionError, SemVer, compare_versions, compare_versions_signum, parse_version};
pub use x25519_dalek::StaticSecret;

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use zeroize::Zeroizing;

/// Lifetime of a pairing invitation in seconds.
pub const PAIR_TTL_SECONDS: u64 = 300;
/// Maximum UTF-8 byte length of a relay WebSocket text envelope or binary frame.
pub const FRAME_BYTES: usize = 512 * 1024;
/// Response header advertising binary relay frame routing support on `/ws`.
pub const RELAY_BINARY_HEADER: &str = "x-workbench-binary";
/// Capability token advertising bidirectional binary frame framing.
pub const CAP_BINARY: &str = "bin";
/// Capability token advertising pre-encryption raw deflate compression.
pub const CAP_DEFLATE: &str = "deflate";
/// Capability token advertising encrypted session notice delivery and ack support.
pub const CAP_NOTICE: &str = "notice";
/// Capability token advertising adaptive multipath handover (`Direct WS` + `Relay WSS`).
pub const CAP_MULTIPATH: &str = "mp";
/// Capability token advertising three-tier priority frame multiplexing.
pub const CAP_MUX: &str = "mux";
/// Capability token advertising `workbench/2` multi-PC peer collaboration support.
pub const CAP_PEER_V2: &str = "pv2";
/// Plaintext tag for a binary RPC result record (`[1, id_len, id, payload]`).
pub const BINARY_RPC_TAG: u8 = 1;
/// Plaintext tag for a binary JSON record (`[2, flags, payload]`).
pub const BINARY_JSON_TAG: u8 = 2;
/// Plaintext tag for a binary chunk record (`[3, stream_16B, index_u16_le, total_u16_le, chunk]`).
pub const BINARY_CHUNK_TAG: u8 = 3;
/// Plaintext tag for a binary stream abort record (`[4, stream_16B]`).
pub const BINARY_ABORT_TAG: u8 = 4;
/// Plaintext tag for a binary RPC request record (`[5, id_len, id, meta_len_u16_le, meta_json, payload]`).
pub const BINARY_RPC_REQ_TAG: u8 = 5;
/// Flag bit in [`BINARY_JSON_TAG`] indicating raw deflate compression.
pub const BINARY_FLAG_DEFLATE: u8 = 1;
/// Prefix byte identifying a plain JSON object in text frames (`'{'`).
pub const TEXT_JSON_PREFIX: u8 = b'{';
/// Prefix byte identifying a raw-deflate-compressed JSON object in text frames.
pub const TEXT_DEFLATE_PREFIX: u8 = 0x02;
/// Minimum plaintext byte length before attempting raw deflate compression.
pub const DEFLATE_THRESHOLD: usize = 256;
/// Maximum plaintext size of an unchunked message and size of each chunk payload.
pub const CHUNK_BYTES: usize = 256 * 1024;
/// Maximum number of chunks in a single stream.
pub const MAX_CHUNKS: usize = 48;
/// Maximum assembled byte length of a chunked stream (12 MiB).
pub const STREAM_BYTES: usize = MAX_CHUNKS * CHUNK_BYTES;
/// Inactivity timeout for an incomplete chunked stream in seconds.
pub const CHUNK_TIMEOUT_SECS: u64 = 30;
/// Heartbeat ping interval in seconds.
pub const HEARTBEAT_SECS: u64 = 30;
/// Idle disconnect threshold in seconds.
pub const DISCONNECT_SECS: u64 = 45;

/// HKDF info label for client-to-host encryption key.
pub const HKDF_INFO_C2H: &[u8] = b"workbench/1/c2h";
/// HKDF info label for host-to-client encryption key.
pub const HKDF_INFO_H2C: &[u8] = b"workbench/1/h2c";
/// HKDF info label for the 4-byte SAS code input.
pub const HKDF_INFO_SAS: &[u8] = b"workbench/1/sas";

/// Generates `N` cryptographically secure random bytes from the OS CSPRNG.
///
/// # Errors
/// Returns an error if the OS random generator fails.
pub fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| anyhow::anyhow!("随机数生成失败"))?;
    Ok(bytes)
}

/// Generates a lowercase hexadecimal string of `byte_len` OS-random bytes.
///
/// # Errors
/// Returns an error if `byte_len` is outside `1..=1024` or the OS random generator fails.
pub fn random_hex(byte_len: usize) -> Result<String> {
    ensure!((1..=1024).contains(&byte_len), "无效的随机字节长度");
    let mut bytes = Zeroizing::new(vec![0u8; byte_len]);
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| anyhow::anyhow!("随机数生成失败"))?;
    Ok(hex::encode(&*bytes))
}

/// Decodes a fixed-length lowercase hexadecimal string into `N` raw bytes.
///
/// # Errors
/// Returns an error if `s` is not exactly `2 * N` lowercase hex characters.
pub fn decode_lower_hex<const N: usize>(s: &str) -> Result<[u8; N]> {
    ensure!(
        s.len() == 2 * N
            && s.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        "无效的协议字段"
    );
    let mut bytes = [0u8; N];
    hex::decode_to_slice(s, &mut bytes).map_err(|_| anyhow::anyhow!("无效的协议字段"))?;
    Ok(bytes)
}

/// Returns whether `id` is a valid PC or device identifier (`[A-Za-z0-9_-]{1,128}`).
#[must_use]
pub fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Returns whether `code` is a valid 6-character pairing short code (`[A-Z2-9]{6}`).
#[must_use]
pub fn valid_short_code(code: &str) -> bool {
    code.len() == 6
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || matches!(b, b'2'..=b'9'))
}

/// Encodes raw bytes using canonical standard base64 with `=` padding.
#[must_use]
pub fn base64_encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Decodes canonical standard base64, rejecting non-canonical padding or stray characters.
///
/// # Errors
/// Returns an error for invalid characters, non-canonical padding or nonzero trailing bits.
pub fn base64_decode_canonical(input: &str) -> Result<Vec<u8>> {
    STANDARD
        .decode(input)
        .map_err(|_| anyhow::anyhow!("无效的 base64 编码"))
}

/// Extracts a required string field from a JSON object.
///
/// # Errors
/// Returns an error if `key` is missing or is not a JSON string.
pub fn json_str_field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .with_context(|| format!("缺少字段 {key}"))
}

/// Computes the `workbench/1` domain-separated SHA-256 digest of `label` and `fields`.
#[must_use]
pub fn record_digest(label: &str, fields: &[&str]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"workbench/1\n");
    hash.update(label);
    for field in fields {
        hash.update(b"\n");
        hash.update(field);
    }
    hash.finalize().into()
}

/// Formats 4 HKDF SAS bytes into a zero-padded 6-digit verification code.
#[must_use]
pub fn verification_code(sas: [u8; 4]) -> String {
    format!("{:06}", u32::from_be_bytes(sas) % 1_000_000)
}

/// Compresses `plaintext` with raw deflate when `plaintext.len() >= DEFLATE_THRESHOLD`
/// and the compressed output is strictly smaller than `plaintext`.
///
/// # Errors
/// Returns an error if raw deflate encoding fails.
pub fn compress_raw_deflate(plaintext: &[u8]) -> Result<Option<Vec<u8>>> {
    if plaintext.len() < DEFLATE_THRESHOLD {
        return Ok(None);
    }
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(plaintext)
        .map_err(|_| anyhow!("压缩失败"))?;
    let compressed = encoder.finish().map_err(|_| anyhow!("压缩失败"))?;
    if compressed.len() < plaintext.len() {
        Ok(Some(compressed))
    } else {
        Ok(None)
    }
}

/// Decompresses raw deflate bytes, enforcing a strict output cap of `<= STREAM_BYTES` (12 MiB)
/// via [`Read::take`] to guard against compression bombs.
///
/// # Errors
/// Returns an error if the deflate stream is invalid or decompressed output exceeds [`STREAM_BYTES`].
pub fn decompress_raw_deflate(compressed: &[u8]) -> Result<Vec<u8>> {
    let decoder = DeflateDecoder::new(compressed);
    let mut limited = decoder.take((STREAM_BYTES as u64) + 1);
    let mut out = Vec::new();
    limited
        .read_to_end(&mut out)
        .map_err(|_| anyhow!("解压缩失败"))?;
    ensure!(out.len() <= STREAM_BYTES, "解压后数据超出限制");
    Ok(out)
}

/// Encodes a JSON object for text-frame transport, applying raw deflate with a `0x02` prefix
/// only when `caps.deflate` is enabled and compression strictly shrinks the wire payload.
///
/// # Errors
/// Returns an error if `value` is not a JSON object, serialization fails, or raw JSON exceeds [`STREAM_BYTES`].
pub fn encode_text_json(value: &Value, caps: TransportCaps) -> Result<Vec<u8>> {
    ensure!(value.is_object(), "业务消息格式或长度无效");
    let raw = serde_json::to_vec(value)?;
    ensure!(raw.len() <= STREAM_BYTES, "业务消息超过 12 MiB");
    if caps.deflate
        && let Some(compressed) = compress_raw_deflate(&raw)?
        && compressed.len() + 1 < raw.len()
    {
        let mut out = Vec::with_capacity(1 + compressed.len());
        out.push(TEXT_DEFLATE_PREFIX);
        out.extend_from_slice(&compressed);
        return Ok(out);
    }
    Ok(raw)
}

/// Decodes a text-frame JSON payload (`0x7b` plain JSON or `0x02` raw deflate when `caps.deflate` is enabled).
///
/// # Errors
/// Returns an error if the prefix is invalid, deflate is disabled, decompression exceeds [`STREAM_BYTES`],
/// or the decoded JSON is not an object.
pub fn decode_text_json(bytes: &[u8], caps: TransportCaps) -> Result<Value> {
    let message: Value = match bytes.first().copied() {
        Some(TEXT_JSON_PREFIX) => {
            ensure!(bytes.len() <= STREAM_BYTES, "业务消息超过 12 MiB");
            serde_json::from_slice(bytes)?
        }
        Some(TEXT_DEFLATE_PREFIX) => {
            ensure!(caps.deflate, "业务消息格式或长度无效");
            let plain = decompress_raw_deflate(&bytes[1..])?;
            ensure!(
                plain.first() == Some(&TEXT_JSON_PREFIX),
                "业务消息格式或长度无效"
            );
            serde_json::from_slice(&plain)?
        }
        _ => bail!("业务消息格式或长度无效"),
    };
    ensure!(message.is_object(), "业务消息格式或长度无效");
    Ok(message)
}

pub(crate) fn deserialize_null_default<'de, D, T>(
    deserializer: D,
) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Defines the NSH `DiffIndex` and `SkillCatalog` classes, `TextEngine` module, supporting
/// `JsObject`/`PropEnum` bridge types, and parity unit tests inside a native extension crate.
#[macro_export]
macro_rules! define_nsh_text_engine {
    ($registry:path) => {
        use ::nsh_core::prelude::{JsObject, PropEnum, class, module};
        use $crate::{
            diff, search as search_engine, skills as skill_engine, version as version_engine,
        };

        /// Side of a unified diff referenced by a line selection.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum DiffSide {
            /// Pre-change (left / `-` and context) lines.
            #[default]
            Old,
            /// Post-change (right / `+` and context) lines.
            New,
        }

        impl From<DiffSide> for diff::DiffSide {
            fn from(side: DiffSide) -> Self {
                match side {
                    DiffSide::Old => Self::Old,
                    DiffSide::New => Self::New,
                }
            }
        }

        impl From<diff::DiffSide> for DiffSide {
            fn from(side: diff::DiffSide) -> Self {
                match side {
                    diff::DiffSide::Old => Self::Old,
                    diff::DiffSide::New => Self::New,
                }
            }
        }

        /// Single-file diff row target resolved from a source line range for inline annotations.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct DiffAnnotationTarget {
            /// Side (`old` or `new`) of the diff containing the target row.
            pub side: DiffSide,
            /// Zero-based row index on `side`.
            pub line: usize,
        }

        impl From<diff::DiffAnnotationTarget> for DiffAnnotationTarget {
            fn from(target: diff::DiffAnnotationTarget) -> Self {
                Self {
                    side: target.side.into(),
                    line: target.line,
                }
            }
        }

        /// One-based inclusive source line span resolved from a single-file diff row range.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct DiffSourceLineSpan {
            /// One-based inclusive starting source line number.
            pub start_line: usize,
            /// One-based inclusive ending source line number.
            pub end_line: usize,
        }

        impl From<diff::DiffSourceLineSpan> for DiffSourceLineSpan {
            fn from(span: diff::DiffSourceLineSpan) -> Self {
                Self {
                    start_line: span.start_line,
                    end_line: span.end_line,
                }
            }
        }

        /// Per-file added/removed counts and optional binary marker parsed from a unified patch.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct DiffFileStat {
            /// Repository-relative file path resolved from git headers, renames, or deletions.
            pub path: String,
            /// Number of added lines in hunks for this file.
            pub added: usize,
            /// Number of removed lines in hunks for this file.
            pub removed: usize,
            /// Whether git marked this file as binary.
            #[prop(skip_none)]
            pub binary: Option<bool>,
        }

        impl From<diff::DiffFileStat> for DiffFileStat {
            fn from(stat: diff::DiffFileStat) -> Self {
                Self {
                    path: stat.path,
                    added: stat.added,
                    removed: stat.removed,
                    binary: stat.binary.then_some(true),
                }
            }
        }

        /// Hunk coordinates within a parsed [`DiffIndex`], matching `nsh/base` `DiffHunk`.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct DiffHunk {
            /// Zero-based file section index within the patch.
            pub file: usize,
            /// Zero-based starting index into the file's `old` line table.
            pub old_start: usize,
            /// Number of entries in the file's `old` line table covered by the hunk.
            pub old_lines: usize,
            /// Zero-based starting index into the file's `new` line table.
            pub new_start: usize,
            /// Number of entries in the file's `new` line table covered by the hunk.
            pub new_lines: usize,
        }

        impl From<DiffHunk> for diff::DiffHunk {
            fn from(hunk: DiffHunk) -> Self {
                let mut out = Self::default();
                out.file = hunk.file;
                out.old_start = hunk.old_start;
                out.old_lines = hunk.old_lines;
                out.new_start = hunk.new_start;
                out.new_lines = hunk.new_lines;
                out
            }
        }

        /// Global inclusive line-index selection on one side of a [`DiffIndex`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct DiffLineRange {
            /// Side (`old` or `new`) of the diff being selected.
            pub side: DiffSide,
            /// Zero-based inclusive start row across all files on `side`.
            pub start: usize,
            /// Zero-based inclusive end row across all files on `side`.
            pub end: usize,
        }

        impl From<DiffLineRange> for diff::DiffLineRange {
            fn from(range: DiffLineRange) -> Self {
                let mut out = Self::default();
                out.side = range.side.into();
                out.start = range.start;
                out.end = range.end;
                out
            }
        }

        /// Formatted markdown code reference ready for composer chips or review prompts.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CodeReference {
            /// Stable deduplication identifier for this reference.
            pub id: String,
            /// Primary repository-relative file path.
            pub path: String,
            /// Compact `path:Lstart-Lend` label (with `(+N)` when spanning multiple spans).
            pub label: String,
            /// Markdown text containing the label and safely fenced code block(s).
            pub text: String,
        }

        impl From<diff::CodeReference> for CodeReference {
            fn from(reference: diff::CodeReference) -> Self {
                Self {
                    id: reference.id,
                    path: reference.path,
                    label: reference.label,
                    text: reference.text,
                }
            }
        }

        /// Workflow sub-command metadata attached to a [`ChatSkill`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SkillWorkflow {
            /// Workflow name.
            pub name: String,
            /// Human-readable description.
            #[prop(default)]
            pub description: String,
            /// Whether this workflow is deprecated.
            #[prop(default)]
            pub deprecated: bool,
        }

        /// Skill catalog entry matching `shared/skills.ts` (`ChatSkill`).
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct ChatSkill {
            /// Canonical skill name referenced via `$name`.
            pub name: String,
            /// Short description displayed in picker and outgoing message chips.
            #[prop(default)]
            pub description: String,
            /// Optional sub-workflows exposed by the skill.
            #[prop(skip_none)]
            pub workflows: Option<Vec<SkillWorkflow>>,
        }

        /// A parsed `$skill` mention with UTF-16 code-unit offsets matching JS `String` indices.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SkillMention {
            /// Normalized skill name with trailing `.` and `:` stripped.
            pub name: String,
            /// Inclusive UTF-16 code-unit start offset of `$name`.
            pub start: usize,
            /// Exclusive UTF-16 code-unit end offset of `$name`.
            pub end: usize,
        }

        impl From<skill_engine::SkillMention> for SkillMention {
            fn from(mention: skill_engine::SkillMention) -> Self {
                Self {
                    name: mention.name,
                    start: mention.start,
                    end: mention.end,
                }
            }
        }

        /// Active `$query` token at a collapsed caret position, using UTF-16 code-unit offsets.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SkillCaretMatch {
            /// Inclusive UTF-16 code-unit start offset of the `$` prefix.
            pub start: usize,
            /// Exclusive UTF-16 code-unit end offset spanning trailing name characters after the caret.
            pub end: usize,
            /// Substring typed between `$` and the caret.
            pub query: String,
        }

        impl From<skill_engine::SkillCaretMatch> for SkillCaretMatch {
            fn from(matched: skill_engine::SkillCaretMatch) -> Self {
                Self {
                    start: matched.start,
                    end: matched.end,
                    query: matched.query,
                }
            }
        }

        /// Result of splitting leading known `$skill` tokens from a composer input.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct LeadingSkills {
            /// Unique known skills extracted from the leading prefix in order of first appearance.
            pub skills: Vec<ChatSkill>,
            /// Exact leading substring consumed from the original input.
            pub prefix: String,
            /// Remaining input body after `prefix`.
            pub body: String,
        }

        /// Single placeholder replacement produced by [`TextEngine::prepare_outgoing_skills`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct OutgoingSkillHit {
            /// Placeholder token embedded into `markdown`.
            pub token: String,
            /// Matched skill metadata.
            pub skill: ChatSkill,
            /// Inclusive UTF-16 code-unit start offset in the original message body.
            pub start: usize,
        }

        /// Markdown inline extension descriptor matching `nsh/base` `MarkdownExtension`.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct MarkdownExtension {
            /// Extension name (`"skill-mention"`).
            pub name: String,
            /// Regex pattern matching all generated placeholder tokens.
            pub pattern: String,
        }

        impl From<skill_engine::MarkdownExtension> for MarkdownExtension {
            fn from(extension: skill_engine::MarkdownExtension) -> Self {
                Self {
                    name: extension.name,
                    pattern: extension.pattern,
                }
            }
        }

        /// Outgoing message markdown with known `$skill` mentions replaced by collision-free tokens.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct PreparedOutgoingSkills {
            /// Rewritten markdown text containing placeholder tokens.
            pub markdown: String,
            /// Ordered placeholder entries in appearance order.
            pub tokens: Vec<OutgoingSkillHit>,
            /// Markdown extension patterns matching `tokens`.
            pub extensions: Vec<MarkdownExtension>,
        }

        /// Lightweight skill catalog entry accepted by [`SkillCatalog::new`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SkillCatalogEntry {
            /// Canonical skill name referenced via `$name`.
            pub name: String,
            /// Short description used for relevance ranking.
            #[prop(default)]
            pub description: String,
        }

        /// Index-based result of splitting leading known `$skill` tokens from a composer input.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct LeadingSkillIndices {
            /// Unique matched catalog indices in order of first appearance.
            pub indices: Vec<usize>,
            /// Exact leading substring consumed from the original input.
            pub prefix: String,
            /// Remaining input body after `prefix`.
            pub body: String,
        }

        impl From<skill_engine::LeadingSkillIndices> for LeadingSkillIndices {
            fn from(value: skill_engine::LeadingSkillIndices) -> Self {
                Self {
                    indices: value.indices,
                    prefix: value.prefix,
                    body: value.body,
                }
            }
        }

        /// Index-based placeholder replacement produced by [`SkillCatalog::prepare_outgoing_skills`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct OutgoingSkillIndexHit {
            /// Placeholder token embedded into `markdown`.
            pub token: String,
            /// Zero-based index into the original skill catalog array.
            pub skill_index: usize,
            /// Inclusive UTF-16 code-unit start offset in the original message body.
            pub start: usize,
        }

        impl From<skill_engine::OutgoingSkillIndexHit> for OutgoingSkillIndexHit {
            fn from(hit: skill_engine::OutgoingSkillIndexHit) -> Self {
                Self {
                    token: hit.token,
                    skill_index: hit.skill_index,
                    start: hit.start,
                }
            }
        }

        /// Outgoing message markdown paired with catalog indices instead of cloned metadata.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct PreparedOutgoingSkillIndices {
            /// Rewritten markdown text containing placeholder tokens.
            pub markdown: String,
            /// Ordered placeholder entries in appearance order.
            pub tokens: Vec<OutgoingSkillIndexHit>,
            /// Markdown extension patterns matching `tokens`.
            pub extensions: Vec<MarkdownExtension>,
        }

        impl From<skill_engine::PreparedOutgoingSkillIndices> for PreparedOutgoingSkillIndices {
            fn from(prepared: skill_engine::PreparedOutgoingSkillIndices) -> Self {
                Self {
                    markdown: prepared.markdown,
                    tokens: prepared
                        .tokens
                        .into_iter()
                        .map(OutgoingSkillIndexHit::from)
                        .collect(),
                    extensions: prepared
                        .extensions
                        .into_iter()
                        .map(MarkdownExtension::from)
                        .collect(),
                }
            }
        }

        /// Candidate review status slice passed to [`TextEngine::search_snapshot_sessions`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SnapshotCandidateReview {
            /// Candidate review status (`"running"`, `"succeeded"`, `"failed"`, etc.).
            #[prop(default)]
            pub status: String,
        }

        impl From<SnapshotCandidateReview> for search_engine::SnapshotCandidateReview {
            fn from(review: SnapshotCandidateReview) -> Self {
                let mut out = Self::default();
                out.status = review.status;
                out
            }
        }

        /// Requirement slice passed to [`TextEngine::search_snapshot_sessions`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SnapshotRequirement {
            /// Session / requirement identifier.
            pub id: String,
            /// Session goal text.
            #[prop(default)]
            pub goal: String,
            /// Session state string.
            #[prop(default)]
            pub state: String,
            /// Optional candidate review status object.
            #[prop(skip_none)]
            pub candidate_review: Option<SnapshotCandidateReview>,
        }

        impl From<SnapshotRequirement> for search_engine::SnapshotRequirement {
            fn from(req: SnapshotRequirement) -> Self {
                let mut out = Self::default();
                out.id = req.id;
                out.goal = req.goal;
                out.state = req.state;
                out.candidate_review = req.candidate_review.map(Into::into);
                out
            }
        }

        /// Message slice passed to [`TextEngine::search_snapshot_sessions`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SnapshotMessage {
            /// Owning requirement identifier.
            pub requirement: String,
            /// Message markdown content.
            #[prop(default)]
            pub content: String,
        }

        impl From<SnapshotMessage> for search_engine::SnapshotMessage {
            fn from(msg: SnapshotMessage) -> Self {
                let mut out = Self::default();
                out.requirement = msg.requirement;
                out.content = msg.content;
                out
            }
        }

        /// Repository root, branch, and snapshot slice passed to [`TextEngine::search_snapshot_sessions`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SnapshotSessionRepo {
            /// Repository root path.
            pub root: String,
            /// Current branch name associated with `root`.
            #[prop(default)]
            pub branch: String,
            /// Requirements in oldest-to-newest order.
            #[prop(default)]
            pub requirements: Vec<SnapshotRequirement>,
            /// Messages in oldest-to-newest order.
            #[prop(default)]
            pub messages: Vec<SnapshotMessage>,
        }

        impl From<SnapshotSessionRepo> for search_engine::SnapshotSessionRepo {
            fn from(repo: SnapshotSessionRepo) -> Self {
                let mut out = Self::default();
                out.root = repo.root;
                out.branch = repo.branch;
                out.requirements = repo.requirements.into_iter().map(Into::into).collect();
                out.messages = repo.messages.into_iter().map(Into::into).collect();
                out
            }
        }

        /// Ranked session search hit returned by [`TextEngine::search_snapshot_sessions`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SessionSearchHit {
            /// Repository root containing the matched session.
            pub root: String,
            /// Session / requirement identifier.
            pub id: String,
            /// Raw session state string.
            pub state: String,
            /// Trimmed session title (or `"未命名会话"` when blank).
            pub title: String,
            /// Matched snippet, status label, or `"暂无消息记录"`.
            pub subtitle: String,
            /// `0` when metadata alone covers all tokens, `1` when message history is needed.
            pub score: u32,
            /// Status priority group rank (`0..=3`).
            pub rank: u32,
            /// Monotonic traversal ordinal preserving deterministic tie-breaking.
            pub order: usize,
        }

        impl From<search_engine::SearchHit> for SessionSearchHit {
            fn from(hit: search_engine::SearchHit) -> Self {
                Self {
                    root: hit.root,
                    id: hit.id,
                    state: hit.state,
                    title: hit.title,
                    subtitle: hit.subtitle,
                    score: u32::from(hit.score),
                    rank: u32::from(hit.rank),
                    order: hit.order,
                }
            }
        }

        /// Cached unified git diff index supporting O(log files + selected lines) reference queries.
        #[class]
        pub struct DiffIndex {
            doc: diff::DiffDocument,
        }

        #[class]
        impl DiffIndex {
            /// Parses `patch` into a cacheable diff index, optionally overriding section paths.
            pub fn new(patch: String, paths: Option<Vec<String>>) -> Self {
                let doc = match paths {
                    Some(overrides) if !overrides.is_empty() => {
                        diff::DiffDocument::parse_with_paths(
                            patch,
                            overrides.iter().map(String::as_str),
                        )
                    }
                    _ => diff::DiffDocument::parse(patch),
                };
                Self { doc }
            }

            /// Returns per-file added, removed, and binary statistics across all named sections.
            pub fn stats(&self) -> Vec<DiffFileStat> {
                self.doc
                    .stats()
                    .files
                    .into_iter()
                    .map(DiffFileStat::from)
                    .collect()
            }

            /// Returns the number of indexed `diff --git` sections.
            #[getter]
            pub fn file_count(&self) -> usize {
                self.doc.file_count()
            }

            /// Returns the raw `diff --git` section matching `target_path`, or `null` if absent.
            pub fn file_diff(&self, target_path: String) -> Option<String> {
                self.doc.file_diff(&target_path).map(str::to_owned)
            }

            /// Builds a markdown code reference for `hunk` in O(hunk lines) time.
            pub fn hunk_code_reference(&self, hunk: DiffHunk) -> Option<CodeReference> {
                self.doc
                    .hunk_code_reference(hunk.into())
                    .map(CodeReference::from)
            }

            /// Builds a markdown code reference for a global line selection in O(log files + selected lines) time.
            pub fn line_code_reference(&self, range: DiffLineRange) -> Option<CodeReference> {
                self.doc
                    .line_code_reference(range.into())
                    .map(CodeReference::from)
            }

            /// Maps a one-based source line span to a zero-based row on a single-file diff.
            pub fn annotation_target(
                &self,
                start_line: i64,
                end_line: Option<i64>,
                side: Option<DiffSide>,
            ) -> Option<DiffAnnotationTarget> {
                let start = usize::try_from(start_line.max(1)).ok()?;
                let end = usize::try_from(end_line.unwrap_or(start_line).max(1))
                    .ok()?
                    .max(start);
                self.doc
                    .annotation_target(start, end, side.map(Into::into))
                    .map(DiffAnnotationTarget::from)
            }

            /// Maps a zero-based row range on `side` of a single-file diff back to source line numbers.
            pub fn source_range(
                &self,
                side: DiffSide,
                start: i64,
                end: i64,
            ) -> Option<DiffSourceLineSpan> {
                let lo = start.min(end).max(0);
                let hi = start.max(end);
                if hi < 0 {
                    return None;
                }
                let (Ok(lo), Ok(hi)) = (usize::try_from(lo), usize::try_from(hi)) else {
                    return None;
                };
                self.doc
                    .source_range(side.into(), lo, hi)
                    .map(DiffSourceLineSpan::from)
            }
        }

        /// Stateful pre-indexed skill catalog returning lightweight catalog indices across FFI.
        #[class]
        pub struct SkillCatalog {
            catalog: skill_engine::SkillCatalog,
        }

        #[class]
        impl SkillCatalog {
            /// Indexes `skills` once for repeated leading-prefix, filter, and outgoing queries.
            pub fn new(skills: Vec<SkillCatalogEntry>) -> Self {
                let catalog = skill_engine::SkillCatalog::from_owned_pairs(
                    skills
                        .into_iter()
                        .map(|entry| (entry.name, entry.description)),
                );
                Self { catalog }
            }

            /// Returns the number of indexed skills in this catalog.
            #[getter]
            pub fn size(&self) -> usize {
                self.catalog.len()
            }

            /// Splits consecutive leading known `$skill` tokens from `text`, returning catalog indices.
            pub fn split_leading_skills(&self, text: String) -> LeadingSkillIndices {
                LeadingSkillIndices::from(self.catalog.split_leading_skills(&text))
            }

            /// Filters and ranks catalog entries against `query`, returning matching catalog indices.
            pub fn filter_skills(&self, query: String) -> Vec<usize> {
                self.catalog.filter_skills(&query)
            }

            /// Rewrites known `$skill` mentions into collision-free tokens paired with catalog indices.
            pub fn prepare_outgoing_skills(
                &self,
                body: String,
            ) -> Option<PreparedOutgoingSkillIndices> {
                self.catalog
                    .prepare_outgoing_skills(&body)
                    .map(PreparedOutgoingSkillIndices::from)
            }
        }

        /// Native unified diff parser and `$skill` lexical engine backed by `workbench_protocol`.
        #[module]
        pub struct TextEngine;

        #[module]
        impl TextEngine {
            /// Parses per-file diff statistics from a unified git patch.
            pub fn parse_patch_stats(patch: String) -> Vec<DiffFileStat> {
                diff::parse_patch_stats(&patch)
                    .files
                    .into_iter()
                    .map(DiffFileStat::from)
                    .collect()
            }

            /// Extracts the raw `diff --git` section matching `target_path`, or `null` when absent.
            pub fn extract_file_diff(patch: String, target_path: String) -> Option<String> {
                diff::extract_file_diff(&patch, &target_path).map(str::to_owned)
            }

            /// Scans `text` for `$skill` mentions outside code blocks, inline code, and escapes.
            pub fn skill_mentions(text: String) -> Vec<SkillMention> {
                skill_engine::skill_mentions(&text)
                    .into_iter()
                    .map(SkillMention::from)
                    .collect()
            }

            /// Detects an active `$query` mention at a collapsed UTF-16 caret position `(start, end)`.
            pub fn skill_at_caret(text: String, start: i64, end: i64) -> Option<SkillCaretMatch> {
                let (Ok(start), Ok(end)) = (usize::try_from(start), usize::try_from(end)) else {
                    return None;
                };
                skill_engine::skill_at_caret(&text, start, end).map(SkillCaretMatch::from)
            }

            /// Splits consecutive leading known `$skill` tokens from `text`.
            pub fn split_leading_skills(text: String, catalog: Vec<ChatSkill>) -> LeadingSkills {
                let (indices, prefix_end) =
                    skill_engine::split_leading_skill_indices(&text, &catalog, |s| s.name.as_str());
                if indices.is_empty() {
                    return LeadingSkills {
                        skills: Vec::new(),
                        prefix: String::new(),
                        body: text,
                    };
                }
                let mut slots: Vec<Option<ChatSkill>> = catalog.into_iter().map(Some).collect();
                let skills = indices
                    .into_iter()
                    .filter_map(|idx| slots[idx].take())
                    .collect();
                let prefix = text[..prefix_end].to_owned();
                let body = text[prefix_end..].to_owned();
                LeadingSkills {
                    skills,
                    prefix,
                    body,
                }
            }

            /// Filters and ranks `catalog` against `query` using the 5-tier relevance hierarchy.
            pub fn filter_skills(catalog: Vec<ChatSkill>, query: String) -> Vec<ChatSkill> {
                let Some(indices) = skill_engine::filter_skill_indices(
                    &catalog,
                    &query,
                    |s| s.name.as_str(),
                    |s| s.description.as_str(),
                ) else {
                    return catalog;
                };
                if indices.is_empty() {
                    return Vec::new();
                }
                let mut slots: Vec<Option<ChatSkill>> = catalog.into_iter().map(Some).collect();
                indices
                    .into_iter()
                    .filter_map(|idx| slots[idx].take())
                    .collect()
            }

            /// Rewrites known `$skill` mentions in an outgoing message into collision-free tokens.
            pub fn prepare_outgoing_skills(
                body: String,
                skills: Vec<ChatSkill>,
            ) -> Option<PreparedOutgoingSkills> {
                let prepared =
                    skill_engine::prepare_outgoing_skill_indices(&body, &skills, |s| s.name.as_str())?;
                let tokens = prepared
                    .tokens
                    .into_iter()
                    .map(|hit| OutgoingSkillHit {
                        token: hit.token,
                        skill: skills[hit.skill_index].clone(),
                        start: hit.start,
                    })
                    .collect();
                let extensions = prepared
                    .extensions
                    .into_iter()
                    .map(MarkdownExtension::from)
                    .collect();
                Some(PreparedOutgoingSkills {
                    markdown: prepared.markdown,
                    tokens,
                    extensions,
                })
            }

            /// Searches ordered in-memory repository snapshots for matching sessions.
            pub fn search_snapshot_sessions(
                repos: Vec<SnapshotSessionRepo>,
                pc_name: String,
                tokens: Vec<String>,
                limit: i64,
            ) -> Vec<SessionSearchHit> {
                let repos: Vec<search_engine::SnapshotSessionRepo> =
                    repos.into_iter().map(Into::into).collect();
                let limit = usize::try_from(limit).unwrap_or(0);
                search_engine::search_snapshot_sessions(&repos, &pc_name, &tokens, limit)
                    .into_iter()
                    .map(SessionSearchHit::from)
                    .collect()
            }

            /// Compares two SemVer strings (`-1`, `0`, `1`), returning `null` if either is invalid.
            pub fn compare_versions(a: String, b: String) -> Option<i32> {
                version_engine::compare_versions_signum(&a, &b)
            }
        }

    };
}

/// Decodes a single unchunked text-frame payload, enforcing the [`CHUNK_BYTES`] unchunked limit
/// (except for `chunk` control messages) and supporting `0x02` raw deflate when `caps.deflate` is enabled.
///
/// # Errors
/// Returns an error if prefix, capability, size, decompression, or JSON object validation fails.
pub fn decode_text_json_frame(bytes: &[u8], caps: TransportCaps) -> Result<Value> {
    match bytes.first().copied() {
        Some(TEXT_DEFLATE_PREFIX) => {
            ensure!(
                caps.deflate && bytes.len() <= CHUNK_BYTES,
                "业务消息格式或长度无效"
            );
            let plain = decompress_raw_deflate(&bytes[1..])?;
            ensure!(
                plain.first() == Some(&TEXT_JSON_PREFIX),
                "业务消息格式或长度无效"
            );
            let message: Value = serde_json::from_slice(&plain)?;
            ensure!(message.is_object(), "业务消息格式或长度无效");
            Ok(message)
        }
        Some(TEXT_JSON_PREFIX) => {
            let message: Value = serde_json::from_slice(bytes)?;
            let is_chunk = message.get("kind").and_then(Value::as_str) == Some("chunk");
            ensure!(
                message.is_object() && (bytes.len() <= CHUNK_BYTES || is_chunk),
                "业务消息格式或长度无效"
            );
            Ok(message)
        }
        _ => bail!("业务消息格式或长度无效"),
    }
}

/// Defines the NSH `TerminalClientEngine` class, `TerminalKeyEncoder` module, supporting
/// `JsObject`/`PropEnum` bridge types, and parity unit tests inside a native extension crate.
#[macro_export]
macro_rules! define_nsh_terminal_engine {
    ($registry:path) => {
        use ::nsh_core::prelude::{JsObject, PropEnum, class, module};
        use $crate::terminal as terminal_engine;

        /// Lifecycle status of a terminal session (`"running"` or `"exited"`).
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum TerminalStatus {
            /// Interactive shell process is running.
            #[default]
            Running,
            /// Shell process has exited or been closed.
            Exited,
        }

        impl From<TerminalStatus> for terminal_engine::TerminalStatus {
            fn from(status: TerminalStatus) -> Self {
                match status {
                    TerminalStatus::Running => Self::Running,
                    TerminalStatus::Exited => Self::Exited,
                }
            }
        }

        impl From<terminal_engine::TerminalStatus> for TerminalStatus {
            fn from(status: terminal_engine::TerminalStatus) -> Self {
                match status {
                    terminal_engine::TerminalStatus::Running => Self::Running,
                    terminal_engine::TerminalStatus::Exited => Self::Exited,
                }
            }
        }

        /// Discriminant for [`TerminalStreamEvent`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum TerminalStreamEventKind {
            /// Live PTY output event.
            #[default]
            Output,
            /// Session lifecycle/dimension/owner state event.
            State,
            /// Remote close event.
            Closed,
            /// Host resynchronization request event.
            Resync,
        }

        /// Action returned by [`TerminalClientEngine::ingest_output`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum TerminalOutputAction {
            /// Stale or duplicate event ignored.
            #[default]
            Ignored,
            /// Output appended to the current frame batch; flush on RAF or immediately.
            Buffered,
            /// Stream gap or UTF-8 mismatch detected; re-attach preserving cached cursor.
            Reattach,
            /// Higher generation observed; re-attach resetting cached cursor.
            ReattachReset,
        }

        impl From<terminal_engine::OutputIngestAction> for TerminalOutputAction {
            fn from(action: terminal_engine::OutputIngestAction) -> Self {
                match action {
                    terminal_engine::OutputIngestAction::Ignored => Self::Ignored,
                    terminal_engine::OutputIngestAction::Buffered => Self::Buffered,
                    terminal_engine::OutputIngestAction::Reattach => Self::Reattach,
                    terminal_engine::OutputIngestAction::ReattachReset => Self::ReattachReset,
                }
            }
        }

        /// Action returned by [`TerminalClientEngine::evaluate_resync`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum TerminalResyncAction {
            /// Event targets an older generation and should be ignored.
            #[default]
            Ignore,
            /// Resume incrementally preserving cached cursor.
            Resume,
            /// Generation changed; resume resetting cached cursor.
            ResumeReset,
        }

        impl From<terminal_engine::ResyncAction> for TerminalResyncAction {
            fn from(action: terminal_engine::ResyncAction) -> Self {
                match action {
                    terminal_engine::ResyncAction::Ignore => Self::Ignore,
                    terminal_engine::ResyncAction::Resume => Self::Resume,
                    terminal_engine::ResyncAction::ResumeReset => Self::ResumeReset,
                }
            }
        }

        /// Keyboard modifier flags passed to [`TerminalKeyEncoder::encode_terminal_key`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TerminalKeyModifiers {
            /// Whether Ctrl is held.
            #[prop(default)]
            pub ctrl: bool,
            /// Whether Alt/Option is held.
            #[prop(default)]
            pub alt: bool,
            /// Whether Shift is held.
            #[prop(default)]
            pub shift: bool,
            /// Whether Meta/Command is held.
            #[prop(default)]
            pub meta: bool,
            /// Whether DECCKM application cursor mode is enabled.
            #[prop(default)]
            pub application_cursor: bool,
        }

        impl From<TerminalKeyModifiers> for terminal_engine::TerminalKeyModifiers {
            fn from(mods: TerminalKeyModifiers) -> Self {
                let mut out = Self::default();
                out.ctrl = mods.ctrl;
                out.alt = mods.alt;
                out.shift = mods.shift;
                out.meta = mods.meta;
                out.application_cursor = mods.application_cursor;
                out
            }
        }

        /// Result of [`TerminalKeyEncoder::trim_utf8_tail`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TrimmedUtf8Tail {
            /// Trimmed UTF-8 suffix string.
            pub text: String,
            /// Exact UTF-8 byte length of `text`.
            pub bytes: usize,
        }

        /// Snapshot of a repository's cached replay ring buffer and metadata.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TerminalRepoCacheEntry {
            /// Cached session generation.
            pub generation: u64,
            /// Last applied monotonic byte cursor.
            pub cursor: u64,
            /// Retained UTF-8 replay string (at most 512 KiB).
            pub replay_buffer: String,
            /// Exact UTF-8 byte length of `replay_buffer`.
            pub replay_bytes: usize,
            /// Whether `replay_buffer` represents a complete screen history.
            pub replay_complete: bool,
            /// Cached user interaction state, when known.
            #[prop(skip_none)]
            pub interacted: Option<bool>,
            /// Cached OSC terminal title, when non-empty.
            #[prop(skip_none)]
            pub title: Option<String>,
        }

        impl From<terminal_engine::RepoCacheSnapshot> for TerminalRepoCacheEntry {
            fn from(entry: terminal_engine::RepoCacheSnapshot) -> Self {
                Self {
                    generation: entry.generation,
                    cursor: entry.cursor,
                    replay_buffer: entry.replay_buffer,
                    replay_bytes: entry.replay_bytes,
                    replay_complete: entry.replay_complete,
                    interacted: entry.interacted,
                    title: entry.title,
                }
            }
        }

        /// Cached `(generation, cursor)` pair eligible for incremental attach/resume.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TerminalAttachCursor {
            /// Cached session generation.
            pub generation: u64,
            /// Cached monotonic byte cursor.
            pub cursor: u64,
        }

        impl From<terminal_engine::AttachCursor> for TerminalAttachCursor {
            fn from(cursor: terminal_engine::AttachCursor) -> Self {
                Self {
                    generation: cursor.generation,
                    cursor: cursor.cursor,
                }
            }
        }

        /// Attach, resume, or restart reply passed into [`TerminalClientEngine::apply_attach_response`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TerminalAttachInput {
            /// Repository root path.
            pub root: String,
            /// Optional ordered input stream identifier returned by the host.
            #[prop(skip_none)]
            pub input_stream: Option<String>,
            /// Session generation returned by the host.
            pub generation: u64,
            /// Lifecycle status (`"running"` or `"exited"`).
            pub status: TerminalStatus,
            /// Optional host-reported interaction flag.
            #[prop(skip_none)]
            pub interacted: Option<bool>,
            /// Whether the host instructed a full terminal reset.
            pub reset: bool,
            /// Starting byte offset of `data`.
            pub start_offset: u64,
            /// Ending byte cursor of `data`.
            pub cursor: u64,
            /// Replay or delta UTF-8 payload.
            #[prop(default)]
            pub data: String,
            /// Whether this reply came from `/terminal/restart`.
            #[prop(default)]
            pub is_restart: bool,
            /// Whether the request sent a cached `(generation, cursor)` pair.
            #[prop(default)]
            pub use_cached_cursor: bool,
        }

        impl From<TerminalAttachInput> for terminal_engine::AttachApplyInput {
            fn from(input: TerminalAttachInput) -> Self {
                let mut out = Self::default();
                out.root = input.root;
                out.input_stream = input.input_stream;
                out.generation = input.generation;
                out.status = input.status.into();
                out.interacted = input.interacted;
                out.reset = input.reset;
                out.start_offset = input.start_offset;
                out.cursor = input.cursor;
                out.data = input.data;
                out.is_restart = input.is_restart;
                out.use_cached_cursor = input.use_cached_cursor;
                out
            }
        }

        /// Render and state plan returned by [`TerminalClientEngine::apply_attach_response`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TerminalAttachPlan {
            /// Whether the terminal widget should call `reset()` before writing `write`.
            pub reset: bool,
            /// Coalesced UTF-8 text to write to the terminal widget.
            pub write: String,
            /// When present, replaces the title signal (empty string clears it).
            #[prop(skip_none)]
            pub title: Option<String>,
            /// Resolved interaction flag for the repository.
            pub interacted: bool,
            /// Whether pending input requests must be aborted and sticky modifiers reset.
            pub reset_input: bool,
        }

        impl From<terminal_engine::AttachApplyPlan> for TerminalAttachPlan {
            fn from(plan: terminal_engine::AttachApplyPlan) -> Self {
                Self {
                    reset: plan.reset,
                    write: plan.write,
                    title: plan.title,
                    interacted: plan.interacted,
                    reset_input: plan.reset_input,
                }
            }
        }

        /// Coalesced per-frame output payload ready for `TerminalRef.write`.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TerminalOutputBatch {
            /// Repository root path.
            pub root: String,
            /// Session generation.
            pub generation: u64,
            /// Monotonic byte cursor after writing `data`.
            pub cursor: u64,
            /// Coalesced UTF-8 string for `TerminalRef.write`.
            pub data: String,
        }

        impl From<terminal_engine::FlushedOutputBatch> for TerminalOutputBatch {
            fn from(batch: terminal_engine::FlushedOutputBatch) -> Self {
                Self {
                    root: batch.root,
                    generation: batch.generation,
                    cursor: batch.cursor,
                    data: batch.data,
                }
            }
        }

        /// Outcome of [`TerminalClientEngine::ingest_output`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TerminalOutputIngestResult {
            /// Next controller action.
            pub action: TerminalOutputAction,
            /// Previously buffered output flushed prior to handling this event.
            #[prop(skip_none)]
            pub flushed: Option<TerminalOutputBatch>,
        }

        impl From<terminal_engine::OutputIngestResult> for TerminalOutputIngestResult {
            fn from(result: terminal_engine::OutputIngestResult) -> Self {
                Self {
                    action: result.action.into(),
                    flushed: result.flushed.map(TerminalOutputBatch::from),
                }
            }
        }

        /// Inbound terminal stream event passed to pending-event coalescing or keep-alive tracking.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TerminalStreamEvent {
            /// Event kind (`"output"`, `"state"`, `"closed"`, or `"resync"`).
            pub kind: TerminalStreamEventKind,
            /// Repository root path (or `"*"` for broadcast resync).
            pub root: String,
            /// Monotonic session generation.
            pub generation: u64,
            /// Starting byte offset (for `"output"` events).
            #[prop(skip_none)]
            pub start_offset: Option<u64>,
            /// Ending byte cursor (for `"output"` events).
            #[prop(skip_none)]
            pub cursor: Option<u64>,
            /// UTF-8 payload (for `"output"` events).
            #[prop(skip_none)]
            pub data: Option<String>,
            /// Terminal lifecycle status (for `"state"` events).
            #[prop(skip_none)]
            pub status: Option<TerminalStatus>,
            /// Exit code (for `"state"` events).
            #[prop(skip_none)]
            pub exit_code: Option<i32>,
            /// Shell display string (for `"state"` events).
            #[prop(skip_none)]
            pub shell: Option<String>,
            /// Terminal columns (for `"state"` events).
            #[prop(skip_none)]
            pub cols: Option<u32>,
            /// Terminal rows (for `"state"` events).
            #[prop(skip_none)]
            pub rows: Option<u32>,
            /// Active sizing owner client id (for `"state"` events).
            #[prop(skip_none)]
            pub active_client_id: Option<String>,
            /// Interaction flag (for `"state"` events).
            #[prop(skip_none)]
            pub interacted: Option<bool>,
            /// Optional remote peer identifier.
            #[prop(skip_none)]
            pub peer_id: Option<String>,
        }

        impl From<TerminalStreamEvent> for terminal_engine::StreamEvent {
            fn from(event: TerminalStreamEvent) -> Self {
                match event.kind {
                    TerminalStreamEventKind::Output => Self::Output {
                        root: event.root,
                        generation: event.generation,
                        start_offset: event.start_offset.unwrap_or(0),
                        cursor: event.cursor.unwrap_or(0),
                        data: event.data.unwrap_or_default(),
                        peer_id: event.peer_id,
                    },
                    TerminalStreamEventKind::State => Self::State {
                        root: event.root,
                        generation: event.generation,
                        status: event.status.unwrap_or(TerminalStatus::Running).into(),
                        exit_code: event.exit_code,
                        shell: event.shell.unwrap_or_default(),
                        cols: event.cols.unwrap_or(0),
                        rows: event.rows.unwrap_or(0),
                        active_client_id: event.active_client_id,
                        interacted: event.interacted,
                        peer_id: event.peer_id,
                    },
                    TerminalStreamEventKind::Closed => Self::Closed {
                        root: event.root,
                        generation: event.generation,
                        peer_id: event.peer_id,
                    },
                    TerminalStreamEventKind::Resync => Self::Resync {
                        root: event.root,
                        generation: event.generation,
                        peer_id: event.peer_id,
                    },
                }
            }
        }

        impl From<terminal_engine::StreamEvent> for TerminalStreamEvent {
            fn from(event: terminal_engine::StreamEvent) -> Self {
                match event {
                    terminal_engine::StreamEvent::Output {
                        root,
                        generation,
                        start_offset,
                        cursor,
                        data,
                        peer_id,
                    } => Self {
                        kind: TerminalStreamEventKind::Output,
                        root,
                        generation,
                        start_offset: Some(start_offset),
                        cursor: Some(cursor),
                        data: Some(data),
                        peer_id,
                        ..Self::default()
                    },
                    terminal_engine::StreamEvent::State {
                        root,
                        generation,
                        status,
                        exit_code,
                        shell,
                        cols,
                        rows,
                        active_client_id,
                        interacted,
                        peer_id,
                    } => Self {
                        kind: TerminalStreamEventKind::State,
                        root,
                        generation,
                        status: Some(status.into()),
                        exit_code,
                        shell: Some(shell),
                        cols: Some(cols),
                        rows: Some(rows),
                        active_client_id,
                        interacted,
                        peer_id,
                        ..Self::default()
                    },
                    terminal_engine::StreamEvent::Closed {
                        root,
                        generation,
                        peer_id,
                    } => Self {
                        kind: TerminalStreamEventKind::Closed,
                        root,
                        generation,
                        peer_id,
                        ..Self::default()
                    },
                    terminal_engine::StreamEvent::Resync {
                        root,
                        generation,
                        peer_id,
                    } => Self {
                        kind: TerminalStreamEventKind::Resync,
                        root,
                        generation,
                        peer_id,
                        ..Self::default()
                    },
                }
            }
        }

        /// Outbound UTF-8-safe input chunk produced by [`TerminalClientEngine::drain_input_chunks`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct TerminalInputChunk {
            /// Local monotonic ticket passed back to [`TerminalClientEngine::ack_input_chunk`].
            pub ticket: u64,
            /// UTF-8 chunk payload (at most 64 KiB unless a single char exceeds cap).
            pub data: String,
            /// Ordered stream identifier when supported by the host.
            #[prop(skip_none)]
            pub stream: Option<String>,
            /// Zero-based sequence number within `stream`.
            #[prop(skip_none)]
            pub seq: Option<u64>,
        }

        impl From<terminal_engine::InputChunk> for TerminalInputChunk {
            fn from(chunk: terminal_engine::InputChunk) -> Self {
                Self {
                    ticket: chunk.ticket,
                    data: chunk.data,
                    stream: chunk.stream,
                    seq: chunk.seq,
                }
            }
        }

        /// Attach, resume, or restart RPC result applied to the keep-alive tracker.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct KeepAliveAttachUpdate {
            /// Repository root resolved from response or request body.
            pub root: String,
            /// Optional generation reported by the host.
            #[prop(skip_none)]
            pub generation: Option<u64>,
            /// Optional terminal status (`"running"` or `"exited"`).
            #[prop(skip_none)]
            pub status: Option<TerminalStatus>,
            /// Optional host-reported interaction flag.
            #[prop(skip_none)]
            pub interacted: Option<bool>,
            /// Whether this update originated from `/terminal/restart`.
            #[prop(default)]
            pub restart: bool,
            /// Optional ordered input stream identifier.
            #[prop(skip_none)]
            pub input_stream: Option<String>,
        }

        impl From<KeepAliveAttachUpdate> for terminal_engine::KeepAliveAttachUpdate {
            fn from(update: KeepAliveAttachUpdate) -> Self {
                let mut out = Self::default();
                out.root = update.root;
                out.generation = update.generation;
                out.status = update.status.map(Into::into);
                out.interacted = update.interacted;
                out.restart = update.restart;
                out.input_stream = update.input_stream;
                out
            }
        }

        /// Completed `/terminal/input` RPC outcome applied to the keep-alive tracker.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct KeepAliveInputAck {
            /// Repository root targeted by the input RPC.
            pub root: String,
            /// Whether the host accepted the input (`reply.ok === true`).
            #[prop(default)]
            pub ok: bool,
            /// Whether the input was only buffered in the host's reorder queue.
            #[prop(default)]
            pub buffered: bool,
            /// Optional `order.stream` sent in the input request.
            #[prop(skip_none)]
            pub order_stream: Option<String>,
        }

        impl From<KeepAliveInputAck> for terminal_engine::KeepAliveInputAck {
            fn from(ack: KeepAliveInputAck) -> Self {
                let mut out = Self::default();
                out.root = ack.root;
                out.ok = ack.ok;
                out.buffered = ack.buffered;
                out.order_stream = ack.order_stream;
                out
            }
        }

        /// Stateful client-side terminal protocol engine backed by `workbench_protocol::terminal`.
        #[class]
        pub struct TerminalClientEngine {
            engine: terminal_engine::TerminalClientEngine,
        }

        #[class]
        impl TerminalClientEngine {
            /// Creates a new client terminal engine with 512 KiB per-repo ring buffers and a 4 MiB input queue.
            pub fn new() -> Self {
                Self {
                    engine: terminal_engine::TerminalClientEngine::new(),
                }
            }

            /// Returns cached `(generation, cursor)` if eligible for incremental attach/resume.
            pub fn prepare_attach(
                &self,
                root: String,
                reset_cursor: Option<bool>,
            ) -> Option<TerminalAttachCursor> {
                let policy = if reset_cursor.unwrap_or(false) {
                    terminal_engine::AttachCursorPolicy::ResetCursor
                } else {
                    terminal_engine::AttachCursorPolicy::ReuseCached
                };
                self.engine
                    .prepare_attach(&root, policy)
                    .map(TerminalAttachCursor::from)
            }

            /// Applies an attach/resume/restart response and returns the screen/title/input plan.
            pub fn apply_attach_response(
                &mut self,
                input: TerminalAttachInput,
            ) -> TerminalAttachPlan {
                TerminalAttachPlan::from(self.engine.apply_attach_response(input.into()))
            }

            /// Ingests a live output event, trimming UTF-8 overlaps and coalescing frame chunks.
            pub fn ingest_output(
                &mut self,
                root: String,
                generation: u64,
                start_offset: u64,
                cursor: u64,
                data: String,
            ) -> TerminalOutputIngestResult {
                TerminalOutputIngestResult::from(self.engine.ingest_output(
                    &root,
                    generation,
                    start_offset,
                    cursor,
                    &data,
                ))
            }

            /// Flushes the current per-frame coalesced output batch into the 512 KiB ring buffer.
            pub fn flush_output_batch(&mut self) -> Option<TerminalOutputBatch> {
                self.engine
                    .flush_output_batch()
                    .map(TerminalOutputBatch::from)
            }

            /// Evaluates whether an inbound `resync` event should be ignored, resumed, or reset-resumed.
            pub fn evaluate_resync(
                &self,
                active_root: String,
                event_root: String,
                event_generation: u64,
            ) -> TerminalResyncAction {
                self.engine
                    .evaluate_resync(&active_root, &event_root, event_generation)
                    .into()
            }

            /// Records the generation reported by a live `state` event.
            pub fn note_state_generation(&mut self, generation: u64) {
                self.engine.note_state_generation(generation);
            }

            /// Clears transient view/session state while preserving per-repository replay caches.
            pub fn reset_active_session(&mut self) {
                self.engine.reset_active_session();
            }

            /// Clears in-flight events and input queues while preserving screen cursor and replay caches.
            pub fn detach_view(&mut self) {
                self.engine.detach_view();
            }

            /// Removes `root` from the replay cache and clears screen tracking if it displayed `root`.
            pub fn remove_repo(&mut self, root: String) {
                self.engine.remove_repo(&root);
            }

            /// Updates the cached OSC terminal title for `root`.
            pub fn set_title(&mut self, root: String, title: String) {
                self.engine.set_title(&root, &title);
            }

            /// Updates the cached interaction flag for `root`.
            pub fn set_interacted(&mut self, root: String, interacted: bool) {
                self.engine.set_interacted(&root, interacted);
            }

            /// Returns whether `root` is marked interacted in the local cache.
            pub fn is_interacted(&self, root: String) -> bool {
                self.engine.is_interacted(&root)
            }

            /// Returns the cached replay buffer and metadata snapshot for `root`, if present.
            pub fn cached_state(&self, root: String) -> Option<TerminalRepoCacheEntry> {
                self.engine
                    .cached_state(&root)
                    .map(TerminalRepoCacheEntry::from)
            }

            /// Queues a stream event received while attach/restart is in flight.
            pub fn push_pending_event(&mut self, active_root: String, event: TerminalStreamEvent) {
                self.engine.push_pending_event(&active_root, event.into());
            }

            /// Drains all queued pending stream events in arrival order.
            pub fn take_pending_events(&mut self) -> Vec<TerminalStreamEvent> {
                self.engine
                    .take_pending_events()
                    .into_iter()
                    .map(TerminalStreamEvent::from)
                    .collect()
            }

            /// Discards all queued pending stream events.
            pub fn clear_pending_events(&mut self) {
                self.engine.clear_pending_events();
            }

            /// Appends `data` to the bounded 4 MiB outbound input queue; returns `false` on overflow.
            pub fn enqueue_input(&mut self, data: String) -> bool {
                self.engine.enqueue_input(&data)
            }

            /// Extracts UTF-8-safe chunks of up to 64 KiB within the active sliding window.
            pub fn drain_input_chunks(&mut self) -> Vec<TerminalInputChunk> {
                self.engine
                    .drain_input_chunks()
                    .into_iter()
                    .map(TerminalInputChunk::from)
                    .collect()
            }

            /// Marks an in-flight input chunk complete and advances the contiguous window front.
            pub fn ack_input_chunk(&mut self, ticket: u64) -> bool {
                self.engine.ack_input_chunk(ticket)
            }

            /// Clears pending input bytes, window slots, stream id, and sequence counter.
            pub fn clear_pending_input(&mut self) {
                self.engine.clear_pending_input();
            }

            /// Returns the active ordered input stream identifier, if any.
            #[getter]
            pub fn input_stream(&self) -> Option<String> {
                self.engine.input_stream().map(str::to_owned)
            }

            /// Returns queued outbound input bytes waiting to be sent.
            #[getter]
            pub fn pending_input_bytes(&self) -> usize {
                self.engine.pending_input_bytes()
            }

            /// Returns the number of in-flight input chunks occupying the sliding window.
            #[getter]
            pub fn in_flight_input_count(&self) -> usize {
                self.engine.in_flight_input_count()
            }

            /// Returns whether any tracked repository has an interacted running terminal.
            #[getter]
            pub fn keep_alive_active(&self) -> bool {
                self.engine.keep_alive_active()
            }

            /// Returns the monotonic running session identity token for `root`, or `null` if unavailable.
            pub fn keep_alive_input_session(
                &self,
                root: String,
                order_stream: Option<String>,
            ) -> Option<u64> {
                self.engine
                    .keep_alive_input_session(&root, order_stream.as_deref())
            }

            /// Applies an inbound stream event to keep-alive state and returns updated `keepAliveActive`.
            pub fn keep_alive_on_event(&mut self, event: TerminalStreamEvent) -> bool {
                let converted: terminal_engine::StreamEvent = event.into();
                self.engine.keep_alive_on_event(&converted)
            }

            /// Applies a completed `/terminal/input` reply and returns updated `keepAliveActive`.
            pub fn keep_alive_on_input_success(&mut self, ack: KeepAliveInputAck) -> bool {
                let converted: terminal_engine::KeepAliveInputAck = ack.into();
                self.engine.keep_alive_on_input_success(&converted)
            }

            /// Applies a completed `/terminal/close` or `null` resume reply and returns updated `keepAliveActive`.
            pub fn keep_alive_on_close_success(&mut self, root: String) -> bool {
                self.engine.keep_alive_on_close_success(&root)
            }

            /// Applies a completed attach/resume/restart reply and returns updated `keepAliveActive`.
            pub fn keep_alive_on_attach_success(
                &mut self,
                update: KeepAliveAttachUpdate,
            ) -> bool {
                let converted: terminal_engine::KeepAliveAttachUpdate = update.into();
                self.engine.keep_alive_on_attach_success(&converted)
            }

            /// Clears all keep-alive state and returns `false`.
            pub fn keep_alive_clear(&mut self) -> bool {
                self.engine.keep_alive_clear()
            }
        }

        /// Stateless VT100/xterm key, bracketed-paste, and UTF-8 boundary encoder module.
        #[module]
        pub struct TerminalKeyEncoder;

        #[module]
        impl TerminalKeyEncoder {
            /// Encodes a single `Ctrl+<ch>` character into its ASCII control byte string.
            pub fn encode_ctrl_key(ch: String) -> Option<String> {
                terminal_engine::TerminalKeyEncoder::encode_ctrl_key(&ch)
            }

            /// Encodes a keyboard key and modifiers into a VT100/xterm escape sequence or UTF-8 string.
            pub fn encode_terminal_key(
                key: String,
                modifiers: Option<TerminalKeyModifiers>,
            ) -> Option<String> {
                terminal_engine::TerminalKeyEncoder::encode_terminal_key(
                    &key,
                    modifiers.unwrap_or_default().into(),
                )
            }

            /// Normalizes newlines and optionally wraps pasted text in xterm bracketed paste delimiters.
            pub fn encode_bracketed_paste(text: String, bracketed: Option<bool>) -> String {
                let mode = if bracketed.unwrap_or(false) {
                    terminal_engine::PasteMode::Bracketed
                } else {
                    terminal_engine::PasteMode::Plain
                };
                terminal_engine::TerminalKeyEncoder::encode_bracketed_paste(&text, mode)
            }

            /// Returns the exact UTF-8 byte length of `text`.
            pub fn utf8_byte_length(text: String) -> usize {
                terminal_engine::TerminalKeyEncoder::utf8_byte_length(&text)
            }

            /// Slices `text` at exact UTF-8 byte offset `skip_bytes`, or `null` on boundary mismatch.
            pub fn slice_utf8_from_byte_offset(text: String, skip_bytes: i64) -> Option<String> {
                if skip_bytes <= 0 {
                    return Some(text);
                }
                let skip = usize::try_from(skip_bytes).ok()?;
                terminal_engine::TerminalKeyEncoder::slice_utf8_from_byte_offset(&text, skip)
                    .map(str::to_owned)
            }

            /// Trims `text` from the front to fit within `max_bytes` UTF-8 bytes on a character boundary.
            pub fn trim_utf8_tail(text: String, max_bytes: i64) -> TrimmedUtf8Tail {
                if max_bytes <= 0 || text.is_empty() {
                    return TrimmedUtf8Tail {
                        text: String::new(),
                        bytes: 0,
                    };
                }
                let max = usize::try_from(max_bytes).unwrap_or(usize::MAX);
                let trimmed = terminal_engine::TerminalKeyEncoder::trim_utf8_tail(&text, max);
                TrimmedUtf8Tail {
                    text: trimmed.to_owned(),
                    bytes: trimmed.len(),
                }
            }
        }

    };
}

/// Defines the NSH `SnapshotEngine` module, `FederationSnapshotStore` class, supporting
/// `JsObject`/`PropEnum` bridge types, and parity unit tests inside a native extension crate.
#[macro_export]
macro_rules! define_nsh_snapshot_engine {
    ($registry:path) => {
        use ::nsh_core::prelude::{JsObject, PropEnum, class, module};
        use ::serde_json::Value;
        use $crate::{search as search_engine, snapshot as snapshot_engine};

        /// Outcome classification of [`SnapshotEngine::apply_repo_snapshot_response`] and
        /// [`FederationSnapshotStore::ingest_response`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum SnapshotApplyKind {
            /// Incoming response was ignored (for example `delta` or `unchanged` without a base).
            #[default]
            Ignored,
            /// Existing snapshot already matches or is newer than the incoming response.
            Unchanged,
            /// Snapshot changed and carries an updated payload.
            Updated,
        }

        impl From<snapshot_engine::SnapshotMergeKind> for SnapshotApplyKind {
            fn from(kind: snapshot_engine::SnapshotMergeKind) -> Self {
                match kind {
                    snapshot_engine::SnapshotMergeKind::Ignored => Self::Ignored,
                    snapshot_engine::SnapshotMergeKind::Unchanged => Self::Unchanged,
                    snapshot_engine::SnapshotMergeKind::Updated => Self::Updated,
                }
            }
        }

        /// Result returned by [`SnapshotEngine::apply_repo_snapshot_response`].
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct SnapshotApplyResult {
            /// Whether the response was ignored, unchanged, or applied as an update.
            pub kind: SnapshotApplyKind,
            /// Resulting merged snapshot when `kind` is `updated`.
            #[prop(skip_none)]
            pub snapshot: Option<Value>,
            /// Whether `messages` changed relative to `prev`.
            pub messages_changed: bool,
            /// Whether `updated` and `attachments_changed` indices apply against `prev.messages`.
            pub can_track_delta: bool,
            /// Zero-based indices in `prev.messages` updated in place.
            pub updated: Vec<usize>,
            /// Subset of `updated` indices whose attachments changed.
            pub attachments_changed: Vec<usize>,
            /// Monotonic max numeric message ID (`null` when any message lacks a numeric ID).
            #[prop(skip_none)]
            pub cursor: Option<i64>,
            /// Whether `timeline` changed relative to `prev`.
            pub timeline_changed: bool,
            /// Monotonic max numeric timeline event ID.
            pub after_timeline: i64,
            /// Whether `boardPosts` changed relative to `prev`.
            pub board_posts_changed: bool,
            /// Monotonic max numeric board post ID.
            pub after_board_post: i64,
        }

        impl From<snapshot_engine::SnapshotApplyOutcome> for SnapshotApplyResult {
            fn from(outcome: snapshot_engine::SnapshotApplyOutcome) -> Self {
                let snapshot = match outcome.kind {
                    snapshot_engine::SnapshotMergeKind::Updated => outcome.snapshot,
                    snapshot_engine::SnapshotMergeKind::Ignored
                    | snapshot_engine::SnapshotMergeKind::Unchanged => None,
                };
                Self {
                    kind: outcome.kind.into(),
                    snapshot,
                    messages_changed: outcome.messages_changed,
                    can_track_delta: outcome.can_track_delta,
                    updated: outcome.updated,
                    attachments_changed: outcome.attachments_changed,
                    cursor: outcome.cursor,
                    timeline_changed: outcome.timeline_changed,
                    after_timeline: outcome.after_timeline,
                    board_posts_changed: outcome.board_posts_changed,
                    after_board_post: outcome.after_board_post,
                }
            }
        }

        /// Result returned by [`FederationSnapshotStore::ingest_response`].
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct SnapshotIngestResult {
            /// Whether the response was ignored, unchanged, or applied as an update.
            pub kind: SnapshotApplyKind,
            /// Resulting snapshot `seq`, when present.
            #[prop(skip_none)]
            pub seq: Option<i64>,
            /// Resulting snapshot `stateHash`, when present.
            #[prop(skip_none)]
            pub state_hash: Option<String>,
            /// Whether `messages` changed relative to the prior stored snapshot.
            pub messages_changed: bool,
            /// Whether `updated_messages` and `appended_messages` patch `prev.messages` in place.
            pub can_track_delta: bool,
            /// Zero-based indices in `prev.messages` updated in place.
            pub updated: Vec<usize>,
            /// Subset of `updated` indices whose attachments changed.
            pub attachments_changed: Vec<usize>,
            /// Monotonic max numeric message ID (`null` when any message lacks a numeric ID).
            #[prop(skip_none)]
            pub cursor: Option<i64>,
            /// Whether `timeline` changed relative to the prior stored snapshot.
            pub timeline_changed: bool,
            /// Monotonic max numeric timeline event ID.
            pub after_timeline: i64,
            /// Whether `boardPosts` changed relative to the prior stored snapshot.
            pub board_posts_changed: bool,
            /// Monotonic max numeric board post ID.
            pub after_board_post: i64,
            /// Updated message objects aligned 1-to-1 with `updated` when `can_track_delta` is true.
            pub updated_messages: Vec<Value>,
            /// Newly appended message objects when `can_track_delta` is true.
            pub appended_messages: Vec<Value>,
        }

        impl From<snapshot_engine::FederationIngestOutcome> for SnapshotIngestResult {
            fn from(outcome: snapshot_engine::FederationIngestOutcome) -> Self {
                Self {
                    kind: outcome.kind.into(),
                    seq: outcome.seq,
                    state_hash: outcome.state_hash,
                    messages_changed: outcome.messages_changed,
                    can_track_delta: outcome.can_track_delta,
                    updated: outcome.updated,
                    attachments_changed: outcome.attachments_changed,
                    cursor: outcome.cursor,
                    timeline_changed: outcome.timeline_changed,
                    after_timeline: outcome.after_timeline,
                    board_posts_changed: outcome.board_posts_changed,
                    after_board_post: outcome.after_board_post,
                    updated_messages: outcome.updated_messages,
                    appended_messages: outcome.appended_messages,
                }
            }
        }

        /// Incremental polling cursor returned by [`FederationSnapshotStore::cursor`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SnapshotCursor {
            /// Stored snapshot sequence number.
            pub seq: i64,
            /// Optional server state hash.
            #[prop(skip_none)]
            pub state_hash: Option<String>,
            /// Monotonic max numeric message ID, or `null` when non-numeric.
            #[prop(skip_none)]
            pub after_message: Option<i64>,
            /// Monotonic max numeric timeline event ID.
            pub after_timeline: i64,
            /// Monotonic max numeric board post ID.
            pub after_board_post: i64,
        }

        impl From<snapshot_engine::SnapshotCursor> for SnapshotCursor {
            fn from(cursor: snapshot_engine::SnapshotCursor) -> Self {
                Self {
                    seq: cursor.seq,
                    state_hash: cursor.state_hash,
                    after_message: cursor.after_message,
                    after_timeline: cursor.after_timeline,
                    after_board_post: cursor.after_board_post,
                }
            }
        }

        /// Machine scope passed to [`FederationSnapshotStore::attention_inbox`] and
        /// [`FederationSnapshotStore::repo_summaries`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct FederationMachineScope {
            /// Machine identifier (`"local"` or peer PC ID).
            pub pc_id: String,
            /// Human-readable machine display name.
            #[prop(default)]
            pub pc_name: String,
            /// Whether this scope targets the local desktop host.
            #[prop(default)]
            pub is_local: bool,
            /// Ordered listed repository roots on this machine.
            #[prop(default)]
            pub roots: Vec<String>,
        }

        impl From<FederationMachineScope> for snapshot_engine::FederationMachineScope {
            fn from(scope: FederationMachineScope) -> Self {
                let mut out = Self::default();
                out.pc_id = scope.pc_id;
                out.pc_name = scope.pc_name;
                out.is_local = scope.is_local;
                out.roots = scope.roots;
                out
            }
        }

        /// Repository root and branch entry passed to federation offline search methods.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct FederationSearchRoot {
            /// Repository root path.
            pub root: String,
            /// Current branch name (empty falls back to stored `repo.branch`).
            #[prop(default)]
            pub branch: String,
        }

        impl From<FederationSearchRoot> for search_engine::SearchRoot {
            fn from(item: FederationSearchRoot) -> Self {
                let mut out = Self::default();
                out.root = item.root;
                out.branch = item.branch;
                out
            }
        }

        /// Machine search scope passed to [`FederationSnapshotStore::search_sessions`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct FederationSearchMachine {
            /// Machine identifier (`"local"` or peer PC ID).
            pub pc_id: String,
            /// Machine display name included in metadata search.
            #[prop(default)]
            pub pc_name: String,
            /// Ordered repository roots and branches to search on this machine.
            #[prop(default)]
            pub roots: Vec<FederationSearchRoot>,
        }

        impl From<FederationSearchMachine> for snapshot_engine::FederationSearchMachine {
            fn from(machine: FederationSearchMachine) -> Self {
                let mut out = Self::default();
                out.pc_id = machine.pc_id;
                out.pc_name = machine.pc_name;
                out.roots = machine.roots.into_iter().map(Into::into).collect();
                out
            }
        }

        /// Cross-PC attention inbox item returned by [`FederationSnapshotStore::attention_inbox`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CrossPcAttentionItem {
            /// Stable deduplication key (`"{pc_id}\0{root}\0{requirement_id}"`).
            pub key: String,
            /// Machine identifier (`"local"` or peer PC ID).
            pub pc_id: String,
            /// Human-readable machine display name.
            pub pc_name: String,
            /// Whether the item belongs to the local machine.
            pub is_local: bool,
            /// Repository root path.
            pub root: String,
            /// Repository display basename.
            pub repo_name: String,
            /// Requirement identifier.
            pub requirement_id: String,
            /// Trimmed requirement title (or `"未命名会话"`).
            pub title: String,
            /// Localized attention badge.
            pub badge: String,
            /// Semantic UI tone.
            pub tone: String,
        }

        impl From<snapshot_engine::CrossPcAttentionItem> for CrossPcAttentionItem {
            fn from(item: snapshot_engine::CrossPcAttentionItem) -> Self {
                Self {
                    key: item.key,
                    pc_id: item.pc_id,
                    pc_name: item.pc_name,
                    is_local: item.is_local,
                    root: item.root,
                    repo_name: item.repo_name,
                    requirement_id: item.requirement_id,
                    title: item.title,
                    badge: item.badge,
                    tone: item.tone,
                }
            }
        }

        /// Ranked single-machine search hit returned by [`FederationSnapshotStore::search_machine`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct MachineSessionSearchHit {
            /// Repository root containing the matched session.
            pub root: String,
            /// Session / requirement identifier.
            pub id: String,
            /// Raw session state string.
            pub state: String,
            /// Trimmed session title (or `"未命名会话"`).
            pub title: String,
            /// Matched snippet, status label, or `"暂无消息记录"`.
            pub subtitle: String,
            /// `0` when metadata covers all tokens, `1` when message history is needed.
            pub score: u32,
            /// Status priority group rank (`0..=3`).
            pub rank: u32,
            /// Monotonic traversal ordinal.
            pub order: usize,
        }

        impl From<search_engine::SearchHit> for MachineSessionSearchHit {
            fn from(hit: search_engine::SearchHit) -> Self {
                Self {
                    root: hit.root,
                    id: hit.id,
                    state: hit.state,
                    title: hit.title,
                    subtitle: hit.subtitle,
                    score: u32::from(hit.score),
                    rank: u32::from(hit.rank),
                    order: hit.order,
                }
            }
        }

        /// Ranked cross-PC search hit returned by [`FederationSnapshotStore::search_sessions`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct FederatedSessionSearchHit {
            /// Owning machine identifier (`"local"` or peer PC ID).
            pub pc_id: String,
            /// Owning machine display name.
            pub pc_name: String,
            /// Repository root containing the matched session.
            pub root: String,
            /// Session / requirement identifier.
            pub id: String,
            /// Raw session state string.
            pub state: String,
            /// Trimmed session title (or `"未命名会话"`).
            pub title: String,
            /// Matched snippet, status label, or `"暂无消息记录"`.
            pub subtitle: String,
            /// `0` when metadata covers all tokens, `1` when message history is needed.
            pub score: u32,
            /// Status priority group rank (`0..=3`).
            pub rank: u32,
            /// Monotonic traversal ordinal within its machine.
            pub order: usize,
        }

        impl From<snapshot_engine::FederatedSessionSearchHit> for FederatedSessionSearchHit {
            fn from(hit: snapshot_engine::FederatedSessionSearchHit) -> Self {
                Self {
                    pc_id: hit.pc_id,
                    pc_name: hit.pc_name,
                    root: hit.root,
                    id: hit.id,
                    state: hit.state,
                    title: hit.title,
                    subtitle: hit.subtitle,
                    score: u32::from(hit.score),
                    rank: u32::from(hit.rank),
                    order: hit.order,
                }
            }
        }

        /// Lightweight requirement summary included in [`RepoSnapshotSummary`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct RequirementSummary {
            /// Requirement identifier.
            pub id: String,
            /// Raw goal text.
            pub goal: String,
            /// Primary session state string.
            pub state: String,
            /// Optional background execution state string.
            #[prop(skip_none)]
            pub execution_state: Option<String>,
            /// Whether this session is read-only.
            pub read_only: bool,
            /// Whether this session is handed off or handing off.
            pub handed_off: bool,
            /// Whether an active non-merge question awaits an answer.
            pub has_question: bool,
            /// Optional candidate commit ref.
            #[prop(skip_none)]
            pub candidate: Option<String>,
            /// Optional candidate review status string.
            #[prop(skip_none)]
            pub review_status: Option<String>,
        }

        impl From<snapshot_engine::RequirementSummary> for RequirementSummary {
            fn from(summary: snapshot_engine::RequirementSummary) -> Self {
                Self {
                    id: summary.id,
                    goal: summary.goal,
                    state: summary.state,
                    execution_state: summary.execution_state,
                    read_only: summary.read_only,
                    handed_off: summary.handed_off,
                    has_question: summary.has_question,
                    candidate: summary.candidate,
                    review_status: summary.review_status,
                }
            }
        }

        /// Lightweight repository list summary projected without message/timeline payloads.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct RepoSnapshotSummary {
            /// Owning machine identifier.
            pub pc_id: String,
            /// Repository root path.
            pub root: String,
            /// Repository display basename.
            pub repo_name: String,
            /// Current git branch name.
            pub branch: String,
            /// Stored snapshot sequence number.
            pub seq: i64,
            /// Optional stored snapshot state hash.
            #[prop(skip_none)]
            pub state_hash: Option<String>,
            /// Number of requirements in the repository.
            pub requirement_count: usize,
            /// Number of requirements with active `state`.
            pub active_count: usize,
            /// Number of requirements with active `state` or `executionState`.
            pub running_count: usize,
            /// Identifier of the latest requirement, if any.
            #[prop(skip_none)]
            pub latest_requirement_id: Option<String>,
            /// Ordered requirement summaries.
            pub requirements: Vec<RequirementSummary>,
        }

        impl From<snapshot_engine::RepoSnapshotSummary> for RepoSnapshotSummary {
            fn from(summary: snapshot_engine::RepoSnapshotSummary) -> Self {
                Self {
                    pc_id: summary.pc_id,
                    root: summary.root,
                    repo_name: summary.repo_name,
                    branch: summary.branch,
                    seq: summary.seq,
                    state_hash: summary.state_hash,
                    requirement_count: summary.requirement_count,
                    active_count: summary.active_count,
                    running_count: summary.running_count,
                    latest_requirement_id: summary.latest_requirement_id,
                    requirements: summary
                        .requirements
                        .into_iter()
                        .map(RequirementSummary::from)
                        .collect(),
                }
            }
        }

        /// Active session slice projected for one `(pc_id, root, requirement_id)`.
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct ActiveSessionSlice {
            /// Stored snapshot sequence number.
            pub seq: i64,
            /// Optional stored snapshot state hash.
            #[prop(skip_none)]
            pub state_hash: Option<String>,
            /// Repository info object.
            pub repo: Value,
            /// Project info object.
            pub project: Value,
            /// Workspaces array.
            pub spaces: Value,
            /// Matching requirement object, if present.
            #[prop(skip_none)]
            pub requirement: Option<Value>,
            /// Tasks belonging to `requirement_id`.
            pub tasks: Vec<Value>,
            /// Messages belonging to `requirement_id`.
            pub messages: Vec<Value>,
            /// Timeline events belonging to `requirement_id`.
            pub timeline: Vec<Value>,
            /// Board posts belonging to `requirement_id`.
            pub board_posts: Vec<Value>,
            /// Full-repo monotonic message cursor.
            #[prop(skip_none)]
            pub cursor: Option<i64>,
            /// Full-repo monotonic timeline cursor.
            pub after_timeline: i64,
            /// Full-repo monotonic board post cursor.
            pub after_board_post: i64,
        }

        impl From<snapshot_engine::ActiveSessionSlice> for ActiveSessionSlice {
            fn from(slice: snapshot_engine::ActiveSessionSlice) -> Self {
                Self {
                    seq: slice.seq,
                    state_hash: slice.state_hash,
                    repo: slice.repo,
                    project: slice.project,
                    spaces: slice.spaces,
                    requirement: slice.requirement,
                    tasks: slice.tasks,
                    messages: slice.messages,
                    timeline: slice.timeline,
                    board_posts: slice.board_posts,
                    cursor: slice.cursor,
                    after_timeline: slice.after_timeline,
                    after_board_post: slice.after_board_post,
                }
            }
        }

        /// Stateless native snapshot delta-merge helpers backed by `workbench_protocol::snapshot`.
        #[module]
        pub struct SnapshotEngine;

        #[module]
        impl SnapshotEngine {
            /// Applies an incoming `RepoSnapshotResponse` onto `prev` and returns delta indices and cursor.
            pub fn apply_repo_snapshot_response(
                prev: Value,
                response: Value,
            ) -> SnapshotApplyResult {
                let prev = (!prev.is_null()).then_some(prev);
                SnapshotApplyResult::from(snapshot_engine::apply_repo_snapshot_response(
                    prev, response,
                ))
            }

            /// Computes the monotonic max numeric message ID (`0` for empty, `null` when non-numeric).
            pub fn message_cursor(messages: Vec<Value>) -> Option<i64> {
                snapshot_engine::message_cursor(&messages)
            }

            /// Computes the monotonic max numeric timeline event ID (`0` for empty).
            pub fn timeline_cursor(timeline: Vec<Value>) -> i64 {
                snapshot_engine::timeline_cursor(&timeline)
            }

            /// Computes the monotonic max numeric board post ID (`0` for empty).
            pub fn board_post_cursor(board_posts: Vec<Value>) -> i64 {
                snapshot_engine::board_post_cursor(&board_posts)
            }
        }

        /// Stateful multi-PC repository snapshot store backed by `workbench_protocol::snapshot`.
        #[class]
        pub struct FederationSnapshotStore {
            store: snapshot_engine::FederationSnapshotStore,
        }

        #[class]
        impl FederationSnapshotStore {
            /// Creates an empty federation snapshot store.
            pub fn new() -> Self {
                Self {
                    store: snapshot_engine::FederationSnapshotStore::new(),
                }
            }

            /// Returns the number of machines currently holding snapshots.
            #[getter]
            pub fn machine_count(&self) -> usize {
                self.store.machine_count()
            }

            /// Returns the total number of stored `(pc_id, root)` snapshots.
            #[getter]
            pub fn repo_count(&self) -> usize {
                self.store.repo_count()
            }

            /// Merges an incoming `RepoSnapshotResponse` into `(pc_id, root)` and returns delta metadata.
            pub fn ingest_response(
                &mut self,
                pc_id: String,
                root: String,
                response: Value,
            ) -> SnapshotIngestResult {
                SnapshotIngestResult::from(self.store.ingest_response(&pc_id, &root, response))
            }

            /// Removes all stored snapshots belonging to `pc_id`.
            pub fn remove_machine(&mut self, pc_id: String) -> bool {
                self.store.remove_machine(&pc_id)
            }

            /// Removes the stored snapshot for `(pc_id, root)`.
            pub fn remove_repo(&mut self, pc_id: String, root: String) -> bool {
                self.store.remove_repo(&pc_id, &root)
            }

            /// Clears all stored snapshots across all machines.
            pub fn clear(&mut self) {
                self.store.clear();
            }

            /// Returns the full stored `RepoSnapshot` for `(pc_id, root)`, if present.
            pub fn snapshot(&self, pc_id: String, root: String) -> Option<Value> {
                self.store.snapshot(&pc_id, &root)
            }

            /// Returns a lightweight `RepoSnapshot` projection for inactive PCs/repos.
            pub fn lightweight_snapshot(&self, pc_id: String, root: String) -> Option<Value> {
                self.store.lightweight_snapshot(&pc_id, &root)
            }

            /// Projects the active session slice for `(pc_id, root, requirement_id)`.
            pub fn active_session_slice(
                &self,
                pc_id: String,
                root: String,
                requirement_id: String,
            ) -> Option<ActiveSessionSlice> {
                self.store
                    .active_session_slice(&pc_id, &root, &requirement_id)
                    .map(ActiveSessionSlice::from)
            }

            /// Returns the incremental polling cursor for `(pc_id, root)`, if stored.
            pub fn cursor(&self, pc_id: String, root: String) -> Option<SnapshotCursor> {
                self.store.cursor(&pc_id, &root).map(SnapshotCursor::from)
            }

            /// Returns the lightweight summary for one `(pc_id, root)` snapshot.
            pub fn repo_summary(&self, pc_id: String, root: String) -> Option<RepoSnapshotSummary> {
                self.store
                    .repo_summary(&pc_id, &root)
                    .map(RepoSnapshotSummary::from)
            }

            /// Returns lightweight repository summaries across `machines` in input order.
            pub fn repo_summaries(
                &self,
                machines: Vec<FederationMachineScope>,
            ) -> Vec<RepoSnapshotSummary> {
                let scopes: Vec<snapshot_engine::FederationMachineScope> =
                    machines.into_iter().map(Into::into).collect();
                self.store
                    .repo_summaries(&scopes)
                    .into_iter()
                    .map(RepoSnapshotSummary::from)
                    .collect()
            }

            /// Counts active/running requirements across the listed `roots` of `pc_id`.
            pub fn machine_running_count(&self, pc_id: String, roots: Vec<String>) -> usize {
                self.store.machine_running_count(&pc_id, &roots)
            }

            /// Aggregates and priority-sorts cross-PC attention items across `machines`.
            pub fn attention_inbox(
                &self,
                machines: Vec<FederationMachineScope>,
            ) -> Vec<CrossPcAttentionItem> {
                let scopes: Vec<snapshot_engine::FederationMachineScope> =
                    machines.into_iter().map(Into::into).collect();
                self.store
                    .attention_inbox(&scopes)
                    .into_iter()
                    .map(CrossPcAttentionItem::from)
                    .collect()
            }

            /// Runs offline session search on one machine using `workbench_protocol::search`.
            pub fn search_machine(
                &self,
                pc_id: String,
                roots: Vec<FederationSearchRoot>,
                pc_name: String,
                tokens: Vec<String>,
                limit: i64,
            ) -> Vec<MachineSessionSearchHit> {
                let mut query = search_engine::SearchQuery::default();
                query.roots = roots.into_iter().map(Into::into).collect();
                query.pc_name = pc_name;
                query.tokens = tokens;
                query.limit = usize::try_from(limit).unwrap_or(0);
                self.store
                    .search_machine(&pc_id, &query)
                    .into_iter()
                    .map(MachineSessionSearchHit::from)
                    .collect()
            }

            /// Runs cross-PC offline session search across `machines` using `workbench_protocol::search`.
            pub fn search_sessions(
                &self,
                machines: Vec<FederationSearchMachine>,
                tokens: Vec<String>,
                limit: i64,
            ) -> Vec<FederatedSessionSearchHit> {
                let scopes: Vec<snapshot_engine::FederationSearchMachine> =
                    machines.into_iter().map(Into::into).collect();
                let limit = usize::try_from(limit).unwrap_or(0);
                self.store
                    .search_sessions(&scopes, &tokens, limit)
                    .into_iter()
                    .map(FederatedSessionSearchHit::from)
                    .collect()
            }
        }

    };
}

/// Defines the NSH `CanvasEngine` module and supporting `JsObject`/`PropEnum` bridge types
/// inside a native extension crate (`workbench-native` and `workbench-mobile-native`).
#[macro_export]
macro_rules! define_nsh_canvas_engine {
    ($registry:path) => {
        use ::nsh_core::prelude::{JsObject, PropEnum, module};
        use ::serde_json::Value;
        use $crate::canvas as canvas_engine;

        /// Appearance theme passed to HTML and Mermaid sandbox builders.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasTheme {
            /// Warm Paper light theme.
            #[default]
            Light,
            /// Warm Charcoal dark theme.
            Dark,
        }

        impl From<CanvasTheme> for canvas_engine::CanvasTheme {
            fn from(theme: CanvasTheme) -> Self {
                match theme {
                    CanvasTheme::Light => Self::Light,
                    CanvasTheme::Dark => Self::Dark,
                }
            }
        }

        /// Result returned by [`CanvasEngine::sanitize_svg`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SanitizedSvg {
            /// Sanitized SVG markup safe for native rendering.
            pub svg: String,
            /// Deduplicated warnings describing stripped elements or attributes.
            pub warnings: Vec<String>,
        }

        impl From<canvas_engine::SanitizedSvg> for SanitizedSvg {
            fn from(out: canvas_engine::SanitizedSvg) -> Self {
                Self {
                    svg: out.svg,
                    warnings: out.warnings,
                }
            }
        }

        /// Result returned by [`CanvasEngine::wrap_html_sandbox`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct WrappedHtmlSandbox {
            /// Self-contained HTML document with strict CSP and rate-limited monitor bridge.
            pub html: String,
            /// Deduplicated warnings describing stripped `<meta>` or `<base>` tags.
            pub warnings: Vec<String>,
        }

        impl From<canvas_engine::WrappedHtmlSandbox> for WrappedHtmlSandbox {
            fn from(out: canvas_engine::WrappedHtmlSandbox) -> Self {
                Self {
                    html: out.html,
                    warnings: out.warnings,
                }
            }
        }

        /// Result returned by [`CanvasEngine::wrap_mermaid_sandbox`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct WrappedMermaidSandbox {
            /// Self-contained offline HTML document rendering the Mermaid diagram.
            pub html: String,
        }

        impl From<canvas_engine::WrappedMermaidSandbox> for WrappedMermaidSandbox {
            fn from(out: canvas_engine::WrappedMermaidSandbox) -> Self {
                Self { html: out.html }
            }
        }

        /// Half-open UTF-16 code-unit range `[start, end)` for `TextView.searchMatches`.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct Utf16Range {
            /// Inclusive UTF-16 start offset.
            pub start: usize,
            /// Exclusive UTF-16 end offset.
            pub end: usize,
        }

        impl From<canvas_engine::Utf16Range> for Utf16Range {
            fn from(range: canvas_engine::Utf16Range) -> Self {
                Self {
                    start: range.start,
                    end: range.end,
                }
            }
        }

        /// Result returned by [`CanvasEngine::prepare_chart_spec`].
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PreparedChartSpec {
            /// Whether the chart specification is valid and ready for plotting.
            pub ok: bool,
            /// Validation error message when `ok` is `false`.
            #[prop(skip_none)]
            pub error: Option<String>,
            /// Normalized chart specification payload when `ok` is `true`.
            #[prop(skip_none)]
            pub spec: Option<Value>,
        }

        impl From<canvas_engine::PreparedChartSpec> for PreparedChartSpec {
            fn from(out: canvas_engine::PreparedChartSpec) -> Self {
                let spec = out
                    .spec
                    .and_then(|normalized| ::serde_json::to_value(normalized).ok());
                Self {
                    ok: out.ok && spec.is_some(),
                    error: out.error,
                    spec,
                }
            }
        }

        /// Native canvas sanitization, sandboxing, chart normalization, and UTF-16 search module.
        #[module]
        pub struct CanvasEngine;

        #[module]
        impl CanvasEngine {
            /// Sanitizes raw SVG markup using a single-pass whitelist scanner.
            pub fn sanitize_svg(raw: String) -> SanitizedSvg {
                SanitizedSvg::from(canvas_engine::sanitize_svg(&raw))
            }

            /// Wraps raw HTML with strict CSP and the rate-limited monitor bridge.
            pub fn wrap_html_sandbox(raw: String, theme: CanvasTheme) -> WrappedHtmlSandbox {
                WrappedHtmlSandbox::from(canvas_engine::wrap_html_sandbox(&raw, theme.into()))
            }

            /// Wraps Mermaid source and offline script inside a strict-CSP HTML shell.
            pub fn wrap_mermaid_sandbox(
                source: String,
                theme: CanvasTheme,
                mermaid_script: String,
            ) -> WrappedMermaidSandbox {
                WrappedMermaidSandbox::from(canvas_engine::wrap_mermaid_sandbox(
                    &source,
                    theme.into(),
                    &mermaid_script,
                ))
            }

            /// Validates, cleans, downsamples (> 500 points/series), and computes domains for a chart JSON spec.
            pub fn prepare_chart_spec(raw_json: String) -> PreparedChartSpec {
                PreparedChartSpec::from(canvas_engine::prepare_chart_spec(&raw_json))
            }

            /// Finds case-insensitive matches in `content` as UTF-16 code-unit ranges.
            pub fn find_utf16_matches(content: String, query: String) -> Vec<Utf16Range> {
                canvas_engine::find_utf16_matches(&content, &query)
                    .into_iter()
                    .map(Utf16Range::from)
                    .collect()
            }

            /// Computes the lowercase hex SHA-256 digest of UTF-8 text.
            pub fn sha256_hex(content: String) -> String {
                canvas_engine::sha256_hex(content.as_bytes())
            }
        }
    };
}
