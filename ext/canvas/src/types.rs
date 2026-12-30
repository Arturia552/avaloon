//! Shared canvas types, constants, compression, hashing, markup parsing, and UTF-16 search.

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fmt,
    io::{Read, Write},
    str::FromStr,
};

/// Maximum uncompressed UTF-8 byte length of a single canvas version (512 KiB).
pub const CANVAS_MAX_CONTENT_BYTES: usize = 512 * 1024;
/// Maximum number of active (non-archived) canvases per repository session.
pub const CANVAS_MAX_ACTIVE_PER_SESSION: usize = 32;
/// Maximum number of retained versions per canvas.
pub const CANVAS_MAX_VERSIONS_PER_CANVAS: usize = 32;
/// Maximum number of canvas write operations per agent turn or worker attempt.
pub const CANVAS_MAX_WRITES_PER_TURN: usize = 6;
/// Virtual unroutable origin bound to canvas WebView sandboxes.
pub const CANVAS_SANDBOX_ORIGIN: &str = "https://canvas.avaloon.invalid/";
/// Virtual unroutable host allowed in `capabilities.webview.hosts`.
pub const CANVAS_SANDBOX_HOST: &str = "canvas.avaloon.invalid";
/// Mandatory strict offline Content-Security-Policy injected into HTML sandbox documents.
pub const CANVAS_SANDBOX_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none';";
/// Content-Security-Policy injected into CDN-backed Mermaid, React, and Vue 3 sandbox documents.
pub const CANVAS_APP_SANDBOX_CSP: &str = "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' blob: https://esm.sh https://cdn.jsdelivr.net; style-src 'unsafe-inline' https://esm.sh https://cdn.jsdelivr.net; img-src data: blob: https:; font-src data: https:; connect-src https://esm.sh https://cdn.jsdelivr.net; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none';";
/// Maximum rendered points per chart series before deterministic downsampling applies.
pub const CHART_DOWNSAMPLE_THRESHOLD: usize = 500;
/// Maximum UTF-8 byte length of runtime error / link click bridge payloads.
pub const CANVAS_POST_MESSAGE_MAX_BYTES: usize = 2_048;
/// Maximum UTF-8 byte length of persisted canvas UI state JSON (64 KiB).
pub const CANVAS_UI_STATE_MAX_BYTES: usize = 64 * 1024;
/// Maximum UTF-8 byte length of `window.avaloon` prompt and action bridge payloads (16 KiB).
pub const CANVAS_BRIDGE_PROMPT_MAX_BYTES: usize = 16 * 1024;
/// Host cooldown window in milliseconds for `sendPrompt` / `emitAction` per canvas.
pub const CANVAS_BRIDGE_COOLDOWN_MS: u64 = 1_000;
/// Trusted user gesture validity window in milliseconds inside the sandbox.
pub const CANVAS_BRIDGE_GESTURE_WINDOW_MS: u64 = 1_500;
/// Content encoding identifier for uncompressed UTF-8 canvas versions.
pub const CANVAS_CONTENT_ENCODING_PLAIN: &str = "plain";
/// Content encoding identifier for raw-deflate + base64 compressed canvas versions.
pub const CANVAS_CONTENT_ENCODING_DEFLATE_BASE64: &str = "deflate_base64";

const CANVAS_COMPRESS_THRESHOLD_BYTES: usize = 1024;
const MAX_SANITIZE_WARNINGS: usize = 32;
const MAX_UTF16_MATCHES: usize = 2_000;

/// Supported canvas content types across native views and WebView sandbox views.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasKind {
    /// GFM Markdown document with math formulas.
    #[default]
    Markdown,
    /// Standalone source code snippet or template.
    Code,
    /// Sanitized standalone SVG vector graphic.
    Svg,
    /// Declarative JSON chart rendered via native `nsh/base/plot`.
    Chart,
    /// Mermaid diagram rendered via CDN WebView shell with SVG cache.
    Mermaid,
    /// Self-contained interactive HTML/CSS/JS prototype in a strict offline WebView sandbox.
    Html,
    /// Single-file React 19 TSX/JSX interactive component compiled via OXC.
    React,
    /// Single-file Vue 3 SFC interactive component compiled via OXC.
    Vue,
}

impl CanvasKind {
    /// Canonical list of all supported canvas kinds.
    pub const ALL: &'static [Self] = &[
        Self::Markdown,
        Self::Code,
        Self::Svg,
        Self::Chart,
        Self::Mermaid,
        Self::Html,
        Self::React,
        Self::Vue,
    ];

    /// Returns the lowercase wire name of this canvas kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Code => "code",
            Self::Svg => "svg",
            Self::Chart => "chart",
            Self::Mermaid => "mermaid",
            Self::Html => "html",
            Self::React => "react",
            Self::Vue => "vue",
        }
    }

    /// Returns whether this canvas kind runs in an interactive `window.avaloon`-capable sandbox.
    #[must_use]
    pub const fn is_interactive_sandbox(self) -> bool {
        matches!(self, Self::Html | Self::React | Self::Vue)
    }
}

impl fmt::Display for CanvasKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasKind {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" => Ok(Self::Markdown),
            "code" => Ok(Self::Code),
            "svg" => Ok(Self::Svg),
            "chart" => Ok(Self::Chart),
            "mermaid" => Ok(Self::Mermaid),
            "html" => Ok(Self::Html),
            "react" => Ok(Self::React),
            "vue" => Ok(Self::Vue),
            _ => bail!("不支持的画布类型: {raw}"),
        }
    }
}

/// Author category recorded on canvas metadata and immutable version entries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasAuthorKind {
    /// Orchestration coordinator agent.
    Coordinator,
    /// Direct native chat agent.
    Native,
    /// Execution worker subagent.
    Worker,
    /// Human user editing or promoting content directly.
    #[default]
    User,
}

impl CanvasAuthorKind {
    /// Canonical list of all supported canvas author kinds.
    pub const ALL: &'static [Self] = &[Self::Coordinator, Self::Native, Self::Worker, Self::User];

    /// Returns the lowercase wire name of this author kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coordinator => "coordinator",
            Self::Native => "native",
            Self::Worker => "worker",
            Self::User => "user",
        }
    }
}

impl fmt::Display for CanvasAuthorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasAuthorKind {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "coordinator" => Ok(Self::Coordinator),
            "native" => Ok(Self::Native),
            "worker" => Ok(Self::Worker),
            "user" => Ok(Self::User),
            _ => bail!("不支持的画布作者类型: {raw}"),
        }
    }
}

/// Appearance theme passed to sandbox builders and render cache keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasTheme {
    /// Warm Paper light theme.
    #[default]
    Light,
    /// Warm Charcoal dark theme.
    Dark,
}

impl CanvasTheme {
    /// Returns the lowercase wire name (`"light"` or `"dark"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

impl fmt::Display for CanvasTheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasTheme {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "light" => Ok(Self::Light),
            "dark" => Ok(Self::Dark),
            _ => bail!("不支持的画布主题: {raw}"),
        }
    }
}

/// Declarative chart families supported by `prepare_chart_spec` and `nsh/base/plot`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartType {
    /// Vertical bar chart.
    #[default]
    Bar,
    /// Line chart.
    Line,
    /// Filled area chart.
    Area,
    /// Pie or donut chart.
    Pie,
    /// Directed acyclic Sankey flow chart.
    Sankey,
    /// Hierarchical squarified treemap.
    Treemap,
}

impl ChartType {
    /// Returns the lowercase wire name of this chart type.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Line => "line",
            Self::Area => "area",
            Self::Pie => "pie",
            Self::Sankey => "sankey",
            Self::Treemap => "treemap",
        }
    }
}

impl fmt::Display for ChartType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ChartType {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bar" => Ok(Self::Bar),
            "line" => Ok(Self::Line),
            "area" => Ok(Self::Area),
            "pie" => Ok(Self::Pie),
            "sankey" => Ok(Self::Sankey),
            "treemap" => Ok(Self::Treemap),
            _ => bail!("不支持的图表类型: {raw}"),
        }
    }
}

/// Result returned by [`crate::sanitize_svg`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SanitizedSvg {
    /// Sanitized SVG markup safe for native `resvg` / `<Image>` rendering.
    pub svg: String,
    /// Deduplicated warnings describing stripped unsafe elements or attributes.
    pub warnings: Vec<String>,
}

/// Result returned by [`crate::wrap_html_sandbox`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WrappedHtmlSandbox {
    /// Complete HTML document with mandatory strict CSP and rate-limited bridge script.
    pub html: String,
    /// Deduplicated warnings describing stripped `<meta>` or `<base>` directives.
    pub warnings: Vec<String>,
}

/// Result returned by [`crate::wrap_mermaid_sandbox`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WrappedMermaidSandbox {
    /// Self-contained HTML document rendering the Mermaid diagram via pinned CDN ESM.
    pub html: String,
}

/// Result returned by [`crate::wrap_react_sandbox`] and [`crate::wrap_vue_sandbox`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WrappedAppSandbox {
    /// Whether the component source parsed, validated, and transpiled cleanly.
    pub ok: bool,
    /// Renderable HTML sandbox document (or formatted compile-error view when `ok` is `false`).
    pub html: String,
    /// Human-readable compile or import diagnostic when `ok` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Deduplicated non-fatal warnings emitted during compilation or SFC splitting.
    pub warnings: Vec<String>,
}

/// Half-open UTF-16 code-unit range `[start, end)` matching `nsh/base` `TextViewRange`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Utf16Range {
    /// Inclusive UTF-16 start code-unit offset.
    pub start: usize,
    /// Exclusive UTF-16 end code-unit offset.
    pub end: usize,
}

/// Normalized Sankey flow link referencing 0-based node indices in `NormalizedChartSpec::data`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NormalizedSankeyLink {
    /// Zero-based index of the source node in `data`.
    pub source: usize,
    /// Zero-based index of the target node in `data`.
    pub target: usize,
    /// Positive finite flow magnitude.
    pub value: f64,
}

/// Validated, cleaned, and optionally downsampled chart specification ready for `nsh/base/plot`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NormalizedChartSpec {
    /// Chart family (`bar`, `line`, `area`, `pie`, `sankey`, `treemap`).
    pub chart_type: ChartType,
    /// Optional chart heading.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional chart subtitle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// X-axis field name for Cartesian charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x_field: Option<String>,
    /// Y-axis numeric field name for Cartesian charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y_field: Option<String>,
    /// Optional series/category grouping field name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_field: Option<String>,
    /// Numeric value field name for pie, sankey, and treemap charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_field: Option<String>,
    /// Display label field name for pie, sankey, and treemap charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_field: Option<String>,
    /// Node identifier field name for treemap charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_field: Option<String>,
    /// Parent identifier field name for treemap charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_field: Option<String>,
    /// Precomputed X scale kind (`"linear"`, `"band"`, `"point"`, or `"none"`).
    pub x_scale_type: String,
    /// Precomputed numeric X domain `[min, max]` when `x_scale_type == "linear"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x_domain: Option<[f64; 2]>,
    /// Precomputed numeric Y domain `[min, max]` for Cartesian charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y_domain: Option<[f64; 2]>,
    /// Ordered unique X category labels for band/point scales.
    pub x_categories: Vec<String>,
    /// Ordered unique series labels when `series_field` is present.
    pub series_names: Vec<String>,
    /// Cleaned (and optionally downsampled) data rows.
    pub data: Vec<Value>,
    /// Normalized Sankey links when `chart_type == ChartType::Sankey`.
    pub links: Vec<NormalizedSankeyLink>,
    /// Sanitized presentation options object.
    pub options: Value,
    /// Whether any series exceeded [`CHART_DOWNSAMPLE_THRESHOLD`] and was downsampled.
    pub downsampled: bool,
    /// Total valid rows before downsampling.
    pub original_point_count: usize,
    /// Total rows retained after downsampling.
    pub rendered_point_count: usize,
    /// Number of malformed or non-finite rows dropped during cleaning.
    pub dropped_rows: usize,
    /// Human-readable non-fatal warnings (e.g., downsampling or dropped rows).
    pub warnings: Vec<String>,
}

/// Result returned by [`crate::prepare_chart_spec`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PreparedChartSpec {
    /// Whether `raw_json` parsed and validated into a renderable chart specification.
    pub ok: bool,
    /// Human-readable validation error when `ok` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Normalized chart specification when `ok` is `true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec: Option<NormalizedChartSpec>,
}

/// Computes the lowercase hexadecimal SHA-256 digest of `data`.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Computes the deterministic Mermaid SVG render cache key `sha256(source + ':' + theme)`.
#[must_use]
pub fn canvas_render_cache_key(source: &str, theme: CanvasTheme) -> String {
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    hasher.update(b":");
    hasher.update(theme.as_str().as_bytes());
    hex::encode(hasher.finalize())
}

/// Compresses canvas UTF-8 content with raw deflate + base64 when it strictly reduces size.
///
/// Returns `(stored_text, encoding)` where `encoding` is [`CANVAS_CONTENT_ENCODING_PLAIN`] or
/// [`CANVAS_CONTENT_ENCODING_DEFLATE_BASE64`].
///
/// # Errors
/// Returns an error if `raw` exceeds [`CANVAS_MAX_CONTENT_BYTES`] or raw deflate fails.
pub fn compress_canvas_content(raw: &str) -> Result<(String, &'static str)> {
    ensure!(
        raw.len() <= CANVAS_MAX_CONTENT_BYTES,
        "画布内容超过 512 KiB 上限"
    );
    if raw.len() < CANVAS_COMPRESS_THRESHOLD_BYTES {
        return Ok((raw.to_owned(), CANVAS_CONTENT_ENCODING_PLAIN));
    }
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(raw.as_bytes())
        .map_err(|_| anyhow!("画布内容压缩失败"))?;
    let compressed = encoder.finish().map_err(|_| anyhow!("画布内容压缩失败"))?;
    let encoded = STANDARD.encode(&compressed);
    if encoded.len() < raw.len() {
        Ok((encoded, CANVAS_CONTENT_ENCODING_DEFLATE_BASE64))
    } else {
        Ok((raw.to_owned(), CANVAS_CONTENT_ENCODING_PLAIN))
    }
}

/// Decompresses stored canvas content according to `encoding`, enforcing [`CANVAS_MAX_CONTENT_BYTES`].
///
/// # Errors
/// Returns an error if `encoding` is unsupported, base64/deflate decoding fails, the output
/// exceeds [`CANVAS_MAX_CONTENT_BYTES`], or the decoded bytes are not valid UTF-8.
pub fn decompress_canvas_content(stored: &str, encoding: &str) -> Result<String> {
    match encoding {
        CANVAS_CONTENT_ENCODING_PLAIN => {
            ensure!(
                stored.len() <= CANVAS_MAX_CONTENT_BYTES,
                "画布内容超过 512 KiB 上限"
            );
            Ok(stored.to_owned())
        }
        CANVAS_CONTENT_ENCODING_DEFLATE_BASE64 => {
            let compressed = STANDARD
                .decode(stored.as_bytes())
                .context("画布压缩内容 base64 解码失败")?;
            let decoder = DeflateDecoder::new(compressed.as_slice());
            let mut limited = decoder.take((CANVAS_MAX_CONTENT_BYTES as u64) + 1);
            let mut plain = Vec::new();
            limited
                .read_to_end(&mut plain)
                .map_err(|_| anyhow!("画布内容解压缩失败"))?;
            ensure!(
                plain.len() <= CANVAS_MAX_CONTENT_BYTES,
                "解压后画布内容超过 512 KiB 上限"
            );
            String::from_utf8(plain).context("解压后画布内容不是有效 UTF-8")
        }
        other => bail!("不支持的画布存储编码: {other}"),
    }
}

/// Finds non-overlapping case-insensitive occurrences of `query` in `content`, returning exact
/// UTF-16 code-unit ranges compatible with `nsh/base` `TextView.searchMatches`.
#[must_use]
pub fn find_utf16_matches(content: &str, query: &str) -> Vec<Utf16Range> {
    if content.is_empty() || query.is_empty() {
        return Vec::new();
    }

    if query.is_ascii() {
        let needle: Vec<u8> = query.bytes().map(|b| b.to_ascii_lowercase()).collect();
        let needle_len = needle.len();
        let bytes = content.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        let mut utf16 = 0usize;

        while i + needle_len <= bytes.len() && out.len() < MAX_UTF16_MATCHES {
            if bytes[i..i + needle_len]
                .iter()
                .zip(&needle)
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
            {
                out.push(Utf16Range {
                    start: utf16,
                    end: utf16 + needle_len,
                });
                i += needle_len;
                utf16 += needle_len;
                continue;
            }
            let ch = content[i..].chars().next().unwrap();
            i += ch.len_utf8();
            utf16 += ch.len_utf16();
        }
        return out;
    }

    let needle_chars: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle_chars.is_empty() {
        return Vec::new();
    }

    let mut lowered: Vec<char> = Vec::with_capacity(content.len());
    let mut char_utf16_starts: Vec<usize> = Vec::with_capacity(content.len());
    let mut char_utf16_ends: Vec<usize> = Vec::with_capacity(content.len());
    let mut utf16_pos = 0usize;

    for ch in content.chars() {
        let len16 = ch.len_utf16();
        let end16 = utf16_pos + len16;
        for lc in ch.to_lowercase() {
            lowered.push(lc);
            char_utf16_starts.push(utf16_pos);
            char_utf16_ends.push(end16);
        }
        utf16_pos = end16;
    }

    let n_len = needle_chars.len();
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx + n_len <= lowered.len() && out.len() < MAX_UTF16_MATCHES {
        if lowered[idx..idx + n_len] == needle_chars[..] {
            out.push(Utf16Range {
                start: char_utf16_starts[idx],
                end: char_utf16_ends[idx + n_len - 1],
            });
            idx += n_len;
        } else {
            idx += 1;
        }
    }
    out
}

pub(crate) fn push_warning(warnings: &mut Vec<String>, message: impl Into<String>) {
    if warnings.len() >= MAX_SANITIZE_WARNINGS {
        return;
    }
    let msg = message.into();
    if !warnings.iter().any(|existing| existing == &msg) {
        warnings.push(msg);
    }
}

pub(crate) fn decode_html_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((ch, consumed)) = parse_entity(&raw[i..])
        {
            out.push(ch);
            i += consumed;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn parse_entity(slice: &str) -> Option<(char, usize)> {
    let rest = slice.strip_prefix('&')?;
    if let Some(num) = rest.strip_prefix('#') {
        let (radix, digits_start, prefix_len) =
            if let Some(hex_part) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                (16u32, hex_part, 3usize)
            } else {
                (10u32, num, 2usize)
            };
        let digit_len = digits_start
            .bytes()
            .take(8)
            .take_while(|b| {
                if radix == 16 {
                    b.is_ascii_hexdigit()
                } else {
                    b.is_ascii_digit()
                }
            })
            .count();
        if digit_len == 0 {
            return None;
        }
        let code = u32::from_str_radix(&digits_start[..digit_len], radix).ok()?;
        let ch = char::from_u32(code)?;
        let semi = usize::from(digits_start.as_bytes().get(digit_len) == Some(&b';'));
        return Some((ch, prefix_len + digit_len + semi));
    }
    let name_len = rest
        .bytes()
        .take(16)
        .take_while(u8::is_ascii_alphanumeric)
        .count();
    if name_len == 0 || rest.as_bytes().get(name_len) != Some(&b';') {
        return None;
    }
    let ch = match rest[..name_len].to_ascii_lowercase().as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "colon" => ':',
        "tab" => '\t',
        "newline" => '\n',
        _ => return None,
    };
    Some((ch, 1 + name_len + 1))
}

#[derive(Debug)]
pub(crate) struct ParsedTag<'a> {
    pub(crate) name: &'a str,
    pub(crate) closing: bool,
    pub(crate) self_closing: bool,
    pub(crate) attrs: Vec<(&'a str, Option<&'a str>)>,
    pub(crate) end: usize,
}

pub(crate) fn parse_markup_tag(raw: &str, start: usize) -> Option<ParsedTag<'_>> {
    let bytes = raw.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut i = start + 1;
    let closing = bytes.get(i) == Some(&b'/');
    if closing {
        i += 1;
    }
    let name_start = i;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric()
            || matches!(bytes[i], b'-' | b'_' | b':' | b'.'))
    {
        i += 1;
    }
    if i == name_start {
        return None;
    }
    let name = &raw[name_start..i];
    let mut attrs = Vec::new();
    let mut self_closing = false;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'>' {
            return Some(ParsedTag {
                name,
                closing,
                self_closing,
                attrs,
                end: i + 1,
            });
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
            self_closing = true;
            return Some(ParsedTag {
                name,
                closing,
                self_closing,
                attrs,
                end: i + 2,
            });
        }
        let attr_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        if i == attr_start {
            i += 1;
            continue;
        }
        let attr_name = &raw[attr_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut attr_val = None;
        if bytes.get(i) == Some(&b'=') {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                attr_val = Some(&raw[val_start..i]);
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let val_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && bytes[i] != b'>'
                {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
                        break;
                    }
                    i += 1;
                }
                attr_val = Some(&raw[val_start..i]);
            }
        }
        attrs.push((attr_name, attr_val));
    }
    None
}

pub(crate) fn find_raw_close_tag(
    raw: &str,
    start: usize,
    close_tag: &[u8],
) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    let needle_len = close_tag.len();
    let mut i = start;
    while i + needle_len <= bytes.len() {
        if bytes[i] == b'<'
            && bytes.get(i + 1) == Some(&b'/')
            && bytes[i..i + needle_len].eq_ignore_ascii_case(close_tag)
        {
            let after = bytes.get(i + needle_len).copied();
            if after.is_none_or(|b| b == b'>' || b.is_ascii_whitespace()) {
                let close_end = raw[i..].find('>')? + i + 1;
                return Some((i, close_end));
            }
        }
        i += 1;
    }
    None
}

pub(crate) fn json_for_script_tag<T: Serialize + ?Sized>(value: &T) -> String {
    let raw = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned());
    if !raw.contains(['<', '>', '&', '\u{2028}', '\u{2029}']) {
        return raw;
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn escape_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}
